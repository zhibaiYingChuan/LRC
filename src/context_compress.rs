//! ============================================================
//! 许可证: Apache 2.0
//! 本文件实现「会话上下文压缩」，属于基础层 (Layer 1)。
//! ============================================================
//!
//! # 职责
//!
//! 给任意宿主（Trae / Claude Code / Codex / Cursor / 自研 Agent）提供**与宿主无关**
//! 的确定性上下文压缩：输入一段会话消息列表，输出
//!
//! 1. 可直接回灌模型的压缩后消息（system 消息 + 摘要 checkpoint + 最近消息）；
//! 2. 可读摘要文本（`summary`）；
//! 3. 从较早消息按规则提炼的结论（`facts`，可再传 `/v1/context/absorb`）；
//! 4. 压缩前后统计（`stats`）。
//!
//! # 压缩策略（确定性，零 LLM 调用）
//!
//! - **固定保留**：`system` / `developer` 消息原文（可用 `keep_system=false` 关掉）；
//! - **最近消息**：保留最近 `keep_recent` 条（至少 1 条），并按工具调用配对规则
//!   向前扩展到发起 `tool_calls` 的助手消息，避免留下孤立的 `tool` 结果；
//!   无法配对的孤立 `tool` 消息会被剔除（输入只有孤立 tool 时输出可能为空）；
//!   若预算极紧且最后一条是 tool 结果、其 assistant 被丢弃，则这对消息整体丢弃
//!   （此时保留区可以为空，优先保证不留孤立 tool 与满足预算）；
//! - **较早消息**：整段替换为一条摘要 checkpoint：
//!   复用 [`crate::context_distill::distill_transcript`] 提炼决策 / 约束 / 结论 / 报错，
//!   并保留较早用户请求的要点与工具调用的一行摘要；
//! - **推理内容**：`reasoning` / `reasoning_content` / `thinking` 字段与
//!   `thinking` 内容块一律丢弃（无论新旧消息）——它们不参与后续决策且通常占上下文大头；
//! - **预算**：总字符（含 system 与扩展字段）超过 `max_chars` 时，先压缩摘要，
//!   再从最早保留消息开始丢弃（连带清理变孤立的 tool 结果），最后截断单条消息的
//!   `content` 与 `extra`。任何额外裁剪都会在 `stats.budget_truncated` 标记。
//!
//! # 边界
//!
//! - **不写库、不访问网络、不读文件**（纯函数，便于任意宿主调用与单测）；
//! - **不重写保留区里的图片**（多段数组中的 image 块原样透传；统计时按 `[图片]` 占位计）。
//!   唯一例外是预算硬截断（第 ③ 步）：极端预算下会把最后一条消息压平为纯文本，
//!   此时图片块不保留——否则无法满足 `max_chars` 契约；
//! - `keep_system=false` 时 system/developer 消息不固定保留，而是按普通消息参与
//!   摘要提炼 / 保留区规则；
//! - **协议边界**：输出按 **OpenAI Chat Completions 消息契约**（`role` + `content`
//!   字符串/多段数组，工具配对通过 `tool_calls[].id` 与 `tool_call_id`）。Anthropic
//!   Messages 等协议（system 顶层参数、仅 user/assistant、`tool_use`/`tool_result`
//!   块、严格角色交替）需调用方自行适配；摘要 checkpoint 固定为 `role=user`，
//!   若保留区首条也是 user 会出现连续 user（OpenAI 允许，Anthropic 不允许）；
//! - **预算口径**：`max_chars` / `max_recent_message_chars` 约束的是**文本负载**
//!   （图片等非文本块按 `[图片]` 占位计，不限制 base64 体积）；真实序列化体积见
//!   `stats.payload_chars`。保留区非字符串 content 的文本负载超过单条上限时，会
//!   降级为截断后的纯文本（图片块随之变占位符）。仅 system 消息或 system+摘要下限
//!   本身超过 `max_chars` 时无法继续收敛，此时 `budget_truncated=true` 且输出允许超预算；
//! - 不保证语义无损：摘要只保留规则可识别的结论与一行工具结果，细节需回查原始会话。

use crate::context_distill::{distill_transcript, DistillConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 压缩后总字符预算的默认值（约 12K tokens，覆盖常见模型窗口）。
pub const DEFAULT_MAX_CHARS: usize = 48_000;

/// 单次压缩最多接受的消息条数（REST 与 MCP 共用同一上限，避免两处硬编码漂移）。
pub const MAX_INPUT_MESSAGES: usize = 5_000;

/// 预算下限：低于该值摘要已无法保留有效信息，直接夹取到下限。
const MIN_MAX_CHARS: usize = 512;

/// 预算上限：防止调用方传入极大值导致统计/截断扫描过慢。
const MAX_MAX_CHARS: usize = 4_000_000;

/// `keep_recent` 上限，防止一次保留过多消息使压缩失去意义。
const MAX_KEEP_RECENT: usize = 500;

/// 从旧消息提炼事实的条数上限。
const MAX_FACTS_LIMIT: usize = 100;

/// 送去 `distill_transcript` 的旧消息文本上限（字符）。超出时取末尾——
/// 越靠近当前的消息越可能包含仍有效的结论。
const MAX_DISTILL_INPUT_CHARS: usize = 200_000;

/// 摘要中保留的较早用户请求条数上限。
const MAX_USER_REQUESTS: usize = 10;

/// 摘要中保留的工具调用摘要条数上限。
const MAX_TOOL_DIGESTS: usize = 12;

/// 单条用户请求要点 / 工具摘要的字符上限。
const MAX_USER_REQUEST_CHARS: usize = 160;
const MAX_TOOL_DIGEST_CHARS: usize = 140;

/// 摘要 checkpoint 在预算裁剪时允许保留的最小字符数。
const SUMMARY_MIN_CHARS: usize = 200;

/// 需要从消息顶层字段中剥离的推理字段名。
const REASONING_KEYS: &[&str] = &["reasoning", "reasoning_content", "thinking"];

/// 判断工具结果是否含明显的错误信号（仅用于摘要标注，不参与语义判定）。
///
/// 刻意要求冒号 / 强模式，避免「测试通过，无错误」这类正常输出被误标成 ❌。
const TOOL_ERROR_MARKERS: &[&str] = &[
    "error:",
    "panic:",
    "panicked",
    "traceback",
    "exception:",
    "command failed",
    "compilation failed",
    "exit code 1",
    "exit code 2",
    "报错：",
    "错误：",
    "失败：",
    "异常：",
    "编译失败",
    "运行失败",
];

/// 压缩配置。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CompressConfig {
    /// 压缩后消息文本负载总字符预算（默认 48000，范围 512..=4_000_000）。
    /// 文本负载口径：图片等非文本块按占位符计，不含 base64 体积；真实 JSON 体积见
    /// `stats.payload_chars`。system 原文与 200 字摘要下限不可截断，极端情况下输出可超预算。
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    /// 保留最近 N 条非 system 消息原文（默认 6；通常最近 1 条始终保留——
    /// 唯一例外是预算极紧且最后一条为孤立/失去 assistant 的 tool 结果时被整体剔除）。
    #[serde(default = "default_keep_recent")]
    pub keep_recent: usize,
    /// 是否原文保留 `system` / `developer` 消息（默认 true）。
    /// 设为 false 时它们按普通消息参与摘要提炼 / 保留区规则。
    #[serde(default = "default_keep_system")]
    pub keep_system: bool,
    /// 摘要文本字符上限（默认 8000，范围 200..=max_chars）。
    #[serde(default = "default_max_summary_chars")]
    pub max_summary_chars: usize,
    /// 保留区单条消息的字符上限（默认 12000；仅对字符串 content 生效）。
    #[serde(default = "default_max_recent_message_chars")]
    pub max_recent_message_chars: usize,
    /// 从旧消息提炼的事实条数上限（默认 24，范围 1..=100）。
    #[serde(default = "default_max_facts")]
    pub max_facts: usize,
}

fn default_max_chars() -> usize {
    DEFAULT_MAX_CHARS
}
fn default_keep_recent() -> usize {
    6
}
fn default_keep_system() -> bool {
    true
}
fn default_max_summary_chars() -> usize {
    8_000
}
fn default_max_recent_message_chars() -> usize {
    12_000
}
fn default_max_facts() -> usize {
    24
}

impl Default for CompressConfig {
    fn default() -> Self {
        Self {
            max_chars: DEFAULT_MAX_CHARS,
            keep_recent: 6,
            keep_system: true,
            max_summary_chars: 8_000,
            max_recent_message_chars: 12_000,
            max_facts: 24,
        }
    }
}

impl CompressConfig {
    /// 归一化配置：夹取越界值，保证各字段彼此自洽（摘要上限不超过总预算等）。
    fn normalized(&self) -> Self {
        let max_chars = self.max_chars.clamp(MIN_MAX_CHARS, MAX_MAX_CHARS);
        let max_summary_chars = self.max_summary_chars.clamp(SUMMARY_MIN_CHARS, max_chars);
        let max_recent_message_chars = self.max_recent_message_chars.clamp(200, max_chars);
        Self {
            max_chars,
            keep_recent: self.keep_recent.min(MAX_KEEP_RECENT),
            keep_system: self.keep_system,
            max_summary_chars,
            max_recent_message_chars,
            max_facts: self.max_facts.clamp(1, MAX_FACTS_LIMIT),
        }
    }
}

/// 一条输入 / 输出消息（与 OpenAI Chat Completions 消息结构兼容，并保留宿主扩展字段）。
///
/// `content` 可以是字符串、多段数组（`text` / `image_url` 等）或对象；
/// 其余未知字段（如 `tool_calls`）通过 `extra` 原样透传，输出保留区消息时不会丢结构。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompressMessage {
    /// 角色：system / developer / user / assistant / tool / function 或宿主自定义。
    #[serde(default)]
    pub role: String,
    /// 消息内容：字符串、多段数组或对象。
    #[serde(default)]
    pub content: Value,
    /// 可选：工具名（`role=tool` 时通常是函数名）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// 可选：工具调用 ID（对应 assistant 消息里的 tool_calls[].id）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// 可选：工具结果是否为错误。
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
    /// 其余宿主字段（tool_calls 等）。输出保留消息时会移除推理字段。
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// 从旧消息提炼出的一条结构化事实（可直接传给 `/v1/context/absorb` 的 `items`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompressedFact {
    /// 类型：decision | preference | fact | code_context（与记忆类型对齐）。
    pub kind: String,
    /// 带标签前缀的内容，如 `[决策] 用 RwLock 替代 Mutex`。
    pub content: String,
}

/// 压缩前后统计（字符口径为文本负载字符数，不含 JSON 结构开销）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompressStats {
    /// 输入消息条数。
    pub original_messages: usize,
    /// 输出消息条数。
    pub compressed_messages: usize,
    /// 输入文本负载字符数（含推理字段）。
    pub original_chars: usize,
    /// 输出文本负载字符数（推理字段已剥离）。
    pub compressed_chars: usize,
    /// 节省字符数（`original_chars - compressed_chars`）。
    pub saved_chars: usize,
    /// 节省比例（0.0..=1.0）。
    pub saved_ratio: f32,
    /// 被剥离的推理内容字符数。
    pub dropped_reasoning_chars: usize,
    /// 被摘要替换的旧消息条数。
    pub compressed_old_messages: usize,
    /// 最终保留的最近消息条数。
    pub kept_recent_messages: usize,
    /// 输出消息 JSON 序列化后的字符数（含图片 base64 等非文本负载）。
    /// `compressed_chars` 是文本负载口径；两者差值即非文本/结构开销，供调用方判断真实报文体积。
    pub payload_chars: usize,
    /// 是否发生过额外裁剪（单条超限截断 / 预算删消息 / 压缩摘要 / 丢弃孤立 tool），
    /// 或最终输出仍超过 `max_chars`（system 原文或摘要下限无法再收敛时）。
    pub budget_truncated: bool,
}

/// 压缩结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressResult {
    /// 可直接回灌模型的压缩后消息：system 消息 + 摘要 checkpoint + 最近消息。
    pub messages: Vec<CompressMessage>,
    /// 摘要文本（也是 checkpoint 消息的正文；无旧消息时为空串）。
    pub summary: String,
    /// 从旧消息按规则提炼的结论/报错。
    pub facts: Vec<CompressedFact>,
    /// 压缩前后统计。
    pub stats: CompressStats,
}

/// 压缩一段会话消息。
///
/// 详见模块文档的压缩策略与边界；本函数是纯函数，不读写任何外部状态。
pub fn compress_messages(messages: &[CompressMessage], config: &CompressConfig) -> CompressResult {
    let cfg = config.normalized();
    let original_messages = messages.len();
    // 原文统计需含 content 内的 thinking 块：`content_text` 会跳过它们，
    // 若不计入会导致 dropped_reasoning_chars > saved_chars，统计口径自相矛盾。
    let original_chars: usize = messages
        .iter()
        .map(|message| message_chars(message) + thinking_blocks_chars(&message.content))
        .sum();

    // 1. 拆分：system 消息原文固定保留，其余进入正文。
    let mut pinned_system: Vec<&CompressMessage> = Vec::new();
    let mut body: Vec<&CompressMessage> = Vec::new();
    for message in messages {
        if cfg.keep_system && role_kind(&message.role) == RoleKind::System {
            pinned_system.push(message);
        } else {
            body.push(message);
        }
    }

    // 只有 system 消息（或输入为空）：无需压缩，仅剥离推理字段。
    if body.is_empty() {
        let mut output = Vec::with_capacity(pinned_system.len());
        let mut dropped_reasoning_chars = 0usize;
        for message in &pinned_system {
            let (prepared, dropped, _) = strip_for_output(message, usize::MAX);
            dropped_reasoning_chars += dropped;
            output.push(prepared);
        }
        let compressed_chars: usize = output.iter().map(message_chars).sum();
        let payload_chars = payload_chars(&output);
        let saved_chars = original_chars.saturating_sub(compressed_chars);
        let stats = CompressStats {
            original_messages,
            compressed_messages: output.len(),
            original_chars,
            compressed_chars,
            payload_chars,
            saved_chars,
            saved_ratio: ratio(saved_chars, original_chars),
            dropped_reasoning_chars,
            compressed_old_messages: 0,
            kept_recent_messages: 0,
            // system 原文不截断：若其本身就超过预算，如实标记而非谎报已裁剪
            budget_truncated: compressed_chars > cfg.max_chars,
        };
        return CompressResult {
            messages: output,
            summary: String::new(),
            facts: Vec::new(),
            stats,
        };
    }

    // 2. 划分「旧消息」与「最近保留区」。
    let keep_n = cfg.keep_recent.max(1).min(body.len());
    let mut tail_start = body.len().saturating_sub(keep_n);
    // 工具配对：保留区若以 tool 结果开头，说明发起它的 assistant 被切在旧区，
    // 向前扩展到该 assistant，避免输出里出现孤立的 tool 消息（OpenAI 兼容 API 会拒收）。
    while tail_start > 0 && role_kind(&body[tail_start].role) == RoleKind::Tool {
        tail_start -= 1;
    }
    let old = &body[..tail_start];
    // 异常输入保护：保留区里无法与紧邻 assistant 的 tool_calls 配对的 tool 消息
    // （宿主可能在 tool 前插入 user 提醒，或 tool_call_id 不匹配/缺失）直接剔除，
    // 避免输出被 OpenAI 兼容 API 拒收；随后再清掉 assistant 上无回应的 tool_calls。
    let mut recent: Vec<CompressMessage> = Vec::with_capacity(body.len() - tail_start);
    // 上一条非 tool 消息若是 assistant，记录它声明的 tool_call id；连续多条 tool 结果
    // 共用同一组声明（并行 tool_call 合法）。
    let mut last_assistant_ids: Option<Vec<String>> =
        if tail_start > 0 && role_kind(&body[tail_start - 1].role) == RoleKind::Assistant {
            let ids = tool_call_ids(body[tail_start - 1]);
            if ids.is_empty() {
                None
            } else {
                Some(ids)
            }
        } else {
            None
        };
    for message in &body[tail_start..] {
        let kind = role_kind(&message.role);
        if kind == RoleKind::Tool {
            let matched = match &last_assistant_ids {
                Some(ids) => match message.tool_call_id.as_deref() {
                    Some(id) => ids.iter().any(|declared| declared == id),
                    // 没带 id：仅在 assistant 只声明一个调用时宽容视为配对
                    None => ids.len() == 1,
                },
                None => false,
            };
            if !matched {
                continue;
            }
            recent.push((*message).clone());
        } else {
            last_assistant_ids = if kind == RoleKind::Assistant {
                let ids = tool_call_ids(message);
                if ids.is_empty() {
                    None
                } else {
                    Some(ids)
                }
            } else {
                None
            };
            recent.push((*message).clone());
        }
    }
    // 清理 assistant 上「没有紧邻 tool 结果回应」的 tool_calls 条目（含结果被剔除的情况）
    sanitize_tool_pairs(&mut recent);

    // 3. 旧消息 → 摘要素材（规则提炼 + 用户请求要点 + 工具一行摘要）。
    let old_chars: usize = old.iter().map(|message| message_chars(message)).sum();
    let mut facts: Vec<CompressedFact> = Vec::new();
    let mut summary = String::new();
    if !old.is_empty() {
        let (distilled, user_requests, tool_digests, omitted_tools) =
            extract_summary_material(old, &cfg);
        facts = distilled;
        summary = render_summary(
            old.len(),
            old_chars,
            &facts,
            &user_requests,
            &tool_digests,
            omitted_tools,
            cfg.max_summary_chars,
        );
    }

    // 4. 组装输出：system 原文 + 摘要 checkpoint + 最近消息（剥离推理、单条限长）。
    let mut output: Vec<CompressMessage> = Vec::new();
    let mut dropped_reasoning_chars = 0usize;
    let mut budget_truncated = false;
    for message in &pinned_system {
        let (prepared, dropped, _) = strip_for_output(message, usize::MAX);
        dropped_reasoning_chars += dropped;
        output.push(prepared);
    }
    let mut checkpoint_slot: Option<usize> = None;
    if !summary.is_empty() {
        output.push(make_checkpoint(summary.clone()));
        checkpoint_slot = Some(output.len() - 1);
    }
    let recent_start = output.len();
    for message in &recent {
        let (prepared, dropped, truncated) =
            strip_for_output(message, cfg.max_recent_message_chars);
        dropped_reasoning_chars += dropped;
        budget_truncated |= truncated;
        output.push(prepared);
    }

    // 5. 预算收敛：超过 max_chars 时按「摘要 → 最旧保留消息 → 单条硬截断」顺序处理。
    enforce_budget(
        &mut output,
        checkpoint_slot,
        recent_start,
        &cfg,
        &mut summary,
        &mut budget_truncated,
    );

    // 6. 统计。
    let compressed_chars: usize = output.iter().map(message_chars).sum();
    let payload_chars = payload_chars(&output);
    let saved_chars = original_chars.saturating_sub(compressed_chars);
    // 预算收敛后仍可能超（system 原文/摘要下限不可截断）：如实标记
    let budget_truncated = budget_truncated || compressed_chars > cfg.max_chars;
    let stats = CompressStats {
        original_messages,
        compressed_messages: output.len(),
        original_chars,
        compressed_chars,
        payload_chars,
        saved_chars,
        saved_ratio: ratio(saved_chars, original_chars),
        dropped_reasoning_chars,
        compressed_old_messages: old.len(),
        kept_recent_messages: output.len().saturating_sub(recent_start),
        budget_truncated,
    };
    CompressResult {
        messages: output,
        summary,
        facts,
        stats,
    }
}

/// 角色归类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoleKind {
    System,
    User,
    Assistant,
    Tool,
    Other,
}

fn role_kind(role: &str) -> RoleKind {
    match role.trim().to_ascii_lowercase().as_str() {
        "system" | "developer" => RoleKind::System,
        "user" | "human" => RoleKind::User,
        "assistant" | "model" | "ai" => RoleKind::Assistant,
        "tool" | "function" | "tool_result" => RoleKind::Tool,
        _ => RoleKind::Other,
    }
}

fn ratio(part: usize, total: usize) -> f32 {
    if total == 0 {
        0.0
    } else {
        part as f32 / total as f32
    }
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// 精确截断到 `max_chars` 个字符（含省略号）。`max_chars == 0` 返回空串。
fn truncate_chars(text: &str, max_chars: usize) -> String {
    if char_len(text) <= max_chars {
        return text.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn take_last_chars(text: &str, max_chars: usize) -> String {
    let total = char_len(text);
    if total <= max_chars {
        return text.to_string();
    }
    text.chars().skip(total - max_chars).collect()
}

/// 从 content（字符串 / 多段数组 / 对象）抽取可读文本。
///
/// - 图片块 → `[图片]` 占位（不展开 base64）；
/// - `thinking` / `reasoning` 块 → 跳过（不计入正文）；
/// - 未知对象 → 紧凑 JSON（截断 400 字符），避免把未知结构静默当空。
fn content_text(value: &Value) -> String {
    let mut out = String::new();
    extract_value_text(value, &mut out, 0);
    out
}

fn extract_value_text(value: &Value, out: &mut String, depth: usize) {
    if depth > 8 {
        return;
    }
    match value {
        Value::Null => {}
        Value::String(text) => push_piece(out, text),
        Value::Array(items) => {
            for item in items {
                extract_value_text(item, out, depth + 1);
            }
        }
        Value::Object(map) => {
            let raw_kind = map.get("type").and_then(|v| v.as_str()).unwrap_or("");
            // 无 type 但带非空 thinking 字段的对象也是推理块：与
            // `content_is_thinking_block` 同口径，避免同一段 thinking 既在
            // `thinking_blocks_chars` 计入、又在原文统计里被 JSON 兜底再计一次。
            if raw_kind.is_empty() {
                if let Some(text) = map.get("thinking").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        return;
                    }
                }
            }
            let kind = raw_kind.to_ascii_lowercase();
            match kind.as_str() {
                "image" | "image_url" | "input_image" => {
                    push_piece(out, "[图片]");
                    return;
                }
                "input_file" | "input_audio" | "document" | "file" => {
                    push_piece(out, "[附件]");
                    return;
                }
                "thinking" | "reasoning" | "redacted_thinking" => return,
                _ => {}
            }
            for key in ["text", "output", "input"] {
                if let Some(Value::String(text)) = map.get(key) {
                    push_piece(out, text);
                    return;
                }
            }
            if let Some(content_value) = map.get("content") {
                match content_value {
                    Value::String(text) => {
                        push_piece(out, text);
                        return;
                    }
                    Value::Array(_) | Value::Object(_) => {
                        // tool_result 等块的 content 可能是嵌套多段内容：递归提取正文
                        let before = out.len();
                        extract_value_text(content_value, out, depth + 1);
                        if out.len() > before {
                            return;
                        }
                    }
                    _ => {}
                }
            }
            // 其他块（如 tool_use）：退回紧凑 JSON 摘要，避免整段丢失语义入口。
            let raw = Value::Object(map.clone()).to_string();
            let truncated = truncate_chars(&raw, 400);
            push_piece(out, &truncated);
        }
        other => {
            let raw = other.to_string();
            let truncated = truncate_chars(&raw, 400);
            push_piece(out, &truncated);
        }
    }
}

fn push_piece(out: &mut String, piece: &str) {
    if piece.trim().is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(piece);
}

/// 推理字段的字符数（用于统计；推理在输出中不保留）。
fn value_text_chars(value: &Value) -> usize {
    char_len(&content_text(value))
}

/// 判断是否 thinking 类内容块：显式 `type` 匹配，或无 `type` 但带非空 `thinking` 字段。
fn content_is_thinking_block(item: &Value) -> bool {
    if let Some(kind) = item.get("type").and_then(|v| v.as_str()) {
        return matches!(
            kind.to_ascii_lowercase().as_str(),
            "thinking" | "reasoning" | "redacted_thinking"
        );
    }
    item.get("thinking")
        .and_then(|v| v.as_str())
        .map(|text| !text.is_empty())
        .unwrap_or(false)
}

fn block_payload_chars(item: &Value) -> usize {
    for key in ["thinking", "text", "reasoning", "content"] {
        if let Some(Value::String(text)) = item.get(key) {
            return char_len(text);
        }
    }
    serde_json::to_string(item)
        .map(|s| char_len(&s))
        .unwrap_or(0)
}

/// 从 content 中移除 thinking 类内容块（递归处理嵌套数组与顶层单对象），
/// 返回 (清理后的 content, 丢弃字符数)。
fn strip_thinking_blocks(content: &Value) -> (Value, usize) {
    match content {
        Value::Array(items) => {
            let mut kept = Vec::with_capacity(items.len());
            let mut dropped = 0usize;
            for item in items {
                if content_is_thinking_block(item) {
                    dropped += block_payload_chars(item);
                } else if item.is_array() {
                    let (nested, nested_dropped) = strip_thinking_blocks(item);
                    dropped += nested_dropped;
                    kept.push(nested);
                } else {
                    kept.push(item.clone());
                }
            }
            (Value::Array(kept), dropped)
        }
        Value::Object(_) if content_is_thinking_block(content) => {
            (Value::Null, block_payload_chars(content))
        }
        other => (other.clone(), 0),
    }
}

/// 统计 content 内 thinking/reasoning 块的字符数（仅用于原文统计口径）。
fn thinking_blocks_chars(content: &Value) -> usize {
    let mut total = 0usize;
    count_thinking_blocks(content, &mut total, 0);
    total
}

fn count_thinking_blocks(value: &Value, total: &mut usize, depth: usize) {
    if depth > 8 {
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                if content_is_thinking_block(item) {
                    *total += block_payload_chars(item);
                } else {
                    count_thinking_blocks(item, total, depth + 1);
                }
            }
        }
        Value::Object(_) if content_is_thinking_block(value) => {
            *total += block_payload_chars(value);
        }
        _ => {}
    }
}

/// 生成输出用消息：剥离推理字段与 thinking 块；字符串 content 超长时截断。
///
/// 返回 `(消息, 剥离的推理字符数, 是否发生截断)`。
fn strip_for_output(
    message: &CompressMessage,
    max_content_chars: usize,
) -> (CompressMessage, usize, bool) {
    let mut dropped_reasoning = 0usize;
    let mut extra = Map::new();
    for (key, value) in &message.extra {
        if REASONING_KEYS
            .iter()
            .any(|reasoning_key| reasoning_key.eq_ignore_ascii_case(key))
        {
            dropped_reasoning += value_text_chars(value);
        } else {
            extra.insert(key.clone(), value.clone());
        }
    }
    let (mut content, thinking_chars) = strip_thinking_blocks(&message.content);
    dropped_reasoning += thinking_chars;

    let mut truncated = false;
    if max_content_chars != usize::MAX {
        // 统一按「文本负载」判定：非字符串 content（数组/对象）若文本负载超限，
        // 降级为截断后的纯文本（图片等非文本块随之变占位符），保证单条文本负载
        // 不超过上限；文本负载未超限时（如「短文本 + 图片」）原样保留结构。
        let text = content_text(&content);
        let len = char_len(&text);
        if len > max_content_chars {
            // 固定文案（不带数字避免与预留长度形成循环依赖，也避免数字偏小误导）
            let suffix = "\n…（单条消息超出预算，已截断）";
            let suffix_len = char_len(suffix);
            // 预留后缀长度，保证截断结果**不超过** max_content_chars
            //（否则「刚好超限」的消息截断后反而更长，且违反字段契约）。
            let cut = if max_content_chars > suffix_len + 8 {
                let mut head = truncate_chars(&text, max_content_chars - suffix_len);
                head.push_str(suffix);
                head
            } else {
                truncate_chars(&text, max_content_chars)
            };
            content = Value::String(cut);
            truncated = true;
        }
    }

    let out = CompressMessage {
        role: message.role.clone(),
        content,
        name: message.name.clone(),
        tool_call_id: message.tool_call_id.clone(),
        is_error: message.is_error,
        extra,
    };
    (out, dropped_reasoning, truncated)
}

fn extra_chars(extra: &Map<String, Value>) -> usize {
    extra
        .iter()
        .map(|(key, value)| {
            char_len(key)
                + serde_json::to_string(value)
                    .map(|s| char_len(&s))
                    .unwrap_or(0)
        })
        .sum()
}

/// 一条消息的文本负载字符数（content 文本 + 扩展字段 JSON；含推理字段与 tool_calls）。
fn message_chars(message: &CompressMessage) -> usize {
    char_len(&content_text(&message.content)) + extra_chars(&message.extra)
}

fn make_checkpoint(summary: String) -> CompressMessage {
    CompressMessage {
        role: "user".to_string(),
        content: Value::String(summary),
        ..Default::default()
    }
}

/// 取 assistant 消息声明的 tool_call id 列表（OpenAI `tool_calls[].id`）。
fn tool_call_ids(message: &CompressMessage) -> Vec<String> {
    message
        .extra
        .get("tool_calls")
        .and_then(|value| value.as_array())
        .map(|calls| {
            calls
                .iter()
                .filter_map(|call| {
                    call.get("id")
                        .and_then(|id| id.as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 清理 assistant 的 `tool_calls`：只保留紧随其后的连续 tool 结果确有回应的条目；
/// 若全部无回应则删除 `tool_calls` 字段，避免输出被 OpenAI 兼容 API 拒收。
fn sanitize_tool_pairs(messages: &mut [CompressMessage]) {
    let mut index = 0;
    while index < messages.len() {
        if role_kind(&messages[index].role) == RoleKind::Assistant
            && messages[index].extra.contains_key("tool_calls")
        {
            let declared = tool_call_ids(&messages[index]);
            let mut answered: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut next = index + 1;
            while next < messages.len() && role_kind(&messages[next].role) == RoleKind::Tool {
                match messages[next].tool_call_id.as_deref() {
                    Some(id) => {
                        answered.insert(id.to_string());
                    }
                    None if declared.len() == 1 => {
                        answered.insert(declared[0].clone());
                    }
                    None => {}
                }
                next += 1;
            }
            let keep_or_remove =
                if let Some(Value::Array(calls)) = messages[index].extra.get("tool_calls") {
                    let kept: Vec<Value> = calls
                        .iter()
                        .filter(|call| {
                            call.get("id")
                                .and_then(|id| id.as_str())
                                .map(|id| answered.contains(id))
                                .unwrap_or(false)
                        })
                        .cloned()
                        .collect();
                    if kept.is_empty() {
                        true
                    } else {
                        messages[index]
                            .extra
                            .insert("tool_calls".to_string(), Value::Array(kept));
                        false
                    }
                } else {
                    false
                };
            if keep_or_remove {
                messages[index].extra.remove("tool_calls");
            }
        }
        index += 1;
    }
}

/// 输出消息紧凑 JSON 序列化后的字符数（真实报文体积口径）。
fn payload_chars(output: &[CompressMessage]) -> usize {
    serde_json::to_string(output)
        .map(|json| char_len(&json))
        .unwrap_or(0)
}

/// 预算收敛（原地修改输出与摘要文本）。
fn enforce_budget(
    output: &mut Vec<CompressMessage>,
    checkpoint_slot: Option<usize>,
    recent_start: usize,
    cfg: &CompressConfig,
    summary: &mut String,
    budget_truncated: &mut bool,
) {
    // 维护逐条字符数与累计值：避免每轮 while 全量重算（文本抽取 + JSON 序列化），
    // 500 条保留消息的极端场景由 O(n²) 降为 O(n)。
    let mut char_counts: Vec<usize> = output.iter().map(message_chars).collect();
    let mut total: usize = char_counts.iter().sum();
    // 上限步数：摘要每次至少减 1 字符或夹到下限，保留消息每次至少删一条；
    // 用消息数 + 64 作护栏，保证任何输入下都不会死循环。
    let mut guard = output.len() + 64;
    while total > cfg.max_chars && guard > 0 {
        guard -= 1;

        // ① 压缩摘要 checkpoint（保留至少 SUMMARY_MIN_CHARS）。
        if let Some(index) = checkpoint_slot {
            if let Value::String(text) = &output[index].content {
                let len = char_len(text);
                if len > SUMMARY_MIN_CHARS {
                    let excess = total - cfg.max_chars;
                    let target = len.saturating_sub(excess + 1).max(SUMMARY_MIN_CHARS);
                    let shrunk = truncate_chars(text, target);
                    output[index].content = Value::String(shrunk.clone());
                    *summary = shrunk;
                    let new_count = message_chars(&output[index]);
                    total = total
                        .saturating_sub(char_counts[index])
                        .saturating_add(new_count);
                    char_counts[index] = new_count;
                    *budget_truncated = true;
                    continue;
                }
            }
        }

        // ② 保留区不止 1 条：丢弃最早一条；因它被删而变成孤立的 tool 结果一并丢弃
        //   （即使它正好是最后一条——孤立 tool 消息会被 OpenAI 兼容 API 拒收）。
        if output.len() > recent_start + 1 {
            output.remove(recent_start);
            total = total.saturating_sub(char_counts.remove(recent_start));
            while output.len() > recent_start
                && role_kind(&output[recent_start].role) == RoleKind::Tool
            {
                output.remove(recent_start);
                total = total.saturating_sub(char_counts.remove(recent_start));
            }
            *budget_truncated = true;
            continue;
        }

        // ③ 只剩最后一条保留消息：按剩余预算截断 content 与 extra 后结束
        //   （再裁就只能动 system 原文了）。extra 如 tool_calls 参数也可能占大量字符，
        //   放不下时整块丢弃，否则只截 content 会让 compressed_chars 仍远超预算。
        //   `available == 0`（system+摘要下限已占满预算）时**不再清空**最后一条消息，
        //   保留原内容并只做标记——清空也满足不了预算，反而丢信息。
        if output.len() > recent_start {
            let others: usize = char_counts[..recent_start].iter().sum();
            let available = cfg.max_chars.saturating_sub(others);
            if available > 0 {
                let mut replaced = output[recent_start].clone();
                if extra_chars(&replaced.extra) > available {
                    replaced.extra.clear();
                }
                let extra_len = extra_chars(&replaced.extra);
                let content_budget = available.saturating_sub(extra_len);
                let text = content_text(&replaced.content);
                replaced.content = Value::String(truncate_chars(&text, content_budget));
                output[recent_start] = replaced;
            }
            *budget_truncated = true;
        }
        break;
    }
}

/// 从旧消息提炼摘要素材。
///
/// 返回 `(结论事实, 用户请求要点, 工具一行摘要, 被省略的工具摘要数)`。
fn extract_summary_material(
    old: &[&CompressMessage],
    cfg: &CompressConfig,
) -> (Vec<CompressedFact>, Vec<String>, Vec<String>, usize) {
    // 3.1 规则提炼：按行拼成文本交给 context_distill（每行视为一轮）。
    //
    // 首行加非 JSON 哨兵：`distill_transcript → split_turns` 只要首行以 `{` 开头就进入
    // JSONL 模式，而旧消息里的工具输出常是紧凑 JSON（无 content 键），会被整行静默丢弃。
    let mut transcript = String::from("[对话记录]");
    for message in old {
        let kind = role_kind(&message.role);
        let text = content_text(&message.content);
        if text.trim().is_empty() {
            continue;
        }
        let cap = match kind {
            RoleKind::User | RoleKind::Assistant => 2_000,
            RoleKind::Tool => 600,
            _ => 1_000,
        };
        transcript.push('\n');
        transcript.push_str(&truncate_chars(&text, cap));
    }
    let transcript = if char_len(&transcript) > MAX_DISTILL_INPUT_CHARS {
        // 截尾后仍保留哨兵，避免又落回 JSONL 模式
        format!(
            "[对话记录]\n{}",
            take_last_chars(&transcript, MAX_DISTILL_INPUT_CHARS)
        )
    } else {
        transcript
    };
    let distill_config = DistillConfig {
        max_items: cfg.max_facts,
        max_chars: 200,
        max_error_blocks: 6,
        min_chars: 8,
        threshold: 2.0,
    };
    let items = distill_transcript(&transcript, &distill_config);
    let facts: Vec<CompressedFact> = items
        .into_iter()
        .map(|item| CompressedFact {
            kind: item.memory_type,
            content: item.content,
        })
        .collect();

    // 3.2 较早用户请求：保留最近若干条要点（按原始顺序输出）。
    let mut user_requests: Vec<String> = Vec::new();
    for message in old.iter().rev() {
        if role_kind(&message.role) != RoleKind::User {
            continue;
        }
        let line = collapse_line(&content_text(&message.content), MAX_USER_REQUEST_CHARS);
        if line.is_empty() || user_requests.iter().any(|existing| existing == &line) {
            continue;
        }
        user_requests.push(line);
        if user_requests.len() >= MAX_USER_REQUESTS {
            break;
        }
    }
    user_requests.reverse();

    // 3.3 工具一行摘要：错误条目优先，其次保留最新的成功条目。
    let mut tool_lines: Vec<(bool, String)> = Vec::new();
    for message in old {
        if role_kind(&message.role) != RoleKind::Tool {
            continue;
        }
        let text = content_text(&message.content);
        let is_error = message.is_error || looks_like_tool_error(&text);
        let name = message
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("tool");
        let first_line = first_line_collapsed(&text, MAX_TOOL_DIGEST_CHARS);
        let status = if is_error { "❌ 错误" } else { "✅" };
        tool_lines.push((is_error, format!("{name}: {status} {first_line}")));
    }
    let total_tools = tool_lines.len();
    let mut selected_indices: Vec<usize> = Vec::new();
    // 先挑最近的错误条目
    for (index, (is_error, _)) in tool_lines.iter().enumerate().rev() {
        if *is_error && selected_indices.len() < MAX_TOOL_DIGESTS {
            selected_indices.push(index);
        }
    }
    // 再用最近的成功条目补足
    for (index, (is_error, _)) in tool_lines.iter().enumerate().rev() {
        if selected_indices.len() >= MAX_TOOL_DIGESTS {
            break;
        }
        if !*is_error {
            selected_indices.push(index);
        }
    }
    selected_indices.sort_unstable();
    let tool_digests: Vec<String> = selected_indices
        .iter()
        .map(|&index| tool_lines[index].1.clone())
        .collect();
    let omitted_tools = total_tools.saturating_sub(tool_digests.len());

    (facts, user_requests, tool_digests, omitted_tools)
}

fn looks_like_tool_error(text: &str) -> bool {
    let lower = text.to_lowercase();
    TOOL_ERROR_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn collapse_line(text: &str, max_chars: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&single, max_chars)
}

fn first_line_collapsed(text: &str, max_chars: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    collapse_line(line, max_chars)
}

/// 渲染摘要文本（按「结论 → 用户请求 → 工具摘要」优先级装入预算）。
fn render_summary(
    old_count: usize,
    old_chars: usize,
    facts: &[CompressedFact],
    user_requests: &[String],
    tool_digests: &[String],
    omitted_tools: usize,
    max_chars: usize,
) -> String {
    let mut out = format!(
        "[LRC 上下文压缩] 已把较早的 {} 条消息（约 {} 字符）压缩为以下摘要；需要细节时请回查原始会话或 recall 记忆库。",
        old_count, old_chars
    );
    let fact_lines: Vec<String> = facts.iter().map(|fact| fact.content.clone()).collect();
    let mut truncated = append_section(&mut out, "关键结论", &fact_lines, max_chars);
    if !truncated {
        truncated = append_section(&mut out, "较早的用户请求", user_requests, max_chars);
    }
    if !truncated {
        let mut tools = tool_digests.to_vec();
        if omitted_tools > 0 {
            tools.push(format!(
                "（另有 {omitted_tools} 条更早的工具调用摘要因篇幅省略）"
            ));
        }
        truncated = append_section(&mut out, "工具调用摘要", &tools, max_chars);
    }
    if facts.is_empty() && user_requests.is_empty() && tool_digests.is_empty() {
        let note = "\n（较早消息中未提炼出可保留的结论）";
        if char_len(&out) + char_len(note) <= max_chars {
            out.push_str(note);
        }
    }
    if truncated {
        let marker = "\n…（摘要已按预算截断）";
        if char_len(&out) + char_len(marker) <= max_chars {
            out.push_str(marker);
        }
    }
    truncate_chars(&out, max_chars)
}

/// 追加一个摘要小节；返回 `true` 表示因预算截断（调用方应停止追加后续小节）。
fn append_section(out: &mut String, title: &str, lines: &[String], max_chars: usize) -> bool {
    if lines.is_empty() {
        return false;
    }
    let header = format!("\n## {title}");
    if char_len(out) + char_len(&header) > max_chars {
        return true;
    }
    out.push_str(&header);
    for line in lines {
        let item = format!("\n- {line}");
        // 预留 2 字符给可能的截断标记
        if char_len(out) + char_len(&item) + 2 > max_chars {
            let remaining = max_chars.saturating_sub(char_len(out)).saturating_sub(2);
            if remaining > 10 {
                out.push_str("\n- ");
                out.push_str(&truncate_chars(line, remaining.saturating_sub(2)));
            }
            return true;
        }
        out.push_str(&item);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(role: &str, content: &str) -> CompressMessage {
        CompressMessage {
            role: role.to_string(),
            content: Value::String(content.to_string()),
            ..Default::default()
        }
    }

    fn msg_with_extra(role: &str, content: &str, extra: Value) -> CompressMessage {
        let mut message = msg(role, content);
        if let Value::Object(map) = extra {
            for (key, value) in map {
                message.extra.insert(key, value);
            }
        }
        message
    }

    #[test]
    fn empty_input_returns_empty_result() {
        let result = compress_messages(&[], &CompressConfig::default());
        assert!(result.messages.is_empty());
        assert!(result.summary.is_empty());
        assert!(result.facts.is_empty());
        assert_eq!(result.stats.original_messages, 0);
        assert_eq!(result.stats.original_chars, 0);
        assert_eq!(result.stats.saved_ratio, 0.0);
    }

    #[test]
    fn long_history_compresses_to_summary_and_keeps_recent() {
        let tool_output = "旧工具输出".repeat(500);
        let mut messages = vec![
            msg("system", "你是编程助手"),
            msg("user", "帮我重构存储层"),
            msg(
                "assistant",
                "我们决定用 RwLock 替代 Mutex，因为需要读并发。",
            ),
            msg("tool", &tool_output),
            msg("user", "继续"),
            msg("assistant", "好的，已完成。"),
        ];
        // tool 消息用 name 标注，便于验证工具摘要
        messages[3].name = Some("Read".to_string());

        let config = CompressConfig {
            keep_recent: 2,
            max_chars: 4000,
            ..Default::default()
        };
        let result = compress_messages(&messages, &config);

        // 系统消息仍在最前
        assert_eq!(result.messages[0].role, "system");
        assert_eq!(result.messages[0].content, json!("你是编程助手"));
        // 摘要 checkpoint 存在且包含提炼出的决策
        assert!(
            result.summary.contains("RwLock"),
            "摘要应包含决策结论：{}",
            result.summary
        );
        assert!(
            result
                .facts
                .iter()
                .any(|fact| fact.content.contains("RwLock")),
            "facts 应包含提炼结论：{:?}",
            result.facts
        );
        // 最近 2 条保留原文（checkpoint 之后）
        let last_two: Vec<&CompressMessage> = result.messages.iter().rev().take(2).rev().collect();
        assert_eq!(last_two[0].role, "user");
        assert_eq!(last_two[0].content, json!("继续"));
        assert_eq!(last_two[1].content, json!("好的，已完成。"));
        // 旧消息条数统计 = 3（旧区 user / assistant / tool 各 1 条，不含 system）
        assert_eq!(result.stats.compressed_old_messages, 3);
        assert!(
            result.stats.saved_chars > 0,
            "应节省字符：{:?}",
            result.stats
        );
        assert!(result.stats.saved_ratio > 0.0);
    }

    #[test]
    fn recent_window_extends_back_to_keep_tool_pairing() {
        let messages = vec![
            msg("user", "开始"),
            msg_with_extra(
                "assistant",
                "读取文件",
                json!({"tool_calls": [{"id": "call_1", "type": "function"}]}),
            ),
            CompressMessage {
                role: "tool".to_string(),
                content: json!("文件内容"),
                tool_call_id: Some("call_1".to_string()),
                name: Some("Read".to_string()),
                ..Default::default()
            },
        ];
        let config = CompressConfig {
            keep_recent: 1,
            ..Default::default()
        };
        let result = compress_messages(&messages, &config);
        // 保留区从最后一条 tool 开始，必须向前扩展到发起它的 assistant
        let roles: Vec<&str> = result.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(
            roles,
            vec!["user", "assistant", "tool"],
            "输出应为：摘要 checkpoint + assistant/tool 配对"
        );
        // 保留区中 tool 必须紧跟在 assistant 之后
        let assistant_index = roles
            .iter()
            .position(|role| *role == "assistant")
            .expect("应包含 assistant");
        assert_eq!(roles[assistant_index + 1], "tool");
    }

    #[test]
    fn reasoning_fields_and_thinking_blocks_are_dropped() {
        let mut assistant = msg_with_extra(
            "assistant",
            "结论：采用方案 B。",
            json!({"reasoning_content": "很长的推理过程".repeat(100)}),
        );
        assistant.content = json!([
            {"type": "text", "text": "结论：采用方案 B。"},
            {"type": "thinking", "thinking": "隐藏思考".repeat(100)}
        ]);
        let messages = vec![msg("user", "选哪个方案"), assistant];
        let result = compress_messages(
            &messages,
            &CompressConfig {
                keep_recent: 5,
                ..Default::default()
            },
        );
        let out_assistant = result
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("应保留 assistant 消息");
        assert!(
            !out_assistant.extra.contains_key("reasoning_content"),
            "推理字段必须被剥离"
        );
        let content = out_assistant.content.to_string();
        assert!(
            !content.contains("thinking"),
            "thinking 块必须被剥离：{content}"
        );
        assert!(content.contains("采用方案 B"));
        assert!(result.stats.dropped_reasoning_chars > 0);
    }

    #[test]
    fn budget_truncates_long_recent_messages() {
        let long = "长消息".repeat(1000);
        let messages = vec![msg("user", "问题"), msg("assistant", &long)];
        let config = CompressConfig {
            keep_recent: 2,
            max_chars: 512,
            max_recent_message_chars: 12_000,
            ..Default::default()
        };
        let result = compress_messages(&messages, &config);
        assert!(
            result.stats.compressed_chars <= config.max_chars,
            "压缩后字符应落入预算：{:?}",
            result.stats
        );
        assert!(result.stats.budget_truncated, "应标记发生过预算裁剪");
    }

    #[test]
    fn keep_recent_zero_still_keeps_last_message() {
        let messages = vec![
            msg("user", "第一句"),
            msg("assistant", "第二句"),
            msg("user", "最后一句"),
        ];
        let result = compress_messages(
            &messages,
            &CompressConfig {
                keep_recent: 0,
                ..Default::default()
            },
        );
        let last = result.messages.last().expect("至少保留最后一条");
        assert_eq!(last.content, json!("最后一句"));
    }

    #[test]
    fn array_content_extracts_text_and_marks_images() {
        let messages = vec![CompressMessage {
            role: "user".to_string(),
            content: json!([
                {"type": "text", "text": "看看这张截图里的报错"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
            ]),
            ..Default::default()
        }];
        let result = compress_messages(
            &messages,
            &CompressConfig {
                keep_recent: 5,
                ..Default::default()
            },
        );
        assert_eq!(result.messages.len(), 1);
        let stats = &result.stats;
        assert!(
            stats.original_chars > 0 && stats.original_chars < 100,
            "图片 base64 不应计入文本字符：{:?}",
            stats
        );
        // content 数组本身被原样保留（不重写图片）
        assert!(result.messages[0].content.is_array());
    }

    #[test]
    fn budget_shrinks_summary_and_keeps_summary_in_sync() {
        let mut messages = vec![msg("user", "帮我做重构")];
        for i in 0..8 {
            messages.push(msg(
                "assistant",
                &format!(
                    "我们决定用方案 {i} 替代旧实现，因为这样可以解决并发冲突并减少锁竞争问题。"
                ),
            ));
        }
        messages.push(msg("user", &"最后一条消息内容".repeat(20)));

        let config = CompressConfig {
            keep_recent: 1,
            max_chars: 512,
            max_summary_chars: 512,
            max_recent_message_chars: 512,
            ..Default::default()
        };
        let result = compress_messages(&messages, &config);
        assert!(
            result.stats.budget_truncated,
            "应触发预算裁剪：{:?}",
            result.stats
        );
        assert!(
            result.stats.compressed_chars <= config.max_chars,
            "压缩后字符应落入预算：{:?}",
            result.stats
        );
        // 步骤 ① 发生的证据：最后一条消息保持原文未被截断（预算靠压缩摘要满足，
        // 而不是走步骤 ②/③ 删除或截断最近消息）
        assert_eq!(
            result.messages.last().unwrap().content,
            json!("最后一条消息内容".repeat(20)),
            "最近消息应保持原文"
        );
        assert_eq!(result.messages.len(), 2, "应为 checkpoint + 最近消息");
        // summary 必须与输出里的 checkpoint 正文保持一致
        assert!(
            result
                .messages
                .iter()
                .any(|m| m.content == json!(result.summary)),
            "summary 与 checkpoint 正文不同步"
        );
    }

    #[test]
    fn orphan_tool_only_input_is_dropped() {
        let messages = vec![CompressMessage {
            role: "tool".to_string(),
            content: json!("孤立工具输出"),
            ..Default::default()
        }];
        let result = compress_messages(&messages, &CompressConfig::default());
        assert!(
            result.messages.is_empty(),
            "无配对 assistant 的孤立 tool 输入应被剔除"
        );
        assert_eq!(result.stats.compressed_messages, 0);
    }

    #[test]
    fn budget_drop_never_leaves_orphan_tool_message() {
        let long_tool = "工具输出".repeat(400);
        let messages = vec![
            msg("user", "开始"),
            msg_with_extra(
                "assistant",
                "调用工具",
                json!({"tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "Read", "arguments": "{}"}}]}),
            ),
            CompressMessage {
                role: "tool".to_string(),
                content: json!(long_tool),
                tool_call_id: Some("call_1".to_string()),
                name: Some("Read".to_string()),
                ..Default::default()
            },
        ];
        let config = CompressConfig {
            keep_recent: 2,
            max_chars: 512,
            max_recent_message_chars: 512,
            ..Default::default()
        };
        let result = compress_messages(&messages, &config);
        assert!(
            result.stats.compressed_chars <= config.max_chars,
            "压缩后字符应落入预算：{:?}",
            result.stats
        );
        // 输出中不允许出现「前一条不是 assistant」的 tool 消息
        let mut previous_role: Option<&str> = None;
        for message in &result.messages {
            if message.role == "tool" {
                assert_eq!(previous_role, Some("assistant"), "出现孤立 tool 消息");
            }
            previous_role = Some(message.role.as_str());
        }
    }

    #[test]
    fn budget_hard_truncation_covers_extra_payload() {
        let messages = vec![msg_with_extra(
            "assistant",
            "无正文",
            json!({"custom_payload": "x".repeat(3000)}),
        )];
        let config = CompressConfig {
            keep_recent: 1,
            max_chars: 512,
            max_recent_message_chars: 12_000,
            ..Default::default()
        };
        let result = compress_messages(&messages, &config);
        assert!(
            result.stats.compressed_chars <= config.max_chars,
            "extra 也必须纳入预算：{:?}",
            result.stats
        );
        assert!(result.stats.budget_truncated);
        assert!(result.messages[0].extra.is_empty(), "超额 extra 应被清空");
    }

    #[test]
    fn dangling_tool_calls_are_removed() {
        let messages = vec![
            msg("user", "开始"),
            msg_with_extra(
                "assistant",
                "调用工具",
                json!({"tool_calls": [{"id": "call_1", "type": "function"}]}),
            ),
            msg("user", "提醒一下"),
            CompressMessage {
                role: "tool".to_string(),
                content: json!("工具结果"),
                tool_call_id: Some("call_1".to_string()),
                name: Some("Read".to_string()),
                ..Default::default()
            },
        ];
        let result = compress_messages(&messages, &CompressConfig::default());
        assert!(
            result.messages.iter().all(|m| m.role != "tool"),
            "不匹配的 tool 结果应被剔除"
        );
        let assistant = result
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("应保留 assistant 正文");
        assert!(
            !assistant.extra.contains_key("tool_calls"),
            "无回应的 tool_calls 必须被移除：{:?}",
            assistant.extra
        );
    }

    #[test]
    fn tool_result_with_mismatched_id_is_dropped() {
        let messages = vec![
            msg_with_extra(
                "assistant",
                "调用工具",
                json!({"tool_calls": [{"id": "call_1", "type": "function"}]}),
            ),
            CompressMessage {
                role: "tool".to_string(),
                content: json!("错误 id 的结果"),
                tool_call_id: Some("call_999".to_string()),
                name: Some("Read".to_string()),
                ..Default::default()
            },
        ];
        let result = compress_messages(&messages, &CompressConfig::default());
        assert!(result.messages.iter().all(|m| m.role != "tool"));
        let assistant = result
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("应保留 assistant");
        assert!(!assistant.extra.contains_key("tool_calls"));
    }

    #[test]
    fn array_content_long_text_is_truncated_to_cap() {
        let messages = vec![CompressMessage {
            role: "user".to_string(),
            content: json!([
                {"type": "text", "text": "长文本".repeat(100)},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
            ]),
            ..Default::default()
        }];
        let config = CompressConfig {
            keep_recent: 5,
            max_recent_message_chars: 200,
            ..Default::default()
        };
        let result = compress_messages(&messages, &config);
        assert!(result.stats.budget_truncated, "超长数组文本应触发截断标记");
        let text = result.messages[0]
            .content
            .as_str()
            .expect("超长文本负载应降级为纯文本");
        assert!(
            char_len(text) <= 200,
            "单条文本负载应 ≤ 上限：{}",
            char_len(text)
        );
    }

    #[test]
    fn system_only_over_budget_is_reported() {
        let messages = vec![msg("system", &"x".repeat(600))];
        let config = CompressConfig {
            max_chars: 512,
            ..Default::default()
        };
        let result = compress_messages(&messages, &config);
        assert_eq!(result.messages.len(), 1);
        assert!(
            result.stats.compressed_chars > config.max_chars,
            "system 原文不截断，允许超预算"
        );
        assert!(
            result.stats.budget_truncated,
            "超预算必须如实标记，不能谎报未裁剪"
        );
    }

    #[test]
    fn image_payload_is_reported_in_payload_chars() {
        let data_url = format!("data:image/png;base64,{}", "A".repeat(5000));
        let messages = vec![CompressMessage {
            role: "user".to_string(),
            content: json!([
                {"type": "text", "text": "看图"},
                {"type": "image_url", "image_url": {"url": data_url}}
            ]),
            ..Default::default()
        }];
        let config = CompressConfig {
            max_chars: 512,
            keep_recent: 5,
            ..Default::default()
        };
        let result = compress_messages(&messages, &config);
        assert!(
            result.messages[0].content.is_array(),
            "短文本 + 图片应保留结构"
        );
        assert!(
            result.stats.payload_chars > 5000,
            "payload_chars 应暴露真实图片体积：{:?}",
            result.stats
        );
        assert!(result.stats.payload_chars > result.stats.compressed_chars);
    }

    #[test]
    fn consecutive_tool_results_keep_full_pair() {
        let messages = vec![
            msg("user", "开始"),
            msg_with_extra(
                "assistant",
                "并行调用",
                json!({"tool_calls": [{"id": "c1"}, {"id": "c2"}]}),
            ),
            CompressMessage {
                role: "tool".to_string(),
                content: json!("结果一"),
                tool_call_id: Some("c1".to_string()),
                name: Some("Read".to_string()),
                ..Default::default()
            },
            CompressMessage {
                role: "tool".to_string(),
                content: json!("结果二"),
                tool_call_id: Some("c2".to_string()),
                name: Some("Read".to_string()),
                ..Default::default()
            },
        ];
        let result = compress_messages(
            &messages,
            &CompressConfig {
                keep_recent: 1,
                ..Default::default()
            },
        );
        let roles: Vec<&str> = result.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, vec!["user", "assistant", "tool", "tool"]);
    }

    #[test]
    fn keep_system_false_does_not_pin_system_message() {
        let messages = vec![
            msg("system", "系统提示词内容"),
            msg("user", "开始"),
            msg("assistant", "好的"),
        ];
        let result = compress_messages(
            &messages,
            &CompressConfig {
                keep_system: false,
                keep_recent: 1,
                ..Default::default()
            },
        );
        assert!(
            result.messages.iter().all(|m| m.role != "system"),
            "关闭 keep_system 后不得再输出 system 原文"
        );
        assert_eq!(result.messages.last().unwrap().content, json!("好的"));
    }

    #[test]
    fn config_is_normalized() {
        let config = CompressConfig {
            max_chars: 10,
            keep_recent: 9999,
            keep_system: true,
            max_summary_chars: 999_999,
            max_recent_message_chars: 1,
            max_facts: 0,
        }
        .normalized();
        assert_eq!(config.max_chars, MIN_MAX_CHARS);
        assert_eq!(config.keep_recent, MAX_KEEP_RECENT);
        assert_eq!(config.max_summary_chars, MIN_MAX_CHARS);
        assert_eq!(config.max_recent_message_chars, 200);
        assert_eq!(config.max_facts, 1);
    }
}
