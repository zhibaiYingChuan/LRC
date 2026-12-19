//! ============================================================
//! 许可证: Apache 2.0
//! 跨宿主「会话交接卡（Session Handoff）」——宿主无关核心实现（v0.11.10）
//! ============================================================
//!
//! # 为什么需要本模块
//!
//! 原先结构化交接卡（本会话 `[LRC]` 结论的重注入）只存在于 Trae 的 PowerShell
//! 钩子里，Claude Code / Cursor / Codex / 通用 MCP 宿主各自没有同一能力。
//! 本模块把「取本会话结论 → 过滤 → 类型标签 → 去重 → 字符预算截断 → 渲染」收敛到
//! 服务端唯一实现，供三处共用：
//!
//! - REST `POST /v1/context/handoff`
//! - MCP 工具 `session_handoff`
//! - CLI `lrc handoff`（只做 HTTP 转发）
//!
//! # 关键口径（与 Trae 旧实现一致，已真机验收）
//!
//! - 只读本会话结论：`event_id == "session:<session_id>"` 且 `tags` 含 `model_declared`；
//!   服务端 `session_id` 只是隐私 scope，本地可信域可能带出更宽可见记忆，因此必须
//!   再做 `event_id` 精确过滤；
//! - **不按 `project` 过滤**：相似合并可能保留旧 project 但把 event_id 改写为当前会话，
//!   按 project 精确匹配会误删合法结论；
//! - 去重键为空白归一后的**小写原始内容**（截断前）；单条内容最多 160 字符（超长加 `…`）；
//! - 总字符预算默认 800（低于 300 回落 800、上限 4000），绝不突破预算；
//! - 无数据时返回空 `text`，由宿主适配器决定回退全局索引还是静默跳过。

use crate::memory_store::{ListFilter, SortBy, SortOrder};
use crate::memory_types::{Memory, MemoryType};
use crate::privacy::{self, TrustMode};
use crate::v1_api::SharedStore;
use serde::{Deserialize, Serialize};

/// 交接卡总字符预算默认值（与 Trae 钩子默认一致）。
pub const DEFAULT_MAX_CHARS: usize = 800;
/// 交接卡总字符预算下限（低于下限时按 800 字避免输出空卡）。
pub const MIN_MAX_CHARS: usize = 300;
/// 交接卡总字符预算上限（防止钩子输出撑爆宿主上下文）。
pub const MAX_MAX_CHARS: usize = 4000;
/// 交接卡最多条数默认值。
pub const DEFAULT_MAX_ITEMS: usize = 12;
/// 交接卡最多条数上限。
pub const MAX_MAX_ITEMS: usize = 50;
/// 单条交接内容的最大字符数。
pub const ITEM_CONTENT_MAX_CHARS: usize = 160;
/// 未指定变体时的默认标题片段。
pub const DEFAULT_VARIANT: &str = "会话交接";

/// 变体名的最大字符数（防止调用方传入超长标题撑爆预算）。
const VARIANT_MAX_CHARS: usize = 40;
/// 查询候选记忆的最小/最大条数（在 `event_id` 精确过滤之前多取一些）。
const FETCH_LIMIT_MIN: usize = 100;
const FETCH_LIMIT_MAX: usize = 500;
/// 返回卡片需包含的会话结论标签。
const REQUIRED_TAG: &str = "model_declared";
/// 截断提示（与旧 Trae 钩子文案保持逐字一致）。
const TRUNCATED_NOTE: &str = "（已按注入预算截断，完整内容用 recall 取回）";
/// 恢复类变体（手动/检测到压缩后）的脚注。
const FOOTER_RECOVERY: &str =
    "—— 以上为本会话已沉淀结论；丢失细节先 recall，继续前先写 [LRC]/remember。";
/// 自动压缩兜底类变体的脚注（宿主无关，不点名 Trae）。
const FOOTER_AUTO: &str = "—— 若本轮对话已被自动压缩，以上为已沉淀结论；丢失细节先 recall。";

/// `POST /v1/context/handoff` / MCP `session_handoff` 的共同请求体。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HandoffRequest {
    /// 宿主会话 ID（必填，空串由服务端统一报 `invalid_input`）
    #[serde(default)]
    pub session_id: Option<String>,
    /// 多租户域必填：用户标识
    #[serde(default)]
    pub user_id: Option<String>,
    /// 变体名（决定标题与脚注；含「自动压缩」使用自动压缩脚注）
    #[serde(default)]
    pub variant: Option<String>,
    /// 卡片总字符预算（缺省 800；低于 300 回落 800，上限 4000）
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// 卡片最多结论条数（缺省 12，夹取 1~50）
    #[serde(default)]
    pub max_items: Option<usize>,
}

impl HandoffRequest {
    /// 归一化后的渲染配置。
    pub fn config(&self) -> HandoffConfig {
        let variant = normalize_variant(self.variant.as_deref());
        let max_chars = match self.max_chars {
            Some(value) if value >= MIN_MAX_CHARS => value.min(MAX_MAX_CHARS),
            // 与旧钩子口径一致：非法或过小的预算回落到默认值，而不是硬拉到下限
            _ => DEFAULT_MAX_CHARS,
        };
        let max_items = self
            .max_items
            .unwrap_or(DEFAULT_MAX_ITEMS)
            .clamp(1, MAX_MAX_ITEMS);
        HandoffConfig {
            variant,
            max_chars,
            max_items,
        }
    }
}

/// 渲染交接卡所需的配置（已归一化）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffConfig {
    pub variant: String,
    pub max_chars: usize,
    pub max_items: usize,
}

impl Default for HandoffConfig {
    fn default() -> Self {
        Self {
            variant: DEFAULT_VARIANT.to_string(),
            max_chars: DEFAULT_MAX_CHARS,
            max_items: DEFAULT_MAX_ITEMS,
        }
    }
}

/// 一条交接卡条目（结构化诊断/模型消费用）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HandoffItem {
    /// 类型标签：决策 / 约束 / 结论 / 报错 / 偏好 / 事实 / 代码 / 记录
    pub label: String,
    /// 单行化并截断后的结论正文
    pub content: String,
    /// 原始 `memory_type`
    pub memory_type: String,
}

/// 一次会话交接卡结果（REST 响应与 MCP 工具共用结构）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HandoffCard {
    pub session_id: String,
    pub variant: String,
    /// 可直接注入上下文/打印的卡片文本；无数据或首条即超预算时为空串
    pub text: String,
    /// 实际上榜条数
    pub count: usize,
    /// 是否因字符预算截断（不含 `max_items` 截断）
    pub truncated: bool,
    /// 实际进入预算的条目（与 `text` 一一对应）
    pub items: Vec<HandoffItem>,
}

/// 交接卡构建失败分类（由 REST/MCP 各自映射为协议错误）。
#[derive(Debug)]
pub enum HandoffError {
    /// 输入非法（如 session_id 为空）→ 400 / -32602
    InvalidInput(String),
    /// 多租户域缺少合法 scope → 400 / -32602
    ScopeRequired(&'static str),
    /// 内部读取失败 → 500 / -32603
    Internal(String),
}

/// 需求方（REST / MCP）共用入口：读取会话记忆并构建交接卡。
///
/// 与旧 Trae 钩子链路同口径：先按 `session_id` 构造隐私 scope 查询带
/// `model_declared` 标签的近期记忆，再由纯函数精确过滤 `event_id == session:<sid>`。
pub async fn get_session_handoff(
    store: SharedStore,
    trust_mode: TrustMode,
    req: HandoffRequest,
) -> Result<HandoffCard, HandoffError> {
    let session_id = req
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|sid| !sid.is_empty())
        .ok_or_else(|| HandoffError::InvalidInput("session_id 不能为空".to_string()))?
        .to_string();
    let user_id = req
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|uid| !uid.is_empty());
    let config = req.config();

    let scope = privacy::resolve(trust_mode, user_id, Some(&session_id))
        .map_err(HandoffError::ScopeRequired)?;
    // 在 event_id 过滤前多取一些候选：按 max_items 放大 8 倍，至少 100、至多 500。
    let limit = config
        .max_items
        .saturating_mul(8)
        .clamp(FETCH_LIMIT_MIN, FETCH_LIMIT_MAX);
    let filter = ListFilter {
        tags: vec![REQUIRED_TAG.to_string()],
        sort_by: SortBy::CreatedAt,
        order: SortOrder::Desc,
        limit,
        offset: 0,
        privacy_context: scope,
        include_expired: false,
        ..Default::default()
    };

    // 列表查询是同步 CPU/锁操作：放到 spawn_blocking，避免大库首次加载阻塞 Tokio worker。
    let store_for_task = store.clone();
    let memories = tokio::task::spawn_blocking(move || {
        let guard = store_for_task.blocking_read();
        guard.list_memories(&filter).map(|(memories, _)| memories)
    })
    .await
    .map_err(|e| HandoffError::Internal(format!("会话结论读取任务异常终止: {e}")))?
    .map_err(|e| HandoffError::Internal(format!("会话结论读取失败: {e}")))?;
    Ok(build_handoff_card(&memories, &session_id, &config))
}

/// 纯函数：从记忆列表中筛选本会话结论并渲染预算内卡片。
///
/// 无副作用、零锁，便于单测覆盖所有过滤/去重/预算边界。
pub fn build_handoff_card(
    memories: &[Memory],
    session_id: &str,
    config: &HandoffConfig,
) -> HandoffCard {
    let session_id = session_id.trim();
    let expected_event_id = format!("session:{session_id}");
    let mut seen = std::collections::HashSet::new();
    let mut seen_display = std::collections::HashSet::new();
    let mut items: Vec<HandoffItem> = Vec::new();
    let mut lines: Vec<String> = Vec::new();

    for memory in memories {
        if items.len() >= config.max_items {
            break;
        }
        if memory.event_id.as_deref() != Some(expected_event_id.as_str()) {
            continue;
        }
        if !memory.tags.iter().any(|tag| tag == REQUIRED_TAG) {
            continue;
        }
        let raw_one_line = convert_one_line(&memory.content);
        if raw_one_line.is_empty() {
            continue;
        }
        // 去重键用截断前的原始归一内容：避免两条前 159 字相同、后续不同的长结论被误判重复。
        let key = raw_one_line.to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let content = trim_one_line(&raw_one_line, ITEM_CONTENT_MAX_CHARS);
        if content.is_empty() {
            continue;
        }
        // 截断后展示文本相同的长结论只保留第一条，避免卡片出现两行一模一样的条目。
        if !seen_display.insert(content.to_lowercase()) {
            continue;
        }
        let label = memory_type_label(&memory.memory_type, &memory.tags);
        let memory_type = memory.memory_type.as_str().to_string();
        lines.push(format!("- [{label}] {content}"));
        items.push(HandoffItem {
            label: label.to_string(),
            content,
            memory_type,
        });
    }

    if items.is_empty() {
        return HandoffCard {
            session_id: session_id.to_string(),
            variant: config.variant.clone(),
            text: String::new(),
            count: 0,
            truncated: false,
            items,
        };
    }

    let footer = if config.variant.contains("自动压缩") {
        FOOTER_AUTO
    } else {
        FOOTER_RECOVERY
    };
    // 变体名里的 `{0}` 不得被预算模板误当成条数占位符。
    let safe_variant = config.variant.replace("{0}", "{ 0 }");
    let header = format!("【LRC 交接卡 · {safe_variant} · 本会话结论 {{0}} 条】");
    let (text, selected, truncated) =
        render_budget_block(&header, &lines, config.max_chars, footer, TRUNCATED_NOTE);
    items.truncate(selected);
    HandoffCard {
        session_id: session_id.to_string(),
        variant: safe_variant,
        text,
        count: items.len(),
        truncated,
        items,
    }
}

/// 归一化变体名：单行化、去空、限制 40 字符；缺省回落 `会话交接`。
pub fn normalize_variant(raw: Option<&str>) -> String {
    let raw = raw.unwrap_or("").trim();
    if raw.is_empty() {
        return DEFAULT_VARIANT.to_string();
    }
    let collapsed = convert_one_line(raw);
    if collapsed.is_empty() {
        return DEFAULT_VARIANT.to_string();
    }
    let count = collapsed.chars().count();
    if count <= VARIANT_MAX_CHARS {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(VARIANT_MAX_CHARS - 1).collect();
    out.push('…');
    out
}

/// 空白归一：把任意连续空白压成单个空格并去首尾。
pub fn convert_one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 单行化并按字符上限截断（超长时保留 max-1 字符 + `…`）。
pub fn trim_one_line(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let one_line = convert_one_line(text);
    if one_line.chars().count() <= max_chars {
        return one_line;
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let mut out: String = one_line.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// 记忆类型 → 中文标签（与 Trae 钩子 `Get-LrcMemoryTypeLabel` 逐项一致）。
pub fn memory_type_label(memory_type: &MemoryType, tags: &[String]) -> &'static str {
    let has = |name: &str| tags.iter().any(|tag| tag == name);
    if has("constraint") {
        return "约束";
    }
    if has("conclusion") {
        return "结论";
    }
    if has("error") {
        return "报错";
    }
    match memory_type {
        MemoryType::Decision => "决策",
        MemoryType::Preference => "偏好",
        MemoryType::Fact => "事实",
        MemoryType::CodeContext => "代码",
        _ => "记录",
    }
}

/// 按字符预算挑选能容纳的最大前缀条目集合。
///
/// 规则与旧 PowerShell `New-LrcBudgetBlock` 一致：
/// - 头部 `{0}` 替换为**实际上榜条数**；
/// - 截断时仅在放得下时追加 `TruncatedNote`；
/// - 绝不突破 `max_chars`；首条都放不下时返回空文本（`truncated=true`）。
///
/// 返回 `(text, selected_count, truncated)`。
pub fn render_budget_block(
    header_template: &str,
    body_lines: &[String],
    max_chars: usize,
    footer: &str,
    truncated_note: &str,
) -> (String, usize, bool) {
    let lines: Vec<&str> = body_lines
        .iter()
        .map(String::as_str)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return (String::new(), 0, false);
    }

    let assemble = |selected: &[&str]| -> String {
        let truncated = selected.len() < lines.len();
        let mut parts: Vec<String> = Vec::with_capacity(selected.len() + 3);
        parts.push(header_template.replace("{0}", &selected.len().to_string()));
        parts.extend(selected.iter().map(|line| (*line).to_string()));
        if !footer.is_empty() {
            parts.push(footer.to_string());
        }
        if truncated && !truncated_note.is_empty() {
            parts.push(truncated_note.to_string());
        }
        parts.join("\n")
    };

    let mut selected: Vec<&str> = Vec::with_capacity(lines.len());
    for line in &lines {
        let mut trial = selected.clone();
        trial.push(*line);
        let candidate = assemble(&trial);
        if candidate.chars().count() <= max_chars {
            selected = trial;
        } else {
            break;
        }
    }
    if selected.is_empty() {
        return (String::new(), 0, true);
    }
    let truncated = selected.len() < lines.len();
    let text = assemble(&selected);
    (text, selected.len(), truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_types::Importance;

    fn memory(content: &str, memory_type: &str, tags: &[&str], event_id: Option<&str>) -> Memory {
        let mut memory = Memory::new(
            content.to_string(),
            MemoryType::try_parse(memory_type).unwrap_or(MemoryType::Fact),
            Some("demo".to_string()),
            tags.iter().map(|tag| (*tag).to_string()).collect(),
            Importance::new(4),
            None,
        );
        memory.event_id = event_id.map(str::to_string);
        memory
    }

    #[test]
    fn filters_by_event_id_and_model_declared_tag() {
        let memories = vec![
            memory(
                "采用 RwLock 读并发优先",
                "decision",
                &["model_declared", "decision"],
                Some("session:sess-1"),
            ),
            // 缺少 model_declared 标签：不得进入交接卡
            memory(
                "无标签的结论",
                "fact",
                &["distilled"],
                Some("session:sess-1"),
            ),
            // 跨会话：不得进入交接卡
            memory(
                "另一个会话的结论",
                "decision",
                &["model_declared"],
                Some("session:sess-2"),
            ),
            // 无 event_id：不得进入
            memory("匿名结论", "fact", &["model_declared"], None),
        ];
        let card = build_handoff_card(&memories, "sess-1", &HandoffConfig::default());
        assert_eq!(card.count, 1, "{card:?}");
        assert!(
            card.text.contains("[决策] 采用 RwLock 读并发优先"),
            "{}",
            card.text
        );
        assert!(!card.text.contains("无标签"), "{}", card.text);
        assert!(!card.text.contains("另一个会话"), "{}", card.text);
        assert!(!card.text.contains("匿名"), "{}", card.text);
    }

    #[test]
    fn labels_dedupe_and_truncate_item_content() {
        let long_content = format!("采用 {}", "很长的理由".repeat(60));
        let memories = vec![
            memory(
                "采用 RwLock 读并发优先",
                "decision",
                &["model_declared", "decision"],
                Some("session:s"),
            ),
            // 大小写不同的重复内容应被去重
            memory(
                "采用 rwlock 读并发优先",
                "decision",
                &["model_declared", "decision"],
                Some("session:s"),
            ),
            memory(
                "不要提交 secrets",
                "preference",
                &["model_declared", "constraint"],
                Some("session:s"),
            ),
            memory(
                "健康评分修复在 3ae886a",
                "fact",
                &["model_declared", "conclusion"],
                Some("session:s"),
            ),
            memory(
                "超长结论",
                "code_context",
                &["model_declared", "error"],
                Some("session:s"),
            ),
            memory(
                &long_content,
                "decision",
                &["model_declared", "decision"],
                Some("session:s"),
            ),
        ];
        let card = build_handoff_card(&memories, "s", &HandoffConfig::default());
        assert_eq!(card.count, 5, "{card:?}");
        assert!(
            card.text.contains("[决策] 采用 RwLock 读并发优先"),
            "{}",
            card.text
        );
        assert!(
            card.text.contains("[约束] 不要提交 secrets"),
            "{}",
            card.text
        );
        assert!(
            card.text.contains("[结论] 健康评分修复在 3ae886a"),
            "{}",
            card.text
        );
        assert!(card.text.contains("[报错] 超长结论"), "{}", card.text);
        let last = card.items.last().expect("最后一条应为超长结论");
        assert_eq!(last.content.chars().count(), ITEM_CONTENT_MAX_CHARS);
        assert!(last.content.ends_with('…'), "{}", last.content);
        let title = card.text.lines().next().unwrap_or_default();
        assert_eq!(title, "【LRC 交接卡 · 会话交接 · 本会话结论 5 条】");
    }

    #[test]
    fn respects_char_budget_and_marks_truncation() {
        let memories: Vec<Memory> = (0..8)
            .map(|index| {
                memory(
                    &format!("第{index}条结论：{}", "说明".repeat(30)),
                    "decision",
                    &["model_declared", "decision"],
                    Some("session:s"),
                )
            })
            .collect();
        let config = HandoffConfig {
            variant: "上下文压缩后恢复".to_string(),
            max_chars: MIN_MAX_CHARS,
            max_items: DEFAULT_MAX_ITEMS,
        };
        let card = build_handoff_card(&memories, "s", &config);
        assert!(card.truncated, "预算内放不下 8 条时必须标记截断：{card:?}");
        assert!(card.count >= 1 && card.count < 8, "应部分上榜：{card:?}");
        assert!(
            card.text.chars().count() <= MIN_MAX_CHARS,
            "{:?}",
            card.text
        );
        assert!(
            card.text
                .contains("（已按注入预算截断，完整内容用 recall 取回）"),
            "{}",
            card.text
        );
        assert!(
            card.text.contains("以上为本会话已沉淀结论"),
            "{}",
            card.text
        );
        // 头部条数必须等于实际上榜条数
        assert!(
            card.text
                .contains(&format!("本会话结论 {} 条】", card.count)),
            "{}",
            card.text
        );
    }

    #[test]
    fn auto_variant_uses_neutral_footer() {
        let memories = vec![memory(
            "采用 RwLock",
            "decision",
            &["model_declared", "decision"],
            Some("session:s"),
        )];
        let config = HandoffConfig {
            variant: "自动压缩兜底".to_string(),
            ..Default::default()
        };
        let card = build_handoff_card(&memories, "s", &config);
        assert!(
            card.text.contains("若本轮对话已被自动压缩"),
            "{}",
            card.text
        );
        assert!(
            !card.text.contains("Trae"),
            "自动压缩脚注应宿主无关：{}",
            card.text
        );
    }

    #[test]
    fn empty_result_and_budget_too_small() {
        let empty = build_handoff_card(&[], "s", &HandoffConfig::default());
        assert_eq!(empty.count, 0);
        assert!(empty.text.is_empty());
        assert!(!empty.truncated);

        // 预算小到首条都放不下：返回空文本但标记截断
        let memories = vec![memory(
            "这是一条很长的结论内容",
            "decision",
            &["model_declared"],
            Some("session:s"),
        )];
        let config = HandoffConfig {
            variant: "会话交接".to_string(),
            max_chars: 10,
            max_items: 12,
        };
        let card = build_handoff_card(&memories, "s", &config);
        assert_eq!(card.count, 0, "{card:?}");
        assert!(card.text.is_empty(), "{card:?}");
        assert!(card.truncated, "{card:?}");
    }

    #[test]
    fn config_normalization() {
        let config = HandoffRequest {
            session_id: Some(" s ".into()),
            user_id: None,
            variant: Some("  自动压缩\n兜底  ".into()),
            max_chars: Some(100),
            max_items: Some(999),
        }
        .config();
        // 过小预算回落默认 800；条数上限 50；变体单行化
        assert_eq!(config.max_chars, DEFAULT_MAX_CHARS);
        assert_eq!(config.max_items, MAX_MAX_ITEMS);
        assert_eq!(config.variant, "自动压缩 兜底");

        let defaults = HandoffRequest::default().config();
        assert_eq!(defaults.variant, DEFAULT_VARIANT);
        assert_eq!(defaults.max_chars, DEFAULT_MAX_CHARS);
        assert_eq!(defaults.max_items, DEFAULT_MAX_ITEMS);
    }

    #[test]
    fn budget_preserves_header_count_and_never_exceeds_limit() {
        let lines = vec!["- [决策] 第一条".to_string(), "- [约束] 第二条".to_string()];
        let header = "【LRC 交接卡 · demo · 本会话结论 {0} 条】";
        let (text, count, truncated) =
            render_budget_block(header, &lines, 1000, "—— 脚注", "（截断）");
        assert_eq!(count, 2);
        assert!(!truncated);
        assert!(text.starts_with("【LRC 交接卡 · demo · 本会话结论 2 条】"));
        assert!(text.contains("—— 脚注"));
        assert!(!text.contains("（截断）"));
        assert!(text.chars().count() <= 1000);

        // 预算只够第一条：截断标识必须出现且不超预算
        // 需容纳：头部(1条) + 第一条 + 脚注 + 截断说明 + 3 个换行分隔符
        let header_one = header.replace("{0}", "1");
        let small_max = header_one.chars().count()
            + lines[0].chars().count()
            + "—— 脚注".chars().count()
            + "（截断）".chars().count()
            + 3;
        let (text2, count2, truncated2) =
            render_budget_block(header, &lines, small_max, "—— 脚注", "（截断）");
        assert_eq!(count2, 1, "{text2:?}");
        assert!(truncated2, "{text2:?}");
        assert!(text2.contains("本会话结论 1 条】"), "{text2:?}");
        assert!(text2.chars().count() <= small_max, "{text2:?}");
    }

    #[test]
    fn variant_placeholder_raw_dedupe_and_zero_trim() {
        assert_eq!(trim_one_line("abc", 0), "");
        let memories = vec![
            memory(
                &format!("{}甲", "长".repeat(170)),
                "fact",
                &["model_declared"],
                Some("session:s"),
            ),
            memory(
                &format!("{}乙", "长".repeat(170)),
                "fact",
                &["model_declared"],
                Some("session:s"),
            ),
        ];
        let config = HandoffConfig {
            variant: "变体{0}".to_string(),
            max_chars: 1000,
            max_items: 12,
        };
        let card = build_handoff_card(&memories, "s", &config);
        assert_eq!(card.count, 1, "截断后展示相同的长结论只保留一条：{card:?}");
        assert!(card.text.contains("变体{ 0 }"), "{}", card.text);
        assert!(card.text.contains("本会话结论 1 条】"), "{}", card.text);
        assert_eq!(card.variant, "变体{ 0 }", "返回的 variant 应与标题一致");
    }
}
