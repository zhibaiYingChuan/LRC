// ============================================================
// 许可证: DaoTi Research License v1.0
// 本文件包含模型底层架构衍生的核心算法，受研究许可证保护。
// 禁止逆向工程、禁止商业再分发、禁止用于训练竞争模型。
// ============================================================
//! LLM 重排（方案 B：候选生成 + LLM 重排）
//!
//! # 定位
//!
//! 语义向量（BGE/candle）是**精度层**，不是召回层。本模块不改变召回，
//! 只对**已召回的候选**按与查询的相关性重新排序。
//!
//! 实验依据（`C:\tmp\rerank_exp.py`，10 实例 LongMemEval）：
//! - Session MRR 0.9333 → 1.0（+6.7pp）
//! - Turn MRR 0.5944 → 0.7111（+11.7pp）
//! - R@10 持平（基线召回已高）
//!
//! # 设计约束（面向 chat 型大模型）
//!
//! 用户实际使用的是 **chat 型模型**（如 DeepSeek），推理模型少见。因此：
//! - 提示词**极简**：只要求输出 JSON 数组，不要求解释/思考过程；
//! - `max_tokens` 按候选数估算，避免推理模型式的长输出；
//! - 解析**鲁棒**：容忍代码块围栏、1-based 编号、对象数组、缺项；
//! - 任何失败（超时/网络/解析）⇒ 返回 `None`，调用方保持原序（零行为变更）。
//!
//! # 开关
//!
//! - `LRC_RERANK=1`：启用（默认关闭）
//! - `LRC_RERANK_CANDIDATES`：参与重排的候选数上限（默认 20）
//! - `LRC_RERANK_TIMEOUT_SECS`：单次重排超时（默认 8 秒）

use crate::engine::llm_translator::{ollama_base_url, LlmApiConfig};
use crate::errors::{LrcError, LrcResult};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::Duration;

/// 运行时开关（由服务端配置 API / 启动配置写入）。
///
/// 与 `LRC_RERANK` 环境变量是**或**关系：任一为真即启用。
/// 用全局原子而非穿透路由签名，是为了避免改动 `build_v1_router*` 的
/// 16 处测试调用点；该开关本身是进程级能力，全局语义与之一致。
static RERANK_RUNTIME: AtomicBool = AtomicBool::new(false);

/// 设置运行时开关（服务端配置 API / 启动加载调用）。
pub fn set_rerank_enabled(enabled: bool) {
    RERANK_RUNTIME.store(enabled, Ordering::Relaxed);
}

/// 读取运行时开关（不含环境变量）。
pub fn rerank_runtime_enabled() -> bool {
    RERANK_RUNTIME.load(Ordering::Relaxed)
}

/// 复用的 HTTP 客户端（避免每次重排都做 TLS 握手）。
///
/// 不设客户端级超时：整体截止时间由 `tokio::time::timeout` 统一控制，
/// 这样 `LRC_RERANK_TIMEOUT_SECS` 的调整无需重建客户端。
static RERANK_CLIENT: LazyLock<Option<reqwest::Client>> =
    LazyLock::new(|| reqwest::Client::builder().build().ok());

/// 参与重排的候选数默认上限。
///
/// 只重排头部候选：既控制延迟与成本，也避免把长尾噪声交给 LLM。
/// 实验口径为 top-20 → top-10。
const DEFAULT_RERANK_CANDIDATES: usize = 20;

/// 单次重排默认超时。
const DEFAULT_RERANK_TIMEOUT_SECS: u64 = 8;

/// 单条候选在提示词中的最大字符数（防止提示词过长）。
const CANDIDATE_PREVIEW_CHARS: usize = 200;

/// 是否启用 LLM 重排（运行时开关 **或** 环境变量 `LRC_RERANK`，默认关闭）。
pub fn rerank_enabled() -> bool {
    rerank_runtime_enabled()
        || std::env::var("LRC_RERANK")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on"))
            .unwrap_or(false)
}

/// 参与重排的候选数上限（环境变量 `LRC_RERANK_CANDIDATES`，下限 2）。
pub fn rerank_candidate_limit() -> usize {
    std::env::var("LRC_RERANK_CANDIDATES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v >= 2)
        .unwrap_or(DEFAULT_RERANK_CANDIDATES)
}

/// 单次重排超时（环境变量 `LRC_RERANK_TIMEOUT_SECS`，下限 1 秒）。
fn rerank_timeout() -> Duration {
    let secs = std::env::var("LRC_RERANK_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_RERANK_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

/// 重排的 `max_tokens`（`LRC_RERANK_MAX_TOKENS`，缺省按候选数估算）。
///
/// 推理模型会把 token 先用于 `reasoning_content`，缺省值会导致 `content: null`；
/// 使用推理模型时需调到 2000 左右。
fn rerank_max_tokens(n: usize) -> u32 {
    std::env::var("LRC_RERANK_MAX_TOKENS")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|v| *v > 0)
        .unwrap_or((64 + n * 8).min(512) as u32)
}

/// 对候选做 LLM 重排，返回**完整排列**（长度 = `candidates.len()`）。
///
/// 返回值语义：
/// - `Some(order)`：`order` 是候选下标的完整排列；前 `min(len, limit)` 个由 LLM 排序，
///   其余保持原序追加（保证不丢候选）。
/// - `None`：未配置 LLM / 未启用 / 候选不足 / 任何失败 ⇒ 调用方保持原序。
///
/// # 参数
/// - `config`：LLM 配置（OpenAI 兼容或 Ollama）
/// - `query`：用户原始查询
/// - `candidates`：候选文本（与调用方结果一一对应）
/// - `limit`：参与重排的候选数上限（传 0 表示使用默认值）
pub async fn rerank_order(
    config: &LlmApiConfig,
    query: &str,
    candidates: &[String],
    limit: usize,
) -> Option<Vec<usize>> {
    if !config.is_configured() || candidates.len() < 2 {
        return None;
    }
    let limit = if limit == 0 {
        rerank_candidate_limit()
    } else {
        limit
    };
    let n = candidates.len().min(limit.max(2));
    if n < 2 {
        return None;
    }

    let prompt = build_rerank_prompt(query, &candidates[..n]);
    // 每个编号约 4~6 token，留足余量；chat 模型不需要长输出。
    // 推理模型会把 token 先用于 reasoning_content，需用 `LRC_RERANK_MAX_TOKENS` 调大。
    let max_tokens = rerank_max_tokens(n);

    let content = match tokio::time::timeout(
        rerank_timeout(),
        chat_completion(config, &prompt, max_tokens),
    )
    .await
    {
        Ok(Ok(content)) => content,
        Ok(Err(e)) => {
            eprintln!("[LRC·重排] LLM 调用失败，保持原序: {}", e);
            return None;
        }
        Err(_) => {
            eprintln!(
                "[LRC·重排] LLM 调用超时（{}s），保持原序",
                rerank_timeout().as_secs()
            );
            return None;
        }
    };

    let order = parse_rerank_order(&content, n);
    if order.is_none() {
        eprintln!(
            "[LRC·重排] 响应解析失败，保持原序（响应前 200 字符: {:.200}）",
            content
        );
    }
    order.map(|mut order| {
        // 追加未参与重排的尾部候选，保证完整排列
        order.extend(n..candidates.len());
        order
    })
}

/// 构造面向 chat 模型的重排提示词。
///
/// 刻意保持极简：不要求解释、不要求思考过程，只要求一个 JSON 数组。
fn build_rerank_prompt(query: &str, candidates: &[String]) -> String {
    let mut lines = String::new();
    for (i, c) in candidates.iter().enumerate() {
        let text: String = c
            .replace(['\n', '\r'], " ")
            .chars()
            .take(CANDIDATE_PREVIEW_CHARS)
            .collect();
        lines.push_str(&format!("[{i}] {text}\n"));
    }
    format!(
        "你是检索重排器。请根据查询判断每条候选的相关性，从高到低排序。\n\
         只输出一个 JSON 数组，包含全部候选编号（编号从 0 开始），不要解释、不要代码块。\n\
         查询：{query}\n\
         候选：\n{lines}\
         输出："
    )
}

/// 从 LLM 响应中解析重排顺序（0-based 下标，长度 = `n`）。
///
/// 鲁棒性覆盖：
/// - 代码块围栏（```json ... ```）
/// - 前后夹杂解释文字
/// - 1-based 编号（如 `[1,3,2]` 且最大值为 `n`）
/// - 对象数组（`[{"index":2}, ...]`）
/// - 重复/越界编号（丢弃）
/// - 缺项（按原序补齐）
fn parse_rerank_order(content: &str, n: usize) -> Option<Vec<usize>> {
    let value = extract_json_value(content)?;
    let raw = collect_indices(&value)?;
    if raw.is_empty() {
        return None;
    }

    // 1-based 判定：所有值都在 [1, n] 且至少出现一次 n（0-based 不可能出现 n）
    let one_based = raw.iter().all(|&i| i >= 1 && i <= n as i64) && raw.contains(&(n as i64));

    let mut seen = vec![false; n];
    let mut order = Vec::with_capacity(n);
    for i in raw {
        let idx = if one_based { i - 1 } else { i };
        if idx >= 0 && (idx as usize) < n && !seen[idx as usize] {
            seen[idx as usize] = true;
            order.push(idx as usize);
        }
    }
    if order.is_empty() {
        return None;
    }
    for (i, hit) in seen.iter().enumerate() {
        if !hit {
            order.push(i);
        }
    }
    Some(order)
}

/// 从响应文本中提取第一个 JSON 数组（或含 `order` 字段的对象）。
fn extract_json_value(content: &str) -> Option<serde_json::Value> {
    let trimmed = content.trim();
    // 优先直接解析（干净 JSON）
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if v.is_array() || v.is_object() {
            return Some(v);
        }
    }
    // 截取第一个 '[' 到最后一个 ']'
    if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']')) {
        if end > start {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&trimmed[start..=end]) {
                return Some(v);
            }
        }
    }
    // 兜底：截取第一个 '{' 到最后一个 '}'
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if end > start {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&trimmed[start..=end]) {
                return Some(v);
            }
        }
    }
    None
}

/// 从 JSON 值中收集候选编号。
fn collect_indices(value: &serde_json::Value) -> Option<Vec<i64>> {
    let arr = match value {
        serde_json::Value::Array(arr) => arr,
        serde_json::Value::Object(obj) => obj
            .get("order")
            .or_else(|| obj.get("ranking"))
            .or_else(|| obj.get("indices"))
            .or_else(|| obj.get("result"))?
            .as_array()?,
        _ => return None,
    };

    let mut raw = Vec::with_capacity(arr.len());
    for item in arr {
        match item {
            serde_json::Value::Number(num) => {
                if let Some(i) = num.as_i64() {
                    raw.push(i);
                }
            }
            serde_json::Value::String(s) => {
                if let Ok(i) = s.trim().parse::<i64>() {
                    raw.push(i);
                }
            }
            serde_json::Value::Object(obj) => {
                for key in ["index", "i", "id", "rank"] {
                    if let Some(i) = obj.get(key).and_then(|v| v.as_i64()) {
                        raw.push(i);
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    Some(raw)
}

// ==================== LLM 调用 ====================

#[derive(Debug, Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    temperature: f32,
    max_tokens: u32,
}

#[derive(Debug, Serialize)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
    #[serde(default)]
    usage: Option<Usage>,
}

/// LLM 返回的 token 用量（成本观测用）。
#[derive(Debug, Deserialize)]
pub(crate) struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

/// 把一次 LLM 调用的 token 用量追加到 `LRC_LLM_USAGE_LOG` 指定的 JSONL 文件。
///
/// 未设置该环境变量时零开销（不写文件）。用于基准测试后汇总成本。
pub(crate) fn log_usage(kind: &str, usage: &Usage) {
    let Some(path) = std::env::var_os("LRC_LLM_USAGE_LOG") else {
        return;
    };
    let line = format!(
        "{{\"kind\":\"{}\",\"prompt_tokens\":{},\"completion_tokens\":{},\"total_tokens\":{}}}\n",
        kind, usage.prompt_tokens, usage.completion_tokens, usage.total_tokens
    );
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatResponseMessage,
}

#[derive(Debug, Deserialize)]
struct ChatResponseMessage {
    /// 推理模型在 `max_tokens` 耗尽时会返回 `content: null`；归一为空串。
    #[serde(default, deserialize_with = "deserialize_null_default")]
    content: String,
}

/// 把 JSON `null` 反序列化为空串（兼容推理模型的 `content: null`）。
fn deserialize_null_default<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Serialize)]
struct OllamaChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    stream: bool,
}

#[derive(Debug, Deserialize)]
struct OllamaChatResponse {
    message: OllamaMessage,
}

#[derive(Debug, Deserialize)]
struct OllamaMessage {
    #[serde(default)]
    content: String,
}

/// 调用 chat/completions（OpenAI 兼容）或 Ollama `/api/chat`，返回文本内容。
async fn chat_completion(
    config: &LlmApiConfig,
    prompt: &str,
    max_tokens: u32,
) -> LrcResult<String> {
    match config {
        LlmApiConfig::OpenAI {
            api_key,
            model,
            endpoint,
        } => {
            let client = RERANK_CLIENT
                .as_ref()
                .ok_or_else(|| LrcError::network("创建 HTTP 客户端失败"))?;
            let url = format!("{}/chat/completions", endpoint.trim_end_matches('/'));
            let request = ChatRequest {
                model: model.clone(),
                messages: vec![ChatMessage {
                    role: "user".to_string(),
                    content: prompt.to_string(),
                }],
                temperature: 0.0,
                max_tokens,
            };
            let response = client
                .post(&url)
                .header("Authorization", format!("Bearer {}", api_key))
                .header("Content-Type", "application/json")
                // 部分网关（如 sensenova）缺少 User-Agent 会直接 403
                .header("User-Agent", "loong-recall-rerank/1.0")
                .json(&request)
                .send()
                .await
                .map_err(|e| LrcError::network(format!("重排请求失败: {}", e)))?;

            if !response.status().is_success() {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                return Err(LrcError::network(format!(
                    "重排 API 返回错误: {} (响应: {:.200})",
                    status, body
                )));
            }
            let body: ChatResponse = response
                .json()
                .await
                .map_err(|e| LrcError::parse(format!("解析重排响应失败: {}", e)))?;
            if let Some(usage) = &body.usage {
                log_usage("rerank", usage);
            }
            body.choices
                .into_iter()
                .next()
                .map(|c| c.message.content)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| LrcError::network("重排 API 返回空内容"))
        }
        LlmApiConfig::Ollama { host, model } => {
            let client = RERANK_CLIENT
                .as_ref()
                .ok_or_else(|| LrcError::network("创建 HTTP 客户端失败"))?;
            let url = format!("{}/api/chat", ollama_base_url(host));
            let request = OllamaChatRequest {
                model: model.clone(),
                messages: vec![ChatMessage {
                    role: "user".to_string(),
                    content: prompt.to_string(),
                }],
                stream: false,
            };
            let response = client
                .post(&url)
                .header("Content-Type", "application/json")
                .json(&request)
                .send()
                .await
                .map_err(|e| LrcError::network(format!("重排请求失败: {}", e)))?;
            if !response.status().is_success() {
                return Err(LrcError::network(format!(
                    "重排 API 返回错误: {}",
                    response.status()
                )));
            }
            let body: OllamaChatResponse = response
                .json()
                .await
                .map_err(|e| LrcError::parse(format!("解析重排响应失败: {}", e)))?;
            if body.message.content.trim().is_empty() {
                return Err(LrcError::network("重排 API 返回空内容"));
            }
            Ok(body.message.content)
        }
        LlmApiConfig::None => Err(LrcError::config("LLM 未配置，无法重排")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plain_array() {
        let order = parse_rerank_order("[2,0,1]", 3).unwrap();
        assert_eq!(order, vec![2, 0, 1]);
    }

    #[test]
    fn parse_with_code_fence_and_text() {
        let content = "好的，结果如下：\n```json\n[1, 0, 2]\n```\n以上。";
        let order = parse_rerank_order(content, 3).unwrap();
        assert_eq!(order, vec![1, 0, 2]);
    }

    #[test]
    fn parse_one_based() {
        // 1-based：最大值为 n=3，且无 0
        let order = parse_rerank_order("[3,1,2]", 3).unwrap();
        assert_eq!(order, vec![2, 0, 1]);
    }

    #[test]
    fn parse_object_array() {
        let content = r#"[{"index":2},{"index":0},{"index":1}]"#;
        let order = parse_rerank_order(content, 3).unwrap();
        assert_eq!(order, vec![2, 0, 1]);
    }

    #[test]
    fn parse_missing_and_duplicate() {
        // 缺 1、重复 0 ⇒ 补齐 1 到尾部
        let order = parse_rerank_order("[0,0,2]", 3).unwrap();
        assert_eq!(order, vec![0, 2, 1]);
    }

    #[test]
    fn parse_out_of_range_dropped() {
        let order = parse_rerank_order("[9,1,0]", 3).unwrap();
        assert_eq!(order, vec![1, 0, 2]);
    }

    #[test]
    fn parse_garbage_returns_none() {
        assert!(parse_rerank_order("抱歉，我无法完成", 3).is_none());
    }

    #[test]
    fn parse_object_with_order_field() {
        let content = r#"{"order":[2,1,0]}"#;
        let order = parse_rerank_order(content, 3).unwrap();
        assert_eq!(order, vec![2, 1, 0]);
    }
}
