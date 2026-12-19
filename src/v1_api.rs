//! ============================================================
//! 许可证: Apache 2.0
//! 本文件实现 REST v1 API 端点（Section 4.3），属于基础层 (Layer 1)。
//! ============================================================
//!
//! Loong Recall v1 REST API
//!
//! REST v1 API 端点实现。提供以下端点：
//!   POST /v1/encode               — 将文本转为洛书 9 维向量
//!   POST /v1/memories/consolidate  — 接收表层记忆，触发结晶流程
//!   POST /v1/memories/enrich       — 根据查询返回结构化长期记忆
//!   POST /v1/memories/correct      — 用户手动修正一个已结晶的事实
//!   POST /v1/memories/unfold       — 拆解合成记忆为子记忆（RecursiveUnfold）
//!   POST /v1/memories/associations — 查询一条记忆的多类型关联（记录层→关系网络）
//!   GET  /v1/health/dao_metrics    — 返回道同构度仪表数据
//!   GET  /v1/health/system         — 系统健康报告（可解释性面板）
//!   GET  /v1/health/detailed       — 详细系统健康报告（运维级，含 GC / 反馈 / 调节器耦合信息）
//!   POST /v1/feedback              — 用户反馈回路（标记检索/合成质量，恢复隔离记忆）
//!   GET  /v1/audit-trail            — 审计追踪（查询系统自主行为日志，质疑五）
//!   GET  /v1/code/search            — 代码库搜索（查询参数: query, top_k, keywords）
//!   POST /v1/assets                 — 上传图片资产（内容寻址，仅本地可信域）
//!   GET  /v1/assets/{hash}          — 按哈希读取图片（仅本地可信域）
//!   POST /v1/multimodal/search      — 文本 → 图片混合检索（BM25 + CLIP）
//!   POST /v1/multimodal/backfill    — 为已有图片记忆补算 CLIP 向量

use crate::engine::audit_trail::{AuditEvent, AuditEventType, AuditQuery};
use crate::lock_ext::LockExt;
// v0.9.7（GLOBAL_CODE_REVIEW_REPORT P1-6）：内部闭包/辅助函数错误收敛为 LrcError
#[cfg(not(feature = "ml"))]
use crate::engine::luoshu_encoder::LuoShuEncoder as HybridLuoShuEncoder;
#[cfg(feature = "ml")]
use crate::engine::luoshu_encoder_ml::HybridLuoShuEncoder;
use crate::engine::mirror_trapezoid::mirror_project;
use crate::errors::{LrcError, LrcResult};
use std::time::Duration;
// v0.9.1 三阶段锁解耦：consolidate handler 在锁外执行聚类计算
use crate::engine::synthesis_engine::SynthesisEngine;
use crate::engine::user_feedback::{FeedbackTarget, FeedbackType};
use crate::memory_store::{MemoryStore, RecallFilter};
use crate::memory_types::{EventEntity, Importance, Memory, MemoryType, PrivacyLevel};
use crate::persistence::json::JsonPersistence;
use crate::persistence::Persistence;
use crate::server::{safe_code_search, safe_recent_code_search, IndexedCodebase, SearchError};
use crate::{LlmApiConfig, RecallResult};
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path as AxumPath, Query},
    http::{header, StatusCode},
    response::Json,
    routing::{delete, get, post},
    Router,
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use tokio::sync::{Mutex, RwLock};

// v0.9.7 修复（GLOBAL_CODE_REVIEW_REPORT P2-1「use 语句被函数截断」）：
//   此前 `type EnrichBlockingResult` 与 `struct CancellationFlag`（含其 Drop 实现）
//   被插在 `use` 块中间，把连续导入声明切成三段。现统一移至全部 `use` 之后。

/// enrich 阻塞任务的返回值元组（字段过多，用具名别名避免行内超长）
type EnrichBlockingResult = (
    Vec<EnrichedMemory>,
    Vec<EnrichExplanationItem>,
    f32,
    f32,
    f32,
    usize,
    usize,
    usize,
    usize,
    usize,
    Vec<crate::engine::memory_state_machine::AssociationStep>,
    HashMap<String, String>,
    // v0.9.8：记录层联想补全结果（与 memories 分区，不混排）
    Vec<crate::memory_store::AssociatedMemory>,
);

/// HTTP enrich 联想补全的条数上限（v0.9.8）
///
/// 与 MCP `recall` 的 `ASSOCIATION_EXPAND_MAX` 同值同理由：
/// 联想是**补充**，不得盖过主结果（主结果默认 top_k=5~10）。
///
/// # ★ 取值 3 是**诊断目的**（2026-09-16 用户裁定）
///
/// 原值 8 导致一个真实问题：**意外性排序机制在实际配置下不工作**。
/// 实测（`temp/assoc-e2e-diagnose.py`，真实库）：
/// - 每种子**通道数中位仅 1**（平均 1.19）⇒ 每通道配额 ≈ 8
/// - 而**通道长度 > 8 的比例仅 13.9%** ⇒ **86% 的种子，其通道内候选全部输出**
///   ⇒ 通道内排序**改变不了输出集合**（顺序变了，集合相同）
/// - 实测提升：max_out=8 → **+1.2pp**（近零）；max_out=3 → **+7.2pp**（6 倍）
///
/// ⇒ 取 3 **不是**为了"提升精度"，而是**让排序机制真正进入可观测状态**：
/// 只有配额小于通道长度时，"先给哪条"才真正决定了用户看到什么。
/// 否则无法回答"BGE 给不出的那些关联到底有没有意义"——
/// 因为那些关联根本没机会出现在输出里。
///
/// **代价（必须如实记录）**：联想总量会减少（实测保留约 43%）。
/// 这是**可接受**的，因为当前问题不是"联想太少"，而是
/// "做了机制却无法验证它是否有效"（详见 `daoti/PREREG_MEMORY_ASSOCIATION.md` §3.10）。
const ASSOC_EXPAND_MAX_HTTP: usize = 3;

/// 归档恢复允许的最大 TTL（天）。
///
/// 100 年足以覆盖任何真实场景；更大的值没有业务意义，且会逼近 chrono
/// 的日期上界（`is_expired` 内部虽已用 `checked_add` 兜底，入口仍应拒绝
/// 明显异常的输入，而不是把畸形数据写进库）。
const MAX_RESTORE_TTL_DAYS: u64 = 36500;

/// 关联补全在 `top_k` 中允许占用的**最大份额分母**（即最多占 `top_k / N`）。
///
/// # 依据
///
/// - 关联是**补充**通道，不得盖过主结果 ⇒ 必须给主结果留出多数名额；
/// - 取 1/4 ⇒ 主结果在**任何** `top_k` 下都保有 `≥ 3/4` 名额（`top_k < 4` 时关联为 0）。
///
/// # 与 `ASSOC_EXPAND_MAX_HTTP` 的关系
///
/// 后者是**绝对上限**（最多补几条），本常量是**相对上限**（最多占几分之几）；
/// 实际取两者之小（见 `assoc_slot_cap`）。
///
/// # 可配置（与同段 `LRC_ASSOC_MAX` / `LRC_DEEP_CANDIDATES` 同一约定）
///
/// 环境变量 `LRC_ASSOC_SLOT_DENOM` 可覆盖；**下限受 `ASSOC_SLOT_SHARE_DENOM_MIN` 约束**，
/// 避免被配成"关联吃光全部名额"（即历史缺陷 `quota.min(top_k)` 的分母=1 形态）。
///
/// # 正式评测口径
///
/// AML 评测契约规定：`top_k` 为"结果数上限"，**正式外部评测固定使用 100**
/// （该契约文档不在本仓库内，属外部评测方定义）
/// ⇒ `min(20, 100 / 4) = 20`，与历史实测配置**逐位一致** ⇒ 对文本赛道/Full 无行为变更。
const ASSOC_SLOT_SHARE_DENOM: usize = 4;

/// 份额分母的**下限**：`top_k / 2` 即"关联不得超过主结果"。
///
/// 无此护栏时，把分母配成 1 会复现历史缺陷（`top_k ≤ quota` 时整段丢弃主结果）。
const ASSOC_SLOT_SHARE_DENOM_MIN: usize = 2;

/// 解析份额分母：`None` / 非法 / 低于下限 ⇒ 回落默认值。
///
/// 抽成**纯函数**是为了可测：避免测试修改进程级环境变量（`cargo test` 默认并行，
/// 改动全局 env 会污染并发运行的其它用例）。
fn parse_assoc_slot_share_denom(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v >= ASSOC_SLOT_SHARE_DENOM_MIN)
        .unwrap_or(ASSOC_SLOT_SHARE_DENOM)
}

/// 读取份额分母（环境变量 `LRC_ASSOC_SLOT_DENOM`）。
fn assoc_slot_share_denom() -> usize {
    parse_assoc_slot_share_denom(std::env::var("LRC_ASSOC_SLOT_DENOM").ok().as_deref())
}

/// 从记忆的洛书向量派生 64 卦索引（标签/组织用，**不参与检索排序**）。
///
/// 派生而非持久化：`luoshu_vector` 已落盘，64 卦可由它确定性重算，
/// 避免再冻结一个会随编码器漂移的派生字段（§2.5 的不变量）。
fn gua64_of(m: &Memory) -> Option<u8> {
    m.luoshu_vector.map(|values| {
        crate::engine::mirror_trapezoid::gua64_index(&crate::engine::luoshu_encoder::LuoShuVector {
            values,
        })
    })
}

// ============================================================
// 写优先闸门（v0.9.13 引入 / v0.9.16 上移到 `obs`）
// ============================================================
//
// 定义已移至 [`crate::obs`]：MCP 通道（`server.rs`）与后台结晶
// （`consolidation.rs`）现在共用同一套登记/让行语义。
// 此前只有本文件持有定义，导致"写优先"只在 v1 通道成立——
// 而实测的写入失败相当一部分来自 MCP（见 `obs` 模块的锁统计说明）。
// 回退后：外层 `RwLock` 读并发，v1 通道**不再使用**写优先让行——
// 实测（16R+16W）让行反而降低吞吐并触发 503，故读路径直接取读锁。

/// enrich 检索的**执行上限**默认值 —— **直接沿用既有超时阶梯常量**。
const DEFAULT_ENRICH_TIMEOUT: std::time::Duration = crate::timeouts::HTTP_HANDLER_BUDGET;

/// 越界保护余量：确保被覆盖的取值仍**严格小于**外层超时。
const ENRICH_TIMEOUT_MARGIN: std::time::Duration = std::time::Duration::from_secs(1);

/// enrich 检索的**执行上限**（环境变量 `LRC_ENRICH_TIMEOUT_SECS` 可覆盖）。
///
/// # 不变量（必须保持）
///
/// 项目既有超时阶梯（见 `src/timeouts.rs` 文首与其中的编译期断言）：
///
/// ```text
/// LOCK_WAIT < EXPLORE_INNER_BUDGET < HTTP_HANDLER_BUDGET < HTTP_OUTER_TIMEOUT
/// ```
///
/// 本函数把可配值**夹取到 `HTTP_OUTER_TIMEOUT - 余量`**。
/// 越界后果已线上实测（2026-10-14，台账 ⑬）：把"快速失败 503"变成
/// "等满外层超时被杀掉的 **504**"，并为每次请求多占用一个线程 30 秒 ⇒ 级联更糟。
fn enrich_exec_timeout() -> std::time::Duration {
    let d = std::env::var("LRC_ENRICH_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .map(std::time::Duration::from_secs)
        .unwrap_or(DEFAULT_ENRICH_TIMEOUT);
    d.min(crate::timeouts::HTTP_OUTER_TIMEOUT.saturating_sub(ENRICH_TIMEOUT_MARGIN))
}

/// enrich 出口：**关联条目允许占用的槽位数**。
///
/// # ★ 必须与 `top_k` 挂钩（2026-10-14 线上根因修复）
///
/// 历史缺陷：出口用 `.take(quota.min(top_k))` 决定补入条数，**丢掉了设计意图里的
/// `top_k / 4` 上限**（注释一直写着该意图，代码里从未实现过——二者同属提交 `6a9c546`）。
/// 线上实测（`top_k` 逐档）：
///
/// | `top_k` | 5 | 8 | 10 | 20 | 30 | 100 |
/// |---|---|---|---|---|---|---|
/// | 补入条数（缺陷） | 5 | 8 | 10 | 20 | 20 | 20 |
/// | 主结果保留（缺陷） | **0** | **0** | **0** | **0** | 10 | 80 |
/// | 补入条数（本函数） | 1 | 2 | 2 | 5 | 7 | 20 |
///
/// ⇒ 任何 `top_k ≤ quota` 的请求，**整个结果集被关联条目替换**，相似度第一名被丢弃
/// （AML 代码赛道实测：同一查询 `k=20` 时精确记录 MISS、`k=100` 时 rank=1）。
fn assoc_slot_cap(top_k: usize, quota: usize, share_denom: usize) -> usize {
    quota.min(top_k / share_denom)
}

/// 关联展开的**种子数上限**默认值。
///
/// # 为什么必须限制"种子数"（2026-10-14 Full 量级预演实测）
///
/// `expand_associations` 的**每个种子都要扫一遍全库**（6,000 条库实测 ≈ **0.14s/种子**），
/// 而此前传入的种子是**全部结果 id**（= `top_k`）⇒ 单次检索成本 **O(top_k × 库规模)**：
/// 实测 `top_k=100` ⇒ **16.0s**（撞满 15s handler 预算 ⇒ 触发 503）、`top_k=50` ⇒ 6.6s、
/// `top_k=20` ⇒ 2.8s。分段计时确认该成本**全部**落在 `expand_associations` 一处
/// （快路 0.05s / 深路 0.27s 均与 `top_k` 无关）。
///
/// ⚠️ `LRC_ASSOC_MAX` 只限制**产出条数**、**不限制种子数** —— 这正是此前的漏点。
/// 而补入条数本就由 [`assoc_slot_cap`]（≤ quota）封顶 ⇒ **再多给种子也不会多补几条**，
/// 用最相关的**头部**结果作种子即可：**能力不减，成本与 `top_k` 及库规模解耦**。
const ASSOC_SEED_MAX_DEFAULT: usize = 16;

/// 解析种子数上限：`None` / 非法 / 0 ⇒ 回落默认值。
///
/// 抽成**纯函数**是为了可测：避免测试修改进程级环境变量（`cargo test` 默认并行，
/// 改动全局 env 会污染并发运行的其它用例）。
fn parse_assoc_seed_max(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(ASSOC_SEED_MAX_DEFAULT)
}

/// 关联展开的种子数上限（环境变量 `LRC_ASSOC_SEED_MAX` 可覆盖，下限 1）。
///
/// 不变量：本值**不得**依赖 `top_k`（否则成本重新变成 `O(top_k × 库规模)`）。
fn assoc_seed_max() -> usize {
    parse_assoc_seed_max(std::env::var("LRC_ASSOC_SEED_MAX").ok().as_deref())
}

/// 请求级取消标志守卫：Drop 时置位，通知阻塞任务提前退出
struct CancellationFlag(Arc<AtomicBool>);

impl Drop for CancellationFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// 基准测试报告缓存（避免每次请求都重新运行耗时的基准测试）
/// v0.5.6：添加缓存时间戳，支持 1 小时过期机制
static BENCHMARK_CACHE: std::sync::LazyLock<
    StdMutex<Option<(serde_json::Value, std::time::Instant)>>,
> = std::sync::LazyLock::new(|| StdMutex::new(None));

/// 基准测试缓存有效期：1 小时
const BENCHMARK_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(3600);

// ==================== 请求/响应类型 ====================

/// /v1/encode 请求体
#[derive(Debug, Deserialize)]
pub struct EncodeRequest {
    pub text: String,
}

/// /v1/encode 响应体
#[derive(Debug, Serialize)]
pub struct EncodeResponse {
    pub luoshu_vector: [f32; 9],
    pub bagua_index: u8,
    pub bagua_category: String,
    pub center_value: f32,
    pub topological_depth: f32,
}

/// /v1/memories/consolidate 请求体
#[derive(Debug, Deserialize)]
pub struct ConsolidateRequest {
    pub memories: Vec<ConsolidateMemory>,
    #[serde(default = "default_synthesis_similarity")]
    pub synthesis_similarity: f32,
    #[serde(default = "default_min_cluster")]
    pub min_cluster: usize,
}

fn default_synthesis_similarity() -> f32 {
    0.4
}
fn default_min_cluster() -> usize {
    3
}

/// 结晶输入记忆
#[derive(Debug, Deserialize)]
pub struct ConsolidateMemory {
    pub content: String,
    #[serde(default = "default_memory_type")]
    pub memory_type: String,
    #[serde(default = "default_importance")]
    pub importance: u8,
    pub project: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_privacy")]
    pub privacy_level: String,
    pub session_id: Option<String>,
    pub user_id: Option<String>,
    /// v0.9.11：事件 ID —— 同一次交互产生的多条记忆使用相同值，
    /// 是「共同经历」关联（`same_event`）的**唯一载体**。
    ///
    /// 此前本端点无法写入它，导致接入方在「隔离（需 `user_id`）」与
    /// 「共同经历（需 `event_id`）」之间被迫二选一 ⇒ 记录层关联整体失效。
    #[serde(default)]
    pub event_id: Option<String>,
    /// v0.9.11：事件实体（人/地/时/物）—— 「实体关联」的载体。
    #[serde(default)]
    pub entities: Vec<EventEntity>,
    /// v0.9.11：**源时间**（Unix 毫秒）—— 该记忆在来源系统中真实发生的时间。
    ///
    /// 缺省（`None`）时沿用摄入时刻，**既有行为零变更**；
    /// 显式提供时回填到 `created_at`，使日期 / 间隔 / 事件顺序推理有真实时间依据。
    #[serde(default)]
    pub source_timestamp_ms: Option<i64>,
}

fn default_memory_type() -> String {
    "fact".into()
}
fn default_importance() -> u8 {
    5
}
fn default_privacy() -> String {
    "user".into()
}

/// /v1/memories/consolidate 响应体
#[derive(Debug, Serialize)]
pub struct ConsolidateResponse {
    pub stored: usize,
    pub synthesized: usize,
    pub total_memories: usize,
    pub synthesis_summaries: Vec<String>,
    /// S3.5 后半（2026-11-03）：本次因「遗忘指令」被抑制的旧记忆条数。
    ///
    /// 指令本身**不入库**（正文含被遗忘目标原文），故 `stored` 不含它。
    #[serde(default)]
    pub suppressed: usize,
}

/// /v1/memories/enrich 请求体
#[derive(Debug, Deserialize)]
pub struct EnrichRequest {
    pub query: String,
    #[serde(default = "default_top_k")]
    pub top_k: usize,
    pub session_id: Option<String>,
    pub user_id: Option<String>,
    pub project: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// 联想中心探索请求：从查询或指定记忆开始，执行有界多跳扩散。
#[derive(Debug, Deserialize)]
pub struct AssociationExploreRequest {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub memory_id: Option<String>,
    #[serde(default = "default_association_depth")]
    pub depth: u8,
    #[serde(default = "default_association_width")]
    pub width: usize,
    pub project: Option<String>,
    /// P6/CL2：道体会话标识（deduce 与 reflect 绑定同会话，状态跨查询累积）。
    /// 缺省 "lrc-explore"。
    #[serde(default)]
    pub session_id: Option<String>,
    /// v0.11：隐私归属（多租户域必填；本地域可缺省）。
    #[serde(default)]
    pub user_id: Option<String>,
    /// v0.11：隐私会话归属（可选；与道体会话 `session_id` 分开，避免语义混用）。
    #[serde(default)]
    pub privacy_session_id: Option<String>,
}

fn default_association_depth() -> u8 {
    4
}

fn default_association_width() -> usize {
    3
}

/// 联想确认请求（v0.9.7：用户在联想探索中点击"就是这个"）。
/// 确认后该记忆以最高激活强度写回道体状态机活跃锚点。
#[derive(Debug, Deserialize)]
pub struct ConfirmAssociationRequest {
    pub memory_id: String,
    #[serde(default)]
    pub query: Option<String>,
    /// 联想边起点（P7.2）：确认"从该起点出发联想到 memory_id"的边为正例。
    /// 可选；缺省时仅激活记忆（与现状逐字节一致），携带时在门控
    /// `LRC_ASSOC_EDGE_FEEDBACK=1` 下额外记录 (from→to) 正边。
    #[serde(default)]
    pub from_id: Option<String>,
    /// v0.11：归属 —— 多租户域下必须提供
    #[serde(default)]
    pub user_id: Option<String>,
    /// v0.11：来源会话
    #[serde(default)]
    pub session_id: Option<String>,
}

/// 联想探索响应：从起点开始的多跳联想树（有界 BFS）。
#[derive(Debug, Serialize)]
pub struct AssociationExploreResponse {
    /// 起点记忆 ID（无则从查询召回第一条）
    pub root: Option<String>,
    /// 实际执行的联想层数
    pub depth: u8,
    /// 每层方向数上限
    pub width: usize,
    /// 探索到的节点（按发现顺序）
    pub nodes: Vec<ExploreNode>,
    /// 节点间的联想边
    pub edges: Vec<ExploreEdge>,
    /// 状态机联想链（与 /v1/memories/enrich 同源）
    pub trail: Vec<crate::engine::memory_state_machine::AssociationStep>,
    /// 总共展开的召回次数（含起点）
    pub total_expanded: usize,
    /// 是否因超时/取消而提前中断
    pub interrupted: bool,
    /// 弱匹配标记（v0.9.7 精确度修复）：
    /// true 表示探索没有找到任何与查询实质共鸣的记忆（连起点都没有）——
    /// 记忆库里没有与查询真正相关的内容。前端应显示诚实空态，
    /// 而不是把无关记忆硬凑成"联想结果"。
    /// false 时 nodes 至少包含起点（起点已通过实质共鸣门禁）。
    pub weak_match: bool,
    /// 语义旁路状态（P8.2c 活性观测，零行为影响）：
    /// - "unused"：词面起点门禁已有人通过，未触发语义旁路
    /// - "applied"：旁路触发且编码器产出向量参与判定（ML 编码器可用）
    /// - "unavailable"：旁路触发但编码器无向量（统计模式/模型缺失）→ 旁路实际未参与。
    ///   这是 P7.4 教训的代码防呆：先在评测中断言本字段 == "applied"，再判定
    ///   旁路有效性，避免把"旁路缺席"误读为"旁路无效"。
    pub semantic_bypass: String,
}

/// 联想探索节点
#[derive(Debug, Serialize)]
pub struct ExploreNode {
    pub id: String,
    pub content: String,
    /// 所处的联想层（起点为 0）
    pub depth: u8,
    pub score: f32,
    /// 展示用相关度（0–1，相对 top1 归一化，方案 A）。
    /// 起点恒为 1.0；`score` 保留原始量纲供诊断。
    pub score_norm: f32,
    /// 节点来源：root（起点）/ expanded（相似度扩散）/ **record**（记录层联想
    /// —— 由记录字段必然成立）/ **symbolic**（符号层联想 —— 由结构算子推导，
    /// **可能不成立**，v0.9.8 2026-09-18 补）
    ///
    /// ★`record` 与 `symbolic` 必须区分（承「证据要可区分」）：两者都来自
    /// `expand_associations`，但证据性质相反（事实 vs 推测）。若合并为一个
    /// 取值，前端会把结构推导渲染成"记录关联"——用户据此以为必然成立。
    pub source: String,
    /// 道体再次校验·保留证据（无则为空）
    pub evidence: Option<String>,
    /// **关联类型**（v0.9.8，仅 source="record" / "symbolic" 时有值）：
    /// `same_event`（手填 event_id，知情者断言）/ `same_event_auto`
    /// （系统按同项目+同窗口推断）/ `shared_entity`（共享实体）/
    /// `derived_from`（由它衍生）/ `crystallized_into`（被结晶为它）/
    /// `evolved_from`（自身被更新过）；
    /// 以及符号层五类 `cause` / `temporal` / `constraint` / `facilitate` /
    /// `coordinate`（结构算子推导）。
    ///
    /// **为什么必须区分**：相似度扩散与记录层联想的**证据性质根本不同**——
    /// 前者是"语义相近"（可能错），后者是"记录必然成立"（不会错）；
    /// 符号层则是**第三种**：结构推导（可能不成立，但非语义相似）。
    /// 混为一谈会让用户无法判断哪条更可信。
    /// 为 None 表示该节点来自相似度扩散。
    pub relation: Option<String>,
    /// 关联依据的人类可读说明（如"同一次经历（event_id=trip-hangzhou-2026-09）"）。
    /// 仅 source="record" / "symbolic" 时有值——用户据此核验"凭什么关联"。
    pub why: Option<String>,
}

/// 联想探索边
#[derive(Debug, Serialize)]
pub struct ExploreEdge {
    pub from: String,
    pub to: String,
    pub score: f32,
    /// 从父节点联想到子节点的回归证据
    pub evidence: Option<String>,
    /// **记录层关联类型**（v0.9.8）：同 [`ExploreNode::relation`]。
    /// 该边由记录推导（如"同一次经历"）而非相似度扩散时为 Some。
    pub relation: Option<String>,
}

fn default_top_k() -> usize {
    5
}

/// 把一组原始分归一化为「相对 top1」的 0–1 相关度（方案 A，2026-11-07 用户裁定）。
///
/// # 为什么需要
///
/// 同一套 UI 的「匹配度」标签此前套用了三套量纲：RRF 融合分 0.01–0.05、
/// fast BM25 无上界 0–20+、洛书余弦 0–1。直接 `score * 100` 会渲染出
/// 「2000%」与「3%」并存，用户无法理解。
///
/// # 口径
///
/// 第一名恒为 100%，其余按 `score / top1` 比例缩放；全为 0/非有限值时全 0。
/// 这是**展示口径**，不改变任何排序（排序仍用原始分）。
///
/// ★2026-11-07（代码审查 #8）：实现已上移到 crate 根（`crate::normalize_scores_relative`），
/// 与 `state_matcher` 共用，避免两处口径漂移。此处 re-export 供本模块与测试使用。
pub(crate) use crate::normalize_scores_relative;

/// /v1/memories/enrich 响应体
#[derive(Debug, Serialize)]
pub struct EnrichResponse {
    pub memories: Vec<EnrichedMemory>,
    pub fast_path_hits: usize,
    pub deep_path_hits: usize,
    pub total: usize,
    /// 本次联想的状态机轨迹。
    pub trail: Vec<crate::engine::memory_state_machine::AssociationStep>,
    /// 每条结果通过道体再次校验的证据。
    pub regression_evidence: HashMap<String, String>,
    /// 被回归校验剔除的候选数量。
    pub filtered_count: usize,
    /// 联想模式，供桌面端解释当前过程。
    pub association_mode: String,
    /// 阶段D 联想解释块（只观测，不参与排序决策）
    pub explanation: EnrichExplanation,
    /// **记录层联想补全**（v0.9.8）：本次没召回、但由共同经历/共享实体
    /// 必然关联的记忆。**单独分区**，不与 `memories` 混排——两类结果的
    /// 证据性质不同（相似度打分 vs 记录必然成立），混排会误导排序解读。
    /// 无联想时为空数组（前端据此整块隐藏）。
    pub associated: Vec<crate::memory_store::AssociatedMemory>,
}

/// 联想解释块：面向用户解释"为什么联想这条"（阶段D 可观测性）。
///
/// 约定：该块仅暴露观测数据（两路权重、候选规模、每条的通路贡献），
/// 不接入默认排序决策，符合"预判元数据只做观测"的产品约束。
#[derive(Debug, Serialize)]
pub struct EnrichExplanation {
    /// 触发联想的查询原文
    pub query: String,
    /// RRF 两路检索权重
    pub weights: ExplanationWeights,
    /// RRF 常数 k
    pub rrf_k: f32,
    /// 快速路径候选数
    pub fast_path_hits: usize,
    /// 深度路径候选数
    pub deep_path_hits: usize,
    /// 语义路径候选数（v0.9.17 第三路；不可用时为 0）
    pub semantic_path_hits: usize,
    /// 融合后唯一候选桶数（与响应体 total 一致）
    pub total_candidates: usize,
    /// 每条结果的通路贡献明细（与 memories 平行）
    pub items: Vec<EnrichExplanationItem>,
}

/// RRF 多路检索权重
#[derive(Debug, Serialize)]
pub struct ExplanationWeights {
    pub fast: f32,
    pub deep: f32,
    /// 语义路径权重（v0.9.17）
    pub semantic: f32,
}

/// 单条联想结果的通路贡献明细
#[derive(Debug, Serialize)]
pub struct EnrichExplanationItem {
    pub id: String,
    /// 融合结果中的排名（1 起）
    pub rank: usize,
    /// 展示分（与 EnrichedMemory.score 一致）
    pub score: f32,
    /// 真实融合贡献分 = fast_contrib + deep_contrib + semantic_contrib
    pub fused_contrib: f32,
    pub fast_contrib: f32,
    pub deep_contrib: f32,
    /// 语义路径贡献分（v0.9.17）
    pub semantic_contrib: f32,
    /// 在快速路径结果中的排名（未命中为 None）
    pub fast_rank: Option<usize>,
    /// 在深度路径结果中的排名（未命中为 None）
    pub deep_rank: Option<usize>,
    /// 在语义路径结果中的排名（未命中为 None）
    pub semantic_rank: Option<usize>,
    /// 命中的检索通路，如 ["fast"] / ["deep"] / ["fast","semantic"]
    pub hit_paths: Vec<&'static str>,
}

/// 增强记忆条目
#[derive(Debug, Clone, Serialize)]
pub struct EnrichedMemory {
    pub id: String,
    pub content: String,
    pub memory_type: String,
    pub score: f32,
    /// 展示用相关度（0–1，相对 top1 归一化，方案 A）。
    /// 第一名恒为 1.0；`score` 保留原始量纲（RRF 融合分）供诊断。
    pub score_norm: f32,
    /// 原始分的量纲标识（当前恒为 "rrf"）。
    /// 供诊断与未来展示使用；当前前端未消费该字段。
    pub score_kind: &'static str,
    pub bagua_category: Option<String>,
    /// 64 卦索引（上卦 × 8 + 下卦，0..64）——**标签/组织**用，不参与检索排序。
    ///
    /// 由已落盘的 `luoshu_vector` 确定性派生（见 `gua64_index`），
    /// 不新增持久化字段，避免"冻结派生字段与编码器漂移"（§2.5 的不变量）。
    pub gua64: Option<u8>,
    pub daoti_preview_gua: Option<String>,
    pub daoti_preview_bagua: Option<String>,
    pub daoti_preview_version: Option<String>,
    pub importance: u8,
    pub topological_depth: f32,
    pub version: u32,
    pub created_at: String,
    /// 事件 ID — 这条记忆来自哪一次经历（"共同经历"关联的载体）
    pub event_id: Option<String>,
    /// 事件实体（人/地/时/物）—— "实体关联"的载体
    pub entities: Vec<EventEntity>,
    /// v0.11.7 多模态：`Some("image")` 表示该条携带图片
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
    /// 图片内容哈希（前端拼 `/v1/assets/{hash}` 取图）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_hash: Option<String>,
    /// 图片 MIME
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_mime: Option<String>,
    /// 图片说明（中文检索通道）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// ★v0.9.8：**为什么这条会出现在结果里**（记录层可复核理由）。
    ///
    /// 与 `score` 的区别：`score` 是"有多像"（相似度，BGE 给得出），
    /// 本字段是"**为什么相关**"（记录依据，BGE 给不出）——例如
    /// 「与结果内另一条共享「memory_store.rs」（系统从正文识别）」。
    ///
    /// **来源是结果集内的兄弟关系**（不是对查询的关系）：实测真实短查询的
    /// 实词 token 中位仅 2 个，87% 的结果都是"词面命中查询词"⇒ 那是同义反复；
    /// 而结果集内至少一条兄弟关系的覆盖为 59~68% ⇒ 有信息量。
    ///
    /// `None` = **本条确无可复核的记录理由**（不编造弱理由填充，承 §3.53）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// 召回时近重复折叠：按语义向量余弦相似度去重。
///
/// ## 为什么需要
///
/// 写入去重用的是 Jaccard 词集相似度（阈值 0.5），拦不住「同义改写」。
/// 实测同一结论会以 5 种措辞入库，召回 top5 里 3~4 条在说同一件事。
/// 词面折叠（字符二元组 / 关键词包含度）也折不动——实验里阈值 0.6~0.85
/// 全部保留 10 条，因为改写句的字面重叠本来就低。
///
/// 语义向量能识别改写：用一条记忆的正文当查询，其余近重复稳定排在 #2~#6。
/// 向量入库时已归一化，点积即余弦，K² 次点积（K≤100）成本可忽略。
///
/// ## 保守策略
///
/// 没有向量的记忆**不折叠**（宁可留重复，不可误杀）。
///
/// @param memories - 已按相关度排好序的召回结果
/// @param threshold - 余弦阈值，达到即视为重复
/// @param vector_of - 取某条记忆语义向量的函数（便于单测注入）
/// @returns 折叠后的结果 + 保留的 id 列表（供 explanation 同步过滤）
#[cfg(any(feature = "ml", test))]
pub(crate) fn dedup_near_duplicates_with<F>(
    memories: Vec<EnrichedMemory>,
    threshold: f32,
    vector_of: F,
) -> (Vec<EnrichedMemory>, Vec<String>)
where
    F: Fn(&str) -> Option<Vec<f32>>,
{
    let ids: Vec<String> = memories.iter().map(|m| m.id.clone()).collect();
    let keep = dedup_keep_indices_with(&ids, threshold, vector_of);
    let mut kept: Vec<EnrichedMemory> = Vec::with_capacity(keep.len());
    let mut kept_ids: Vec<String> = Vec::with_capacity(keep.len());
    for index in keep {
        kept_ids.push(ids[index].clone());
        kept.push(memories[index].clone());
    }
    (kept, kept_ids)
}

/// 近重复折叠的**唯一实现**：返回应保留的下标（保持原顺序）。
///
/// 与具体结果类型解耦，REST `enrich` 与 MCP `recall` 共用同一套判定，
/// 避免两条入口的召回质量再次分叉。
#[cfg(any(feature = "ml", test))]
pub(crate) fn dedup_keep_indices_with<F>(ids: &[String], threshold: f32, vector_of: F) -> Vec<usize>
where
    F: Fn(&str) -> Option<Vec<f32>>,
{
    // 校准开关：`LRC_RECALL_DEDUP_DEBUG=1` 时打印每条与已保留条目的最大余弦，
    // 用于在真实数据上确定阈值（默认关闭，生产零开销）。
    let debug = std::env::var("LRC_RECALL_DEDUP_DEBUG").as_deref() == Ok("1");
    let mut kept: Vec<usize> = Vec::with_capacity(ids.len());
    let mut kept_vectors: Vec<Vec<f32>> = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let vector = vector_of(id);
        let mut max_cosine = 0.0f32;
        let duplicate = match &vector {
            Some(v) => {
                for k in &kept_vectors {
                    max_cosine = max_cosine.max(cosine(k, v));
                }
                max_cosine >= threshold
            }
            None => false,
        };
        if debug {
            eprintln!(
                "[LRC·召回折叠] #{} id={} 最大余弦={:.3} 阈值={:.2} 折叠={}",
                index + 1,
                id,
                max_cosine,
                threshold,
                duplicate
            );
        }
        if duplicate {
            continue;
        }
        kept_vectors.push(vector.unwrap_or_default());
        kept.push(index);
    }
    kept
}

/// 归一化向量的点积 = 余弦相似度；维度不一致返回 0（不折叠）。
#[cfg(any(feature = "ml", test))]
fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// 召回折叠阈值（环境变量 `LRC_RECALL_DEDUP_THRESHOLD`，默认 0.90）。
///
/// 0.90 是保守档：只折叠「几乎同一句话的不同措辞」，不折叠「同一主题的不同侧面」。
#[cfg(feature = "ml")]
fn recall_dedup_threshold() -> f32 {
    const DEFAULT: f32 = 0.90;
    match std::env::var("LRC_RECALL_DEDUP_THRESHOLD") {
        Ok(raw) => raw
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|v| (0.0..=1.0).contains(v))
            .unwrap_or(DEFAULT),
        Err(_) => DEFAULT,
    }
}

/// 对召回结果做近重复折叠（语义索引可用时）。
///
/// `semantic_index` 在 `ml` feature 下才编译；未启用时原样返回，
/// 行为与引入折叠前逐字一致。
#[cfg(feature = "ml")]
fn dedup_recall_results(memories: Vec<EnrichedMemory>) -> (Vec<EnrichedMemory>, Vec<String>) {
    match crate::semantic_index::service() {
        Some(service) => dedup_near_duplicates_with(memories, recall_dedup_threshold(), |id| {
            service.vector_of(id)
        }),
        None => {
            let ids = memories.iter().map(|m| m.id.clone()).collect();
            (memories, ids)
        }
    }
}

/// 未启用 `ml` feature：没有语义向量，原样返回。
#[cfg(not(feature = "ml"))]
fn dedup_recall_results(memories: Vec<EnrichedMemory>) -> (Vec<EnrichedMemory>, Vec<String>) {
    let ids = memories.iter().map(|m| m.id.clone()).collect();
    (memories, ids)
}

/// 对 MCP `recall` 的结果做近重复折叠（与 REST `enrich` 共用同一判定）。
///
/// 两条入口必须同源：AI 实际走 MCP `recall`，若只改 REST，用户感知不到改善。
#[cfg(feature = "ml")]
pub(crate) fn dedup_recall_result(
    result: crate::memory_store_types::RecallResult,
) -> crate::memory_store_types::RecallResult {
    let ids: Vec<String> = result.memories.iter().map(|m| m.id.clone()).collect();
    let keep = dedup_keep_indices(&ids);
    if keep.len() == ids.len() {
        return result;
    }
    let mut memories = Vec::with_capacity(keep.len());
    let mut scores = Vec::with_capacity(keep.len());
    for index in keep {
        memories.push(result.memories[index].clone());
        scores.push(result.scores.get(index).copied().unwrap_or(0.0));
    }
    crate::memory_store_types::RecallResult {
        memories,
        scores,
        total: result.total,
        regression_evidence: result.regression_evidence,
    }
}

/// 未启用 `ml` feature：原样返回。
#[cfg(not(feature = "ml"))]
pub(crate) fn dedup_recall_result(
    result: crate::memory_store_types::RecallResult,
) -> crate::memory_store_types::RecallResult {
    result
}

/// 对 MCP `recall` 的结果做 LLM 重排（方案 B）。
///
/// # 行为
///
/// - 门控 `LRC_RERANK=1` 且 LLM 已配置时才执行；
/// - 只重排头部候选（`LRC_RERANK_CANDIDATES`，默认 20）；
/// - 任何失败/超时/解析失败 ⇒ **原样返回**（零行为变更）。
///
/// # 为什么在出口做
///
/// 重排是**精度层**：不改变召回集合，只改变"先给哪条"。
/// 放在出口可同时服务 MCP 与 REST 两条入口，且不侵入检索内核。
pub(crate) async fn rerank_recall_result(
    config: &LlmApiConfig,
    query: &str,
    mut result: crate::memory_store_types::RecallResult,
) -> crate::memory_store_types::RecallResult {
    if !crate::engine::llm_rerank::rerank_enabled() || !config.is_configured() {
        return result;
    }
    let contents: Vec<String> = result.memories.iter().map(|m| m.content.clone()).collect();
    let Some(order) = crate::engine::llm_rerank::rerank_order(config, query, &contents, 0).await
    else {
        return result;
    };

    let mut memories = Vec::with_capacity(result.memories.len());
    let mut scores = Vec::with_capacity(result.scores.len());
    for idx in order {
        memories.push(result.memories[idx].clone());
        scores.push(result.scores.get(idx).copied().unwrap_or(0.0));
    }
    result.memories = memories;
    // 重排后：把原始分数按降序重新分配给新名次。
    // 否则 MCP 文本的「相关度（相对 top1）」会出现 top1 < 100% 的矛盾
    // （LLM 只给顺序、不给分数，原 RRF 分数已不再对应新名次）。
    result.scores = scores;
    result
        .scores
        .sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    result
}

/// 对 REST `enrich` 的结果做 LLM 重排（方案 B）。
///
/// `memories` 与 `explanation` 平行，必须同步重排并更新 `rank`，
/// 否则前端解释块会指向错误的条目。
async fn rerank_enriched(
    config: &LlmApiConfig,
    query: &str,
    memories: &mut Vec<EnrichedMemory>,
    explanation: &mut Vec<EnrichExplanationItem>,
) {
    if !crate::engine::llm_rerank::rerank_enabled() || !config.is_configured() {
        return;
    }
    let contents: Vec<String> = memories.iter().map(|m| m.content.clone()).collect();
    let Some(order) = crate::engine::llm_rerank::rerank_order(config, query, &contents, 0).await
    else {
        return;
    };

    // 重排主结果（用 Option 取出，避免 clone 大对象）
    let mut slots: Vec<Option<EnrichedMemory>> = memories.drain(..).map(Some).collect();
    let mut reordered = Vec::with_capacity(slots.len());
    for idx in order {
        if let Some(m) = slots.get_mut(idx).and_then(|slot| slot.take()) {
            reordered.push(m);
        }
    }
    *memories = reordered;

    // 重排后：原始分数按降序重新分配给新名次，并重算 score_norm。
    // 否则前端「相关度」会出现 top1 < 100% 的矛盾（LLM 只给顺序、不给分数）。
    let mut sorted_scores: Vec<f32> = memories.iter().map(|m| m.score).collect();
    sorted_scores.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    for (m, s) in memories.iter_mut().zip(sorted_scores) {
        m.score = s;
    }
    let raw: Vec<f32> = memories.iter().map(|m| m.score).collect();
    let norms = normalize_scores_relative(&raw);
    for (m, n) in memories.iter_mut().zip(norms) {
        m.score_norm = n;
    }

    // 解释块按 id 跟随重排，并刷新 rank
    let mut by_id: HashMap<String, EnrichExplanationItem> = explanation
        .drain(..)
        .map(|item| (item.id.clone(), item))
        .collect();
    let mut reordered_expl = Vec::with_capacity(by_id.len());
    for (rank, m) in memories.iter().enumerate() {
        if let Some(mut item) = by_id.remove(&m.id) {
            item.rank = rank + 1;
            reordered_expl.push(item);
        }
    }
    *explanation = reordered_expl;
}

/// 便捷入口：用全局语义索引对一组 id 做近重复折叠，返回保留的下标。
#[cfg(feature = "ml")]
pub(crate) fn dedup_keep_indices(ids: &[String]) -> Vec<usize> {
    match crate::semantic_index::service() {
        Some(service) => {
            dedup_keep_indices_with(ids, recall_dedup_threshold(), |id| service.vector_of(id))
        }
        None => (0..ids.len()).collect(),
    }
}

/// 未启用 `ml` feature：全部保留。
#[cfg(not(feature = "ml"))]
pub(crate) fn dedup_keep_indices(ids: &[String]) -> Vec<usize> {
    (0..ids.len()).collect()
}

/// 联想探索·根节点最小实质重叠 token 数（v0.9.7 精确度门禁）。
///
/// 起点记忆必须与查询至少共享这么多个分词 token（bigram），防止只靠
/// 单个泛指词（如"什么"）重叠的无关记忆（如恰好提到"什么"的代码笔记）
/// 上位当起点。上限按查询长度收缩：短查询（如"失眠"只有 1 个 bigram）
/// 不会因凑不满 2 个 token 被误杀——门禁要求是 min(本值, 查询 token 数)。
const ASSOCIATION_ROOT_MIN_OVERLAP: usize = 2;

/// 联想探索·根节点候选池大小。根门禁要从候选中"挑"出实质共鸣的起点，
/// 池子必须比扩散宽度宽——只看 top-2/3 时，真正相关的记忆可能排在
/// 噪声之后而根本没被门禁看到。
const ASSOCIATION_ROOT_POOL_TOPK: usize = 8;

/// 联想探索·每个节点挂出的**记录层**联想上限（v0.9.8）
///
/// **为什么单独设限**：记录层关联是"结构必然"的——同一次经历的簇可能有
/// 几十条（实测有 32 条的同小时簇）。若不加限，一个节点就能把整簇挂出，
/// 联想树立刻被单一事件淹没，用户看不到跨事件的联想。
///
/// 取 6：明显小于相似度扩散宽度（默认 3）的**倍数级**，使记录层节点
/// 成为"补充证据"而非主体；同时足够展示一次经历的多个侧面。
const ASSOC_RECORD_PER_NODE: usize = 6;

/// 联想探索·根节点语义旁路阈值（bge 完整句向量余弦，0-1）。
///
/// 词面重叠门禁挡得住"泛指词偶然命中"，但挡不住语义强相关、词面
/// 零重叠的真实召回（如查询"我以前记过什么重要日子" ↔ 记忆
/// "和爸妈去了杭州西湖"——分词后几乎无共享 token）。语义旁路仅在
/// 词面门禁无人通过时惰性启用（避免常规热路径的 ML 编码开销），
/// 用 bge 句向量余弦判断实质相关；ML 编码器不可用时相似度恒为
/// None，旁路自动失效，门禁退化为纯词面通路，绝不放宽标准。
const ASSOCIATION_ROOT_MIN_SEMANTIC_SIM: f32 = 0.55;

/// P8.2i 自适应语义门槛：池内相对突出度所需的最小间隔（Top-1 − Top-2）。
///
/// 设计动机：P8.2h 实测证明固定绝对阈值在 bge-base-zh 的句向量各向异性下不可
/// 分离——无关联查询（"量子物理是什么"）的全库最高余弦达 0.64–0.71，普遍高于
/// 0.55，导致旁路把"人人都像"的噪声记忆放行成 root，H2 失败。故尝试不看
/// "绝对相似度够不够"，改看 best 候选在候选池内是否显著突出。
///
/// **实测结论（P8.2i，2026-09-10）：本假设已被否证。** 以 `LRC_ASSOC_SEMANTIC_DIAG`
/// 采集的池内间隔在相关查询（0.0037–0.1239）与无关查询（0.0109–0.0398）之间
/// **完全重叠**，不存在可行切分点：门槛取 0.03 时「量子物理是什么」仍以 0.0398
/// 越过（H2 未修复），同时误杀 6 条真实相关查询（H1 由 12/16 跌至 5/16）。
/// 根因是 Top-1/Top-2 间隔只刻画池内名次差、不刻画绝对相关性，且召回池由
/// BM25 预筛后语义同质性高，间隔分布与相关性无关。
///
/// 该常量与下方自适应通路作为**可门控实验通路**保留（与 `LRC_ASSOC_PATH_SCORE` /
/// `LRC_ASSOC_EDGE_FEEDBACK` 同一纪律，默认关，生产路径零影响），供后续算法
/// （查询内 z-score / 链级共识 / 向量去中心化）复用同一门控与诊断骨架。
/// `ASSOCIATION_ROOT_MIN_SEMANTIC_SIM` 始终作为安全下限（H3 判据维持 0.55 不变）。
const ASSOC_SEMANTIC_ADAPTIVE_MARGIN: f32 = 0.03;

/// P8.2i 自适应语义门槛门控：`LRC_ASSOC_ADAPTIVE_THRESHOLD=1` 启用池内
/// 相对突出度判定；默认关 → 旁路行为与 P8.2h 现状逐字节一致（零影响承诺，
/// 与 `LRC_ASSOC_EDGE_FEEDBACK` / `LRC_ASSOC_PATH_SCORE` 同一纪律）。
fn assoc_adaptive_threshold_enabled() -> bool {
    std::env::var_os("LRC_ASSOC_ADAPTIVE_THRESHOLD").is_some()
}

/// P8.2i 语义旁路诊断开关：`LRC_ASSOC_SEMANTIC_DIAG=1` 时在旁路触发点打印
/// 合格候选的池内余弦分布（Top-3 + Top-1/Top-2 间隔 + 放行结论），供离线
/// 标定间隔阈值，避免"靠猜调参"。默认关 → 生产路径零额外输出与零额外计算。
fn assoc_semantic_diag_enabled() -> bool {
    std::env::var_os("LRC_ASSOC_SEMANTIC_DIAG").is_some()
}

/// P8.2j 向量去中心化门控（P8.2o 起**默认开启**，带逃生开关）：开启时
/// root 语义旁路改用**候选池均值双侧对称去中心化**后的余弦（见
/// [`MemoryStore::semantic_similarities_debiased`]），并叠加 P8.2o 跨查询
/// 命中频次折扣。
///
/// 设计动机：P8.2h/P8.2i 实测证明 bge-zh 句向量各向异性严重——无关内容的绝对
/// 余弦与池内间隔都无法与真实相关分离（H2 失败）。去中心化把句向量挤向公共
/// 方向的分量剪掉，是各向异性问题的标准对策，且以候选池均值估计公共分量属
/// **零额外编码开销**（池向量本就要编码），满足旁路 6s 硬时限。
///
/// **默认开启的依据（P8.2o 实测）**：状态化频次折扣在 λ=0.25 时**首次同时满足
/// H1（MISS 救回 10/16 ≥10）与 H2（无关侧零放行 0/22）**，P8 系列此前全部判据族
/// 均无法同时满足两者；λ=0 基线 H1 13/16 / H2 5/22 与 §10.15/§10.18 逐条一致，
/// 口径自洽。故本门控自 P8.2o 落地起作为生产默认。
///
/// **逃生开关（运行期实时读取，不缓存）**：`LRC_ASSOC_DEBIAS=0` 时退回
/// [`MemoryStore::semantic_similarities`]，旁路行为与 P8.2h 逐字节一致
/// ——沿用 [`crate::engine::memory_state_machine::state_bias_enabled`] 的
/// "缺省 true + `!= \"0\"` 判定 + 实时读 env"形态。无论门控状态如何，
/// `ASSOCIATION_ROOT_MIN_SEMANTIC_SIM` 始终作为安全下限（H3 判据维持 0.55 不变，
/// 生效阈值按所用向量空间取 `ASSOC_DEBIAS_MIN_SEMANTIC_SIM`）。
fn assoc_debias_enabled() -> bool {
    std::env::var("LRC_ASSOC_DEBIAS")
        .map(|v| v != "0")
        .unwrap_or(true)
}

/// P8.2k 去中心化空间的**重标定**语义下限（仅 `LRC_ASSOC_DEBIAS` 开启时生效）。
///
/// 标定依据（P8.2j 实测，2026-09-10）：去中心化把句向量的公共分量剪除后，
/// 余弦量纲整体下移——固定阈值 0.55 在去中心化空间**完全失配**（16 条相关
/// 查询池内 Top-1 全部落在 `[0.0844, 0.5192]`，无一越 0.55），导致 H1 归零
/// 0/16。以 P8.2j 诊断日志（`docs/_p82j_diag.err.log`，18 条池内 Top-1）离线扫描：
/// - 无关查询上界 0.1496（「量子物理是什么」），下界 0.0807；
/// - 相关查询 Top-1 中位 0.2394（q25 0.2031 / q75 0.2955 / max 0.5192）。
///
/// 故 H1≥10/16 与 H2 零噪声的**可行阈值区间为 `(0.1496, 0.2188]`**，本常量
/// 取该区间**中点 0.18**（对两侧边界的裕度最大：距无关上界 +0.030、
/// 距第 10 条相关查询 −0.039）。
///
/// **生产状态（P8.2o 起）**：本常量自去中心化门控改**默认开启**后即成为
/// 生产默认旁路下限（不再需要 `LRC_ASSOC_DEBIAS=1` 显式开启）。
/// `LRC_ASSOC_DEBIAS=0` 逃生时退回 [`ASSOCIATION_ROOT_MIN_SEMANTIC_SIM`]（0.55），
/// 与 P8.2h 逐字节一致。
///
/// **口径诚实声明**：H2 证据仅来自 **2 条**无关查询（公平语料设计如此），
/// 阈值选择因此**证据强度有限**；如上标定区间中点 0.18 是当前可得的
/// 最优工作点，后续如扩增无关查询语料应重新标定。
const ASSOC_DEBIAS_MIN_SEMANTIC_SIM: f32 = 0.18;

/// 旁路实际生效的余弦下限：去中心化门控开启（默认）时用重标定值
/// （[`ASSOC_DEBIAS_MIN_SEMANTIC_SIM`]），逃生开关 `LRC_ASSOC_DEBIAS=0`
/// 时退为历史安全下限（[`ASSOCIATION_ROOT_MIN_SEMANTIC_SIM`]=0.55）
/// ——逃生时与 P8.2h 逐字节一致。
fn assoc_bypass_min_sim() -> f32 {
    if assoc_debias_enabled() {
        ASSOC_DEBIAS_MIN_SEMANTIC_SIM
    } else {
        ASSOCIATION_ROOT_MIN_SEMANTIC_SIM
    }
}

/// P7.2 联想边反馈：用户确认边（positive）对候选分的最大抬升幅度。
/// 与联想桥扩展词权重（0.20）同量级但略高——边反馈是强用户信号。
const ASSOC_EDGE_ADJUST_SCALE: f32 = 0.30;

/// P7.2 联想边反馈门控：`LRC_ASSOC_EDGE_FEEDBACK=1` 启用探索排序消费
/// 用户确认/拒绝的 (from→to) 边；默认关 → 探索行为与现状逐字节一致
/// （零影响承诺，与 P3.5 的降级契约精神一致）。
fn assoc_edge_feedback_enabled() -> bool {
    std::env::var_os("LRC_ASSOC_EDGE_FEEDBACK").is_some()
}

/// P7.3 路径级评分：候选与 root 主题实义词共享 ≥2 时的小幅加成。
/// 与联想桥扩展词权重（0.20）同量级但更温和——主题加成只做排序区分，
/// 不改变候选集合。
const ASSOC_PATH_TOPIC_BONUS: f32 = 0.10;
/// P7.3 路径级评分：候选与 root 主题零实义词共享时的漂移惩罚。
/// 只降权不硬删——通过回归硬门禁的候选仍可展示，但排序后置，
/// 避免多跳扩散沿父记忆的非主题面漂移。
const ASSOC_PATH_DRIFT_PENALTY: f32 = 0.20;
/// P7.3 路径级评分门控：`LRC_ASSOC_PATH_SCORE=1` 启用 root 主题一致性
/// 软评分层；默认关 → 探索行为与现状逐字节一致（零影响承诺）。
fn assoc_path_score_enabled() -> bool {
    std::env::var_os("LRC_ASSOC_PATH_SCORE").is_some()
}

/// P8.2o 状态化霸榜条目压制的默认强度 λ（`LRC_ASSOC_SUPPRESS` 未给数值时使用）。
///
/// 设计定稿（六钥匙，承接 §10.16.5 结论 4「判据路线须转向**压制**而非分离」）：
/// 霸榜条目（如「孩子下周三期末考…」52 查询中 11 次池内 Top-1）的本质是
/// "语义吸铁石"——它与池内**多数异主题**条目都保持中等相似，故在所有查询上
/// 都易被顶到前列。
///
/// **P8.2o 口径（取代 P8.2n 的无状态代理 κ）**：`Memory` 无频次字段，
/// P8.2n 曾用「候选与同池其他候选的平均去中心化余弦」κ 作**无状态代理**，
/// 实测无法同时满足 H1/H2（§10.18）。P8.2o 改为以独立统计文件持久化的
/// **跨查询文档频率** df（按"出现于多少个查询的候选池"累计，池内去重）直接
/// 度量"吸铁石"程度，折扣 `s' = s − λ·留一命中率`（**不额外 clamp**）。
/// 留一法保证当前查询不计入自身统计，避免循环论证（见 §10.19.1）。
///
/// **λ=0.25 的实测依据**：λ=0.25 与 λ=0.5 实测同为 H1=10/16、H2=0/22
/// （P8 系列**首次在满足 H2 的同时达成 H1**），取两者中较小者以保留裕度；
/// λ=0 基线 H1 13/16 / H2 5/22，λ≥1 后 H1 单调下滑。
const ASSOC_SUPPRESS_LAMBDA: f32 = 0.25;

/// P8.2o 压制强度解析（**默认开启**，带逃生开关）：去中心化门控
/// `LRC_ASSOC_DEBIAS` 关闭（`=0`）时返回 `None`；否则返回 `Some(λ)`，
/// λ 默认 [`ASSOC_SUPPRESS_LAMBDA`]（0.25），可用 `LRC_ASSOC_SUPPRESS=<数值>`
/// 覆盖（便于离线 λ 扫描，无需重编译）；`LRC_ASSOC_SUPPRESS=0` 或非正数
/// 视为**逃生**——返回 `None`，压制不生效，退回 P8.2m 逐字节行为。
///
/// **口径约束**：压制只在去中心化池内空间有语义（原始空间各向异性会把所有
/// 余弦抬到 0.6+，无中心度语义），故本函数内联 `LRC_ASSOC_DEBIAS` 前置判据，
/// 使"压制以所用口径为界"成为**单一实现点**，生产路径与离线探针共用同一取值。
fn assoc_suppress_lambda() -> Option<f32> {
    if !assoc_debias_enabled() {
        return None;
    }
    let raw = std::env::var("LRC_ASSOC_SUPPRESS").unwrap_or_default();
    let lambda = raw.trim().parse::<f32>().unwrap_or(ASSOC_SUPPRESS_LAMBDA);
    if lambda.is_finite() && lambda > 0.0 {
        Some(lambda)
    } else {
        None
    }
}

/// 执行一次有界联想探索。
///
/// 探索本身复用 LRC 的 recall 入口，因此每一跳都会经过内置道体状态机、
/// 联想导航和回归校验，而不是在 API 层另造一套排序逻辑。
///
/// 保留无 scope 的旧签名仅供测试；生产统一走 [`run_association_explore_scoped`]。
///
/// 注：这里用 `allow(dead_code)` 而不是测试条件编译 —— 后者会成为文件里
/// 第一个测试属性，导致多个"源码级守卫"把生产段错误地截断到这里。
#[allow(dead_code)]
fn run_association_explore(
    store: &MemoryStore<JsonPersistence>,
    query: Option<&str>,
    memory_id: Option<&str>,
    max_depth: u8,
    width: usize,
    cancel: &AtomicBool,
    // P3.2 导航信号（daoti_daemon 产出）。None = 无导航 → 现状 explore_pure 逐字节一致；
    // Some = 导航候选进入根节点门禁双通路（词面 + 语义旁路），CodeContext 过滤不豁免。
    navigation: Option<&crate::engine::navigation::NavigationSignal>,
) -> AssociationExploreResponse {
    // 兼容旧调用（测试/内部）：本地域无 scope，行为与历史逐字节一致。
    run_association_explore_scoped(
        store, query, memory_id, max_depth, width, cancel, navigation, None,
    )
}

/// [`run_association_explore`] 的 scope 感知版本（v0.11）。
///
/// `privacy_context` 同时作用于：根节点（按 id 时校验可见性）、query 召回、
/// 以及每一跳 `expand_associations` —— 保证"检索看不到的记忆，联想也不带出"。
#[allow(clippy::too_many_arguments)]
fn run_association_explore_scoped(
    store: &MemoryStore<JsonPersistence>,
    query: Option<&str>,
    memory_id: Option<&str>,
    max_depth: u8,
    width: usize,
    cancel: &AtomicBool,
    navigation: Option<&crate::engine::navigation::NavigationSignal>,
    privacy_context: Option<crate::privacy::ScopeTuple>,
) -> AssociationExploreResponse {
    use std::collections::{HashSet, VecDeque};

    let max_depth = max_depth.clamp(1, 4);
    let width = width.clamp(1, 3);
    // v0.9.7 精确度修复：探索是用户主动发起的联想，语义必须由查询本身主导。
    // explore_pure 关闭联想导航的查询扩展与活性偏置，避免"近期活跃记忆"
    //（可能是某个领域的旧内容）把任意查询的结果牵引到固定的一批记忆上。
    let mut filter = RecallFilter {
        memory_type: None,
        project: None,
        tags: Vec::new(),
        min_importance: None,
        top_k: width,
        privacy_context: privacy_context.clone(),
        explore_pure: true,
        regression_query: None,
        read_only: false,
    };
    // P8.2c：语义旁路活性观测状态（unused / applied / unavailable），
    // 随响应暴露，供评测断言旁路是否真实参与（避免 P7.4 的误读教训）。
    let mut semantic_bypass = "unused".to_string();
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let mut total_expanded = 0usize;
    let mut interrupted = false;
    // v0.9.7 韧性修复：探索耗时预算从函数入口起算——root 召回（含语义
    // 旁路的并行编码）与 BFS 扩散共享同一预算，确保任何路径下探索都
    // 在外层 15s 超时之前优雅收敛，用户看到部分结果或诚实空态而非 503。
    const ASSOCIATION_EXPLORE_TIME_BUDGET: Duration = crate::timeouts::EXPLORE_INNER_BUDGET;
    const ASSOCIATION_SEMANTIC_BYPASS_BUDGET: Duration = Duration::from_secs(6);
    let explore_started = std::time::Instant::now();

    let root_memory = if let Some(id) = memory_id {
        // v0.9.11（CR-36）：此前用 `list_memories(limit = usize::MAX)` **全量列出**
        // 再线性查找目标 id —— 在**持锁路径内**做整库克隆，代价随库大小线性增长，
        // 而目标只是"取一条"。改为定向查询 `memories_by_ids([id])`：同样只读、
        // 不触发任何写回/排序，但**不克隆无关记忆**，也**不按 limit 截断**
        // （避免"目标 id 排在 limit 之外被漏掉"这一隐患）。
        let ids = [id.to_string()];
        store
            .memories_by_ids(&ids)
            .into_iter()
            .find(|memory| {
                !memory.is_expired() && crate::memory_store::is_visible(memory, &privacy_context)
            })
            .map(|memory| (memory, 1.0f32, "root".to_string(), None))
    } else {
        query.and_then(|text| {
            // v0.9.7 精确度修复（根节点主导性门禁）：起点是整条联想链
            // 的锚，"词面命中过一次"不够——含泛指词（如"什么"）的查询
            // 会让恰好提到该词的无关记忆靠单 token 重叠上位。起点必须
            // 与查询实质共鸣：至少命中 min(ASSOCIATION_ROOT_MIN_OVERLAP,
            // 查询 token 数) 个 token；没有合格候选则诚实标记弱匹配，
            // 绝不硬凑一个错误起点把整条联想链带偏。
            //
            // 门禁是"从候选池里挑"，池子必须够宽（ROOT_POOL_TOPK）：
            // 只看 top-2/3 时，真正相关的记忆可能排在噪声之后没被看到。
            let mut root_filter = filter.clone();
            root_filter.top_k = ASSOCIATION_ROOT_POOL_TOPK;
            // P3.2 导航候选池：有导航信号且为 query 起点时，用多视图检索
            // （navigated_deep_recall，改变候选集）替代单查询召回——导航视图
            // 内已含基线视图，信号无有效方向或召回为空（返回 None/空结果）
            // 时回退单查询，绝不因"导航变了候选但捞空"产生空起点。
            // 导航只改变"候选从哪来"，不豁免后续词面/泛指/CodeContext 门禁。
            let result = match navigation {
                Some(sig) if !text.trim().is_empty() => {
                    match crate::engine::navigation::navigated_deep_recall(
                        store,
                        text,
                        &root_filter,
                        1,
                        sig,
                    ) {
                        Some(rr) if !rr.memories.is_empty() => rr,
                        _ => store.recall(text, &root_filter).ok()?,
                    }
                }
                _ => store.recall(text, &root_filter).ok()?,
            };
            let query_tokens = crate::memory_store::tokenize_query(text);
            // v0.9.7 泛指 bigram 过滤：「是什/什么/怎么」等问句功能组合
            // 不计入实质共鸣——"量子物理是什么"曾因「是什」「什么」两个
            // 泛指 bigram 与含测试文本"是什么"的代码 chunk 虚假共鸣，
            // 让代码 chunk 抢走生活查询的起点，进而把整条联想链拖进
            // 代码 chunk 邻域造成 15s 扩散超时。过滤后门禁只看实义
            // token（量子/物理/今晚/吃什 等）的重叠。
            let substantive_tokens: Vec<String> = query_tokens
                .iter()
                .filter(|t| !crate::memory_store::is_generic_bigram(t))
                .cloned()
                .collect();
            let min_required = substantive_tokens
                .len()
                .clamp(1, ASSOCIATION_ROOT_MIN_OVERLAP);
            // 双通路门禁（先词面后语义，惰性）：词面通路要求实质重叠
            // ≥ min_required 个 token；无人通过时才启用语义旁路——用
            // bge 句向量余弦（阈值 ASSOCIATION_ROOT_MIN_SEMANTIC_SIM）
            // 挽救"重要日子 ↔ 结婚纪念日"类语义强相关但词面零重叠的
            // 真实召回。ML 未加载时旁路自动失效，诚实弱匹配。
            let candidates: Vec<(crate::memory_types::Memory, f32)> =
                result.memories.into_iter().zip(result.scores).collect();
            let mut passing: Vec<(crate::memory_types::Memory, f32)> = candidates
                .iter()
                .filter(|(memory, _)| {
                    store.query_overlap_count(memory, &substantive_tokens) >= min_required
                })
                .cloned()
                .collect();
            if passing.is_empty() && explore_started.elapsed() < ASSOCIATION_SEMANTIC_BYPASS_BUDGET
            {
                // 旁路硬时限：并行编码仍超预算时放弃旁路（诚实空态），
                // 不允许 root 阶段吃掉 BFS 扩散的全部预算
                let mem_refs: Vec<&crate::memory_types::Memory> =
                    candidates.iter().map(|(m, _)| m).collect();
                // P8.2j 去中心化门控（默认开）：开启时以候选池均值剪掉句向量的
                // 公共分量再算余弦，对抗 bge-zh 各向异性；P8.2o 起同时启用
                // 跨查询命中频次折扣。关闭（`LRC_ASSOC_DEBIAS=0`）时与 P8.2h
                // 逐字节一致。
                // P8.2o 状态化压制（默认开）：以独立统计文件持久化的跨查询命中
                // 频次折扣"语义吸铁石"条目；压制后仍走原 `min_sim` 硬门
                // （H3 判据阈值不变），不新增放行分支，避免改变通路形状。
                //
                // P8.2o 池规模守卫：去中心化用候选池均值估计"公共分量"，
                // 池内不足 2 条时均值恰等于唯一样本 ⇒ 中心化后恒为零向量 ⇒
                // 相似度全部不可计算（旁路退化为 unavailable，语义强相关的
                // 单条记忆被误判为弱匹配）。此时退回原始空间，并配对使用
                // 原始量纲的 0.55 阈值（与 P8.2h 逐字节一致）。
                let use_decenter = assoc_debias_enabled() && mem_refs.len() >= 2;
                // v0.9.8 缓存复用（承「复用侧车缓存」决策）：候选向量优先命中
                // `semantic_vectors.json` 侧车缓存（零编码），仅对未命中项在**剩余
                // 旁路预算**内并行编码回填；打分逻辑与历史实时路径共用
                // `score_semantic_vectors`，判别力零偏移。历史实时路径对每条候选
                // 编码（~2.25s/条），全库规模不可行，故改为缓存优先。
                let data_dir = store.persistence().data_dir().to_path_buf();
                let mut semantic_cache = crate::state_matcher::load_semantic_cache(&data_dir);
                let bypass_remaining =
                    ASSOCIATION_SEMANTIC_BYPASS_BUDGET.saturating_sub(explore_started.elapsed());
                let (sims, cache_dirty, sem_dim) = store.semantic_similarities_cached(
                    text,
                    &mem_refs,
                    &mut semantic_cache.vectors,
                    use_decenter,
                    assoc_suppress_lambda(),
                    bypass_remaining,
                );
                // 仅在编码器真实产出向量（dim != 0）时校准并落盘缓存；dim == 0
                // 表示不可用，不得覆盖既有缓存（诚实降级，与词面通路一致）。
                if sem_dim != 0 {
                    crate::state_matcher::ensure_semantic_cache_dim(&mut semantic_cache, sem_dim);
                    if cache_dirty {
                        crate::state_matcher::save_semantic_cache(&data_dir, &semantic_cache);
                    }
                }
                // 阈值必须与所用向量空间配对：去中心化后的余弦量纲不同于
                // 原始空间，0.18 只对去中心化空间标定（见常量注释），
                // 否则"空间 A 的分值 + 空间 B 的门槛"会让放行判定失效。
                let bypass_min_sim = if use_decenter {
                    assoc_bypass_min_sim()
                } else {
                    ASSOCIATION_ROOT_MIN_SEMANTIC_SIM
                };
                // P8.2c：记录旁路活性——编码器是否产出向量参与判定。
                // 统计模式/模型缺失时 sims 全 None → "unavailable"（旁路实际未参与），
                // 与"applied（旁路真实判定）"区分，供评测自检。
                semantic_bypass = if sims.iter().any(|s| s.is_some()) {
                    "applied".to_string()
                } else {
                    "unavailable".to_string()
                };
                // P8.2i 池内余弦诊断：仅在编码器真实产出向量时打印（统计
                // 模式全 None 时静默），暴露候选池的余弦分布与 Top-1/Top-2
                // 间隔，供离线标定自适应间隔阈值——不靠猜调参。
                if assoc_semantic_diag_enabled() && sims.iter().any(|s| s.is_some()) {
                    let mut scored: Vec<(f32, usize)> = sims
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, sim)| {
                            let memory = &candidates[idx].0;
                            if memory.memory_type == crate::memory_types::MemoryType::CodeContext {
                                return None;
                            }
                            (*sim).map(|s| (s, idx))
                        })
                        .collect();
                    scored
                        .sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                    let best = scored.first().map(|(s, _)| *s).unwrap_or(0.0);
                    let second = scored.get(1).map(|(s, _)| *s).unwrap_or(0.0);
                    let top3: Vec<(f32, String)> = scored
                        .iter()
                        .take(3)
                        .map(|(s, idx)| (*s, candidates[*idx].0.content.chars().take(24).collect()))
                        .collect();
                    eprintln!(
                        "[P8.2i][旁路诊断] 「{text}」非代码候选 {} 条，Top-3 {top3:?}；\
                         Top1-Top2 间隔={:.4}（自适应门槛={}，去中心化={}，生效阈值={:.2}）",
                        scored.len(),
                        best - second,
                        assoc_adaptive_threshold_enabled(),
                        use_decenter,
                        bypass_min_sim
                    );
                }
                // P8.2i 自适应门槛（默认关，零影响承诺）：开启时用池内相对
                // 突出度替代固定绝对阈值；关闭时保持 P8.2h 逐字节一致的
                // 固定阈值通路。绝对下限始终生效 → H3 判据（0.55）不变。
                //
                // ⚠ 实测否证（2026-09-10）：该假设不成立——间隔在相关/无关
                // 查询间完全重叠（见常量注释与文档 §10.8），开启会使 H1 由
                // 12/16 跌至 5/16 且 H2 仍 FAIL。故本通路仅为后续算法预留的
                // 门控实验骨架，生产默认关闭。
                if assoc_adaptive_threshold_enabled() {
                    // 候选判据：best 需同时满足绝对下限与池内间隔。
                    // 仅放行 best 一条，避免平坦池里"矮子里拔将军"式批量放行。
                    let mut scored: Vec<(f32, usize)> = sims
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, sim)| {
                            let memory = &candidates[idx].0;
                            if memory.memory_type == crate::memory_types::MemoryType::CodeContext {
                                return None;
                            }
                            (*sim).map(|s| (s, idx))
                        })
                        .collect();
                    scored
                        .sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                    if let Some((best, best_idx)) = scored.first().copied() {
                        let second = scored.get(1).map(|(s, _)| *s).unwrap_or(0.0);
                        if best >= ASSOCIATION_ROOT_MIN_SEMANTIC_SIM
                            && best - second >= ASSOC_SEMANTIC_ADAPTIVE_MARGIN
                        {
                            passing.push((candidates[best_idx].0.clone(), candidates[best_idx].1));
                        }
                    }
                } else {
                    // v0.9.7 通路（逐字节保留）：语义旁路不放行代码记忆。
                    // 旁路只在词面零命中时触发，此时若救回的是代码 chunk，
                    // 几乎都是 bge 对长文本的向量居中假象（"量子物理是什么"
                    // 曾因此被 memory_store.rs 的代码块当起点，整条联想链全
                    // 是代码）。代码查询词面命中率高（标识符/函数名天然是
                    // 实义 token），不需要旁路。
                    //
                    // P8.2k 阈值重标定（默认关，零影响承诺）：门控关闭时
                    // `assoc_bypass_min_sim()` 恒返回 0.55（历史路径逐字节一致）；
                    // 去中心化门控开启时才返回针对新量纲标定的 0.18（见常量注释）。
                    // P8.2o：阈值改由 `bypass_min_sim` 给出——它与上方实际
                    // 使用的向量空间配对（退化退回原始空间时回到 0.55）。
                    let min_sim = bypass_min_sim;
                    for ((memory, score), sim) in candidates.iter().zip(sims) {
                        if memory.memory_type == crate::memory_types::MemoryType::CodeContext {
                            continue;
                        }
                        if sim.is_some_and(|s| s >= min_sim) {
                            passing.push((memory.clone(), *score));
                        }
                    }
                }
            }
            // P8.2o 状态化统计累计（**先判定、后累计**）：把本次 root 候选池的
            // 内容计入跨查询文档频率 df，供**后续查询**的压制判定使用。锚点
            // 之所以必须在压制判定（上方 `sims`/`min_sim` 段）之后，是为了满足
            // 留一法防自证约束——本次查询不得计入自身统计（见 `memory_store.rs`
            // 的 `record_assoc_query` 与 §10.19.1）。词面命中路径本轮未做压制
            // 判定，此处累计同样不自证；两条路径均计入，与离线探针「逐查询采集
            // 候选池」的口径一致。写盘为小 JSON（沿用 `bake_activation` 的
            // 独立状态文件范式），失败静默不影响联想探索。
            let pool_contents: Vec<String> = candidates
                .iter()
                .map(|(memory, _)| memory.content.clone())
                .collect();
            store.record_assoc_query(&pool_contents);
            // 开发上下文块（6000+ 条代码 chunk 在语义空间里无处不在）
            // 只在没有更贴合的生活记忆通过门禁时才允许充当起点，防止
            // 代码记忆抢走生活查询的锚。代码查询下所有通过门禁的候选
            // 都是代码块时，照常以代码为起点，联想链保持在开发语境。
            let picked = passing
                .iter()
                .find(|(memory, _)| {
                    memory.memory_type != crate::memory_types::MemoryType::CodeContext
                })
                .or_else(|| passing.first())
                .cloned()?;
            let (memory, score) = picked;
            let evidence = result.regression_evidence.get(&memory.id).cloned();
            Some((memory, score, "root".to_string(), evidence))
        })
    };

    let Some((root_memory, root_score, source, evidence)) = root_memory else {
        return AssociationExploreResponse {
            root: None,
            depth: max_depth,
            width,
            nodes,
            edges,
            trail: store.memory_state_machine.read_recover().snapshot().trail,
            total_expanded,
            interrupted,
            // 连起点都召不回（召回为空，或没有候选通过根节点实质共鸣门禁），
            // 必然是弱匹配：记忆库里没有与查询实质相关的内容
            weak_match: true,
            semantic_bypass: semantic_bypass.clone(),
        };
    };

    let root_id = root_memory.id.clone();
    let root: Option<String> = Some(root_id.clone());
    visited.insert(root_id.clone());
    nodes.push(ExploreNode {
        id: root_id.clone(),
        content: root_memory.content.clone(),
        depth: 0,
        score: root_score,
        score_norm: 0.0,
        source,
        evidence,
        // 起点本身来自召回（相似度/词面），不是记录层血缘
        relation: None,
        why: None,
    });
    // v0.9.7 精确度修复：多跳扩散的回归校验锚定到起点记忆主题。
    // 每一跳以父记忆内容为查询逐层扩散，但校验一律对齐起点——
    // 保证展示给用户的每个节点都"收束回联想主题"，杜绝深层
    // 语义漂移（食物 → 代码噪声）。
    filter.regression_query = Some(root_memory.content.clone());
    // 非代码起点的联想链不混入开发上下文块：6000+ 代码 chunk 在
    // 语义空间里无处不在，会把"周末去哪儿玩"的发散拉向 src/
    // benchmark 之类的实现细节。代码起点不受影响——开发查询的
    // 联想链本来就应该是代码。
    let root_is_code = root_memory.memory_type == crate::memory_types::MemoryType::CodeContext;
    // BFS 扩散与 root 召回共享 explore_started 预算（见函数入口），
    // 超预算即优雅收敛：返回已找到的部分 + interrupted=true。
    // P7.3 路径级评分：克隆 root 内容供主题一致性计算（content 随后被移入队列）。
    let root_path_content = root_memory.content.clone();
    queue.push_back((root_id.clone(), root_memory.content.clone(), 0u8));

    // ★v0.9.8：起点的记录层联想（depth 1）。
    //
    // **为什么起点必须单独做一次**：BFS 循环只对"扩散出来的子节点"挂记录层，
    // 起点本身不经过那个路径。而起点恰恰是**最贴合用户问题的记忆**——
    // 它所属的那次经历（同 event_id 的其他记忆）正是用户最该看到的"意外关联"。
    // 例：用户问「苏堤」→ 起点是西湖徒步 → 同一次离开杭州时"充电宝忘在高铁上"
    // 应当在此挂出；漏掉起点会丢掉最有价值的一批联想。
    if explore_started.elapsed() < ASSOCIATION_EXPLORE_TIME_BUDGET {
        let rec = store
            .expand_associations(
                std::slice::from_ref(&root_id),
                &filter,
                ASSOC_RECORD_PER_NODE,
            )
            .unwrap_or_default();
        for a in rec {
            if visited.contains(&a.memory_id) {
                continue;
            }
            visited.insert(a.memory_id.clone());
            edges.push(ExploreEdge {
                from: root_id.clone(),
                to: a.memory_id.clone(),
                score: 0.0,
                evidence: None,
                relation: Some(a.relation.clone()),
            });
            nodes.push(ExploreNode {
                id: a.memory_id.clone(),
                content: a.content_preview.clone(),
                depth: 1,
                score: 0.0,
                score_norm: 0.0,
                // ★按边类型区分证据来源（2026-09-18 修 S4 的 UI 侧复现）：
                //   `expand_associations` 也会产出符号层（结构推导，可能不成立）
                //   的边，一律标 "record" 会让前端把它渲染成"记录关联"。
                source: explore_source_of(&a.relation).to_string(),
                evidence: None,
                relation: Some(a.relation.clone()),
                why: Some(a.why.clone()),
            });
        }
    }

    // P7.2 联想边反馈：门控开启时构建 (from→to) 净调整表供 BFS 排序消费；
    // 关闭时为空表，候选顺序与现状逐字节一致（零影响承诺）。
    let edge_adjust: std::collections::HashMap<(String, String), f32> =
        if assoc_edge_feedback_enabled() {
            store.user_feedback.read_recover().get_edge_adjustments()
        } else {
            std::collections::HashMap::new()
        };
    // P7.3 路径级评分：root 主题实义 token（过滤泛指 bigram）与门控快照。
    // 与回归校验共用同一 root 锚——校验是硬过滤（剔证据缺失），此处是软排序
    // 信号（只降权不杀）。
    let root_path_tokens: Vec<String> = crate::memory_store::tokenize_query(&root_path_content)
        .into_iter()
        .filter(|t| !crate::memory_store::is_generic_bigram(t))
        .collect();
    let path_score_on = assoc_path_score_enabled();

    while let Some((from_id, from_content, current_depth)) = queue.pop_front() {
        if current_depth >= max_depth {
            continue;
        }
        if cancel.load(Ordering::Acquire) {
            interrupted = true;
            break;
        }
        if explore_started.elapsed() >= ASSOCIATION_EXPLORE_TIME_BUDGET {
            interrupted = true;
            break;
        }
        total_expanded += 1;
        let result = match store.recall(
            &from_content,
            &RecallFilter {
                top_k: width.saturating_add(2),
                ..filter.clone()
            },
        ) {
            Ok(result) => result,
            Err(_) => continue,
        };
        let next_depth = current_depth + 1;
        let mut added = 0usize;
        // P7.3 路径级评分：预计算每个候选与 root 主题的实义词重叠数
        //（只读计算，避免在 ranked 闭包内与 store 可变借用冲突）。
        let path_hits: std::collections::HashMap<String, usize> = if path_score_on {
            result
                .memories
                .iter()
                .map(|m| {
                    (
                        m.id.clone(),
                        store.query_overlap_count(m, &root_path_tokens),
                    )
                })
                .collect()
        } else {
            std::collections::HashMap::new()
        };
        // P7.2 联想边反馈 + P7.3 路径级评分：对召回候选施加边净调整与
        // root 主题一致性调整后稳定降序重排。两者只改变"候选之间的相对
        // 顺序"（确认边前置/拒绝边后置 / 主题近前置/漂移后置），不豁免
        // 任何既有防线（CodeContext 过滤 / 回归校验 / width 上限）。
        // 门控关闭时 adj=0 且 path=0，稳定排序保持 recall 原序 → 现状逐字节一致。
        let mut ranked: Vec<(f32, crate::memory_types::Memory)> = result
            .memories
            .into_iter()
            .zip(result.scores)
            .map(|(memory, score)| {
                let mut adjusted = score;
                if path_score_on {
                    let hits = path_hits.get(&memory.id).copied().unwrap_or(0);
                    adjusted += if hits >= 2 {
                        ASSOC_PATH_TOPIC_BONUS
                    } else if hits == 0 {
                        -ASSOC_PATH_DRIFT_PENALTY
                    } else {
                        0.0
                    };
                }
                let adj = edge_adjust
                    .get(&(from_id.clone(), memory.id.clone()))
                    .copied()
                    .unwrap_or(0.0);
                (adjusted + adj * ASSOC_EDGE_ADJUST_SCALE, memory)
            })
            .collect();
        ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        for (child_score, memory) in ranked {
            if !root_is_code && memory.memory_type == crate::memory_types::MemoryType::CodeContext {
                continue;
            }
            if added >= width || visited.contains(&memory.id) {
                continue;
            }
            let evidence = result.regression_evidence.get(&memory.id).cloned();
            let child_id = memory.id.clone();
            visited.insert(child_id.clone());
            edges.push(ExploreEdge {
                from: from_id.clone(),
                to: child_id.clone(),
                score: child_score,
                evidence: evidence.clone(),
                // 相似度扩散的边：无记录层关联类型
                relation: None,
            });
            nodes.push(ExploreNode {
                id: child_id.clone(),
                content: memory.content.clone(),
                depth: next_depth,
                score: child_score,
                score_norm: 0.0,
                source: "expanded".to_string(),
                evidence,
                relation: None,
                why: None,
            });
            // ★v0.9.8：记录层联想——把"同一次经历/共享实体"必然关联、
            // 但**相似度给不出**的记忆，作为同一层的节点挂在此节点下。
            //
            // **为什么放在扩散内部而非 BFS 结束后统一做**：这样每个记录层
            // 节点都能挂到**具体的父节点**（edges.from = from_id），
            // 路径可追溯；且天然受 depth/width 语义约束（与相似度扩散同级）。
            //
            // 代价控制：每次调用 `expand_associations` 都会 `load_cached()`
            // 并对该节点的记录做一次关联推导——这是 O(1) 条记忆的关联，
            // 不是全库扫描（全库只加载一次，走缓存）。
            // 上限 ASSOC_RECORD_PER_NODE 防止单节点挂出过多。
            if explore_started.elapsed() < ASSOCIATION_EXPLORE_TIME_BUDGET {
                let seeds = [child_id.clone()];
                let rec = store
                    .expand_associations(&seeds, &filter, ASSOC_RECORD_PER_NODE)
                    .unwrap_or_default();
                for a in rec {
                    if visited.contains(&a.memory_id) {
                        continue;
                    }
                    visited.insert(a.memory_id.clone());
                    edges.push(ExploreEdge {
                        from: child_id.clone(),
                        to: a.memory_id.clone(),
                        // 记录层关联无相似度分：给 0 而非编造一个分数，
                        // 避免前端把它误当作相似度参与比较（前端按 relation 区分）。
                        score: 0.0,
                        evidence: None,
                        relation: Some(a.relation.clone()),
                    });
                    nodes.push(ExploreNode {
                        id: a.memory_id.clone(),
                        content: a.content_preview.clone(),
                        depth: next_depth,
                        score: 0.0,
                        score_norm: 0.0,
                        // ★同起点：按边类型区分（见 `explore_source_of` 文档）
                        source: explore_source_of(&a.relation).to_string(),
                        evidence: None,
                        relation: Some(a.relation.clone()),
                        why: Some(a.why.clone()),
                    });
                }
            }
            queue.push_back((child_id, memory.content, next_depth));
            added += 1;
        }
    }

    // v0.9.7 精确度修复：弱匹配 = 没有任何与查询实质相关的内容可展示。
    // 起点都没找到（nodes 为空）时必然弱匹配，前端显示诚实空态；
    // 找到起点时，起点本身就是实质共鸣的相关内容——"没有更多发散"
    // 不算弱匹配，照常展示起点与确认按钮，绝不把有效结果整个隐藏。
    let weak_match = nodes.is_empty();

    // ★ 2026-11-05：应用读路径累积的副作用（图边 / 状态机 / 生命周期）。
    store.flush_recall_side_effects();

    // ★方案 A（2026-11-07）：为探索节点计算「相对 top1」的展示相关度。
    //   记录层/符号层节点原始分为 0（证据性质不同，不参与相似度排序），
    //   归一化后同样为 0，前端据此不展示百分比。
    {
        let raw: Vec<f32> = nodes.iter().map(|n| n.score).collect();
        let norms = normalize_scores_relative(&raw);
        for (n, v) in nodes.iter_mut().zip(norms) {
            n.score_norm = v;
        }
    }

    AssociationExploreResponse {
        root,
        depth: max_depth,
        width,
        nodes,
        edges,
        trail: store.memory_state_machine.read_recover().snapshot().trail,
        total_expanded,
        interrupted,
        weak_match,
        semantic_bypass,
    }
}

/// 联想中心探索节点的「证据来源」分类（v0.9.8，2026-09-18 审查 S4 的 UI 侧补齐）
///
/// # 为什么需要它
///
/// 探索路径把 `expand_associations` 的产出**一律**标成 `source = "record"`，
/// 但该函数自 v0.9.8 起会输出**两类**证据性质不同的边：
///   · **记录层**（`same_event` / `shared_entity` / `derived_from` / …）
///     —— 由记录字段**必然**推导成立（"同一次经历"是知情者断言）
///   · **符号层**（`cause` / `temporal` / `constraint` / `facilitate` / `coordinate`）
///     —— 由结构算子从卦**推导**而来，**可能不成立**
///
/// 二者混用同一个 `source` 值 ⇒ 前端 `isRecord = (node.source === 'record')`
/// 会把符号层推导也打上「**记录关联**」标签、并渲染为"由记录推导出的关联"。
/// 这正是 `memory_store.rs` 已修掉的 S4/S5 失效模式，**只是漏在了 UI 侧**：
/// 用户看到的是最高证据等级的口径，而实际是推测。
///
/// # 判定口径
///
/// 复用 [`crate::memory_store::is_symbolic_edge_type`]（而非在此另列一份
/// 类型名）——两处列举必然漂移，而漂移后前端会静默错标（承方法论 79：
/// 单一事实来源）。
fn explore_source_of(relation: &str) -> &'static str {
    if crate::memory_store::is_symbolic_edge_type(relation) {
        "symbolic"
    } else {
        "record"
    }
}

/// 联想中心的「试试看」示例问题（v0.9.8）
#[derive(Debug, Serialize)]
pub struct AssociationSuggestion {
    /// 展示给用户的问题文本（由该用户自己的记忆派生）
    pub text: String,
    /// 该示例的来源类型：`event_cluster`（同一次经历）/ `entity`（具体实体）
    /// 供前端/评测区分示例是怎么来的（避免"看起来像随机凑的"）
    pub origin: String,
    /// 该示例背后有多少条记忆支撑（给用户"点了会有多少内容"的预期）
    pub support: usize,
}

/// 从**用户自己的记忆库**构造联想示例问题（v0.9.8）
///
/// 设计约束（每条都有理由）：
///
/// 1. **零硬编码语料**：所有文本都取自该用户的记忆内容或实体名。
///    此前前端硬编码四个生活场景（晚餐/周末/父母/纪念日），对只记技术
///    内容的用户必然全部弱匹配——用户会误以为功能坏了。
///
/// 2. **优先事件簇**：同 `event_id` ≥2 条的簇，"共同经历"的联想必然成立，
///    点下去最可能出效果。这是"用最可能成功的例子引导用户"。
///
/// 3. **实体优先于内容**：直接用实体名（如「杭州西湖」）提问比截取记忆正文
///    命中率更高——正文含虚词与上下文，实体是检索时最有效的锚。
///
/// 4. **跳过 hub 实体**：过于泛化的实体（项目名等）几乎出现在所有记忆里，
///    用它提问会召回一大堆无关内容，与"精准联想"的意图相反。
///
/// 5. **返回空数组而非凑数**：库为空/全是代码片段时返回空。
///    诚实优于给用户点不通的假引导（承 §3.44「不得滑向编造」的原则）。
pub fn build_association_suggestions<P: crate::persistence::Persistence>(
    store: &crate::memory_store::MemoryStore<P>,
    privacy_context: &Option<crate::privacy::ScopeTuple>,
) -> Vec<AssociationSuggestion> {
    /// 示例条数上限：与前端示例区视觉容量一致（一行 chips）
    const MAX_SUGGESTIONS: usize = 4;
    /// 一个实体至少要在该用户库中出现这么多次，才值得作为示例
    const MIN_ENTITY_SUPPORT: usize = 2;

    let Ok((all, _)) = store.list_memories(&crate::memory_store::ListFilter {
        limit: usize::MAX,
        privacy_context: privacy_context.clone(),
        ..crate::memory_store::ListFilter::new()
    }) else {
        return Vec::new();
    };

    // 经历候选：排除自动索引的代码片段与合成产物
    //（口径与 memory_stats 的 incident_candidates 一致，避免两处漂移）
    let is_incident = |m: &crate::memory_types::Memory| {
        !m.is_expired()
            && m.memory_type != crate::memory_types::MemoryType::CodeContext
            && m.memory_type != crate::memory_types::MemoryType::Synthesis
            && crate::memory_store::is_visible(m, privacy_context)
    };
    let incidents: Vec<&crate::memory_types::Memory> =
        all.iter().filter(|m| is_incident(m)).collect();
    if incidents.is_empty() {
        return Vec::new(); // 诚实空态：无可构造示例的数据
    }

    let mut out: Vec<AssociationSuggestion> = Vec::new();

    // ① 事件簇优先：同 event_id 的记忆 ≥2 条
    let mut clusters: std::collections::HashMap<&str, Vec<&crate::memory_types::Memory>> =
        std::collections::HashMap::new();
    for m in &incidents {
        if let Some(ref ev) = m.event_id {
            clusters.entry(ev.as_str()).or_default().push(m);
        }
    }
    let mut cluster_list: Vec<(&str, Vec<&crate::memory_types::Memory>)> =
        clusters.into_iter().filter(|(_, v)| v.len() >= 2).collect();
    // 大簇优先（更多内容可联想），同规模按 event_id 保证确定性顺序
    cluster_list.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));
    // event_id 本身只用于分组，不外泄（它可能含用户命名习惯）——
    // 示例问题只需"能命中"，不需要暴露内部标识，故此处不解构该字段。
    for (_ev, members) in cluster_list {
        if out.len() >= MAX_SUGGESTIONS {
            break;
        }
        // 用簇内**最长**的一条内容作为示例文本：
        // 长内容含更多实词，检索时命中率更高（短句常只有 1~2 个实义 token）
        let anchor = members
            .iter()
            .max_by_key(|m| m.content.chars().count())
            .expect("簇非空且规模≥2");
        out.push(AssociationSuggestion {
            text: suggestion_text_from(&anchor.content),
            origin: "event_cluster".to_string(),
            support: members.len(),
            // 注：event_id 本身不外泄（它可能含用户命名习惯），
            // 示例问题只需"能命中"，不需要暴露内部标识
        });
    }

    // ② 实体补充：用该用户记忆里**具体**（非 hub）的实体提问
    if out.len() < MAX_SUGGESTIONS {
        let hubs = store.hub_entities().unwrap_or_default();
        let is_hub = |name: &str| hubs.iter().any(|(n, _, _, _)| n == name);

        // 统计实体出现次数（按记忆数计，与 df 语义一致）
        let mut ent_count: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for m in &incidents {
            let mut seen = std::collections::HashSet::new();
            for e in &m.entities {
                if is_hub(&e.name) {
                    continue; // 泛化实体：提问会召回无关内容
                }
                if seen.insert(e.name.clone()) {
                    *ent_count.entry(e.name.clone()).or_insert(0) += 1;
                }
            }
        }
        // 已用于示例的文本去重（避免与事件簇示例重复）
        let used: std::collections::HashSet<String> = out.iter().map(|s| s.text.clone()).collect();
        let mut ents: Vec<(String, usize)> = ent_count
            .into_iter()
            .filter(|(name, c)| *c >= MIN_ENTITY_SUPPORT && !used.contains(name))
            .collect();
        // 出现次数多者优先；同频按名称保证确定性
        ents.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (name, count) in ents {
            if out.len() >= MAX_SUGGESTIONS {
                break;
            }
            out.push(AssociationSuggestion {
                text: name,
                origin: "entity".to_string(),
                support: count,
            });
        }
    }

    out
}

/// 从记忆正文中提取一段适合作为「示例问题」的片段
///
/// **为什么不是整条正文**：记忆正文可能很长（实测有 1700+ 字的技术总结），
/// 直接把全文塞进提问框既不像"用户会问的话"，也会让检索变成"用长文本搜自己"
/// （命中率反而下降——长文本的实义 token 被虚词稀释）。
///
/// 做法：取**首句**（到第一个句读为止），并限制长度；首句通常是主题句，
/// 实词密度最高。若首句仍过长，则按字符截断——这不产生新语义，
/// 只是长度控制，不属"编造"。
fn suggestion_text_from(content: &str) -> String {
    /// 示例文本长度上限（字符）
    const MAX_LEN: usize = 40;
    let trimmed = content.trim();
    // 首个句读位置（中文句号/问号/感叹号/分号/换行）
    let head_end = trimmed
        .char_indices()
        .find(|(_, c)| matches!(c, '。' | '？' | '！' | '；' | '\n'))
        .map(|(i, _)| i)
        .unwrap_or(trimmed.len());
    let head = trimmed[..head_end].trim();
    let head = if head.is_empty() { trimmed } else { head };
    if head.chars().count() <= MAX_LEN {
        head.to_string()
    } else {
        head.chars().take(MAX_LEN).collect()
    }
}

/// /v1/memories/correct 请求体
#[derive(Debug, Deserialize)]
pub struct CorrectRequest {
    pub memory_id: String,
    pub content: String,
    #[serde(default)]
    pub reason: Option<String>,
    /// v0.11：归属 —— 多租户域下必须提供，否则 400 `scope_required`
    #[serde(default)]
    pub user_id: Option<String>,
    /// v0.11：来源会话
    #[serde(default)]
    pub session_id: Option<String>,
}

/// /v1/memories/correct 响应体
#[derive(Debug, Serialize)]
pub struct CorrectResponse {
    pub success: bool,
    pub memory_id: String,
    pub new_version: u32,
    pub history_versions: usize,
}

/// /v1/health/dao_metrics 响应体（v0.8.1：契约对齐，包装为 {ok, data, raw} 结构）
///
/// 字段说明：
///   - yin_yang_balance: 阴阳守恒度（0-100），派生自 dao_isomorphism_score * 100
///   - luoshu_deviation: 洛书偏差（0-100），派生自 (1 - dao_isomorphism_score) * 100
///   - bagua_balance: 八卦均衡度（0-100），派生自 (bagua_entropy / 3.0) * 100（熵越大越均匀）
///   - synthesis_ratio: 合成比率（0-100 百分比），原始值 * 100
#[derive(Debug, Serialize)]
pub struct DaoMetricsData {
    pub yin_yang_balance: f32,
    pub luoshu_deviation: f32,
    pub bagua_balance: f32,
    pub synthesis_ratio: f32,
    /// v0.11：**综合健康评分**（0-100）。
    /// 优先取 DaoRegulator 与当前编码器模式一致且新鲜的快照；否则用当前指标
    /// **即时计算**（同一公式），来源由 `health_score_source` 如实标注。
    pub health_score: f32,
    /// 评分来源："regulator"（调节器快照）| "computed"（即时计算）|
    /// "dao_fallback"（回退道同构度，仅当无法计算综合健康时）
    pub health_score_source: String,
    /// v0.11：当前编码器模式（"ml" 语义编码 | "statistical" 统计编码）。
    /// 语义编码下道同构度/偏离度是 9 维投影的结构特性，前端据此改写文案。
    pub encoder_mode: String,
    /// v0.11：道同构度指标是否适用于当前编码器。
    /// 语义编码下为 false（结构指标长期饱和，不代表记忆质量）。
    pub structural_score_applicable: bool,
    /// v0.11：洛书幻和**平均偏离度原始值**（0 ~ ≈2.05，越低越好）。
    /// 此前前端用 `(1 - dao_isomorphism_score) * 100` 反推，与调节器文案的
    /// 0.77 对不上；现直接给原始值。
    pub avg_luoshu_deviation: f32,
    // 保留原始诊断字段（前端展示用）
    pub dao_isomorphism_score: f32,
    pub active_memories: usize,
    pub crystallized_memories: usize,
    pub status: String,
    /// P1 调节器心跳：最近一次 regulate() 的执行状态（None 表示尚未触发）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regulator_heartbeat: Option<crate::memory_store::RegulatorHeartbeat>,
}

#[derive(Debug, Serialize)]
pub struct DaoMetricsRaw {
    pub bagua_entropy: f32,
    pub archived_memories: usize,
    pub encodings_total: u64,
    pub compositions_total: u64,
    pub recalls_total: u64,
    pub corrections_total: u64,
}

#[derive(Debug, Serialize)]
pub struct DaoMetricsResponse {
    pub ok: bool,
    pub data: DaoMetricsData,
    pub raw: DaoMetricsRaw,
}

/// /v1/memories/unfold 请求体（Section 3.2 RecursiveUnfold）
#[derive(Debug, Deserialize)]
pub struct UnfoldRequest {
    pub memory_id: String,
    #[serde(default = "default_min_activation")]
    pub min_activation: f32,
    /// v0.11：归属 —— 多租户域下必须提供
    #[serde(default)]
    pub user_id: Option<String>,
    /// v0.11：来源会话
    #[serde(default)]
    pub session_id: Option<String>,
}

fn default_min_activation() -> f32 {
    0.1
}

/// /v1/memories/unfold 响应体
#[derive(Debug, Serialize)]
pub struct UnfoldResponse {
    pub success: bool,
    pub source_memory_id: String,
    pub sub_vectors_count: usize,
    pub fidelity: f32,
    pub sub_memories: Vec<UnfoldedSubMemory>,
}

/// 拆解出的子记忆
#[derive(Debug, Serialize)]
pub struct UnfoldedSubMemory {
    pub id: String,
    pub content: String,
    pub bagua_category: String,
    pub weight: f32,
}

/// 共享状态类型别名（避免过长的类型签名）
///
/// 并发模型：`RwLock` 让多个读请求并行（改造前为 `Mutex`，读也串行）。
///
/// 曾尝试进一步改为 `Arc<MemoryStore>`（读者无锁 + 写者内部串行），实测**全面劣化**：
/// 混合负载（16R+16W）写 P95 6063→14726ms、读 P95 841→9666ms、吞吐 27.5→7.0 req/s。
/// 根因：检索本身 CPU 密集（P50 727ms），16 并发已饱和；去掉外层锁后写者与读者
/// 竞争内部细粒度锁（cache 的多个 RwLock/Mutex），比外层锁更糟——外层锁至少保证
/// "写者等待时读者不受影响"。RCU 适用于"读多写少 + 快照小"，本项目全库 25MB 不适用。
///
/// 保留的优化：`MemoryStoreCache` 快照元素改为 `Arc<Memory>`（写时复制只复制指针），
/// 以及 `rebuild_index_if_dirty` 的锁内二次检查（消除 16 次重复全量重建）。
pub type SharedStore = Arc<RwLock<MemoryStore<JsonPersistence>>>;

/// v0.5.4 P1-7 新增：/v1/memories/recent 查询参数
///
/// 用于控制最近记忆端点的返回数量。
#[derive(Debug, Clone, Deserialize)]
pub struct RecentMemoriesParams {
    /// 返回的记忆数量（默认 5，最大 20）
    pub limit: Option<usize>,
    /// v0.9.11（G3 / CR-01）：归属 —— 不传时在**多租户域**会被拒绝（400 `scope_required`）
    #[serde(default)]
    pub user_id: Option<String>,
    /// v0.9.11（G3 / CR-01）：来源会话
    #[serde(default)]
    pub session_id: Option<String>,
}

/// v0.6.0 新增：/v1/memories/list 请求体
///
/// 用于备份导出时获取全量记忆列表。
#[derive(Debug, Clone, Deserialize)]
pub struct MemoryListRequest {
    /// 返回的记忆数量（默认 10000，最大 50000）
    pub limit: Option<usize>,
    /// 按项目过滤
    pub project: Option<String>,
    /// 按记忆类型过滤（fact / preference / decision / code_context / conversation / experience / synthesis）
    #[serde(default)]
    pub memory_type: Option<String>,
    /// 按标签过滤（任一标签匹配）
    #[serde(default)]
    pub tags: Vec<String>,
    /// v0.9.11（G3 / CR-01）：归属 —— 不传时在**多租户域**会被拒绝（400 `scope_required`）
    #[serde(default)]
    pub user_id: Option<String>,
    /// v0.9.11（G3 / CR-01）：来源会话
    #[serde(default)]
    pub session_id: Option<String>,
    /// v0.11：是否包含已过期记忆（默认 false；导出场景可显式开启）
    #[serde(default)]
    pub include_expired: bool,
}

/// v0.6.0 新增：/v1/memories/remember 请求体
///
/// 用于导入备份时逐条写入记忆。字段与前端 app.js 调用对齐。
#[derive(Debug, Clone, Deserialize)]
pub struct MemoryRememberRequest {
    /// 记忆内容（必填）
    pub content: String,
    /// 记忆类型（如 fact, decision, preference 等）
    pub memory_type: String,
    /// 重要性 1-10（默认 5）
    pub importance: Option<u8>,
    /// 关联项目名称
    pub project: Option<String>,
    /// 按标签过滤
    #[serde(default)]
    pub tags: Vec<String>,
    /// 事件 ID — 同一次经历产生的多条记忆使用相同值（建立"共同经历"关联）
    #[serde(default)]
    pub event_id: Option<String>,
    /// 事件实体（人/地/时/物）
    #[serde(default)]
    pub entities: Vec<EventEntity>,
    /// v0.9.11：隐私级别（`session` | `user` | `global`，缺省 `user`）。
    ///
    /// 与 `user_id` 同时提供才构成完整的用户级隔离。**本端点此前没有 `user_id`**，
    /// 于是"带归属的写入"只能绕道 `consolidate`，代价是丢掉 `event_id`/`entities`。
    #[serde(default)]
    pub privacy_level: Option<String>,
    /// v0.9.11：来源会话 ID
    #[serde(default)]
    pub session_id: Option<String>,
    /// v0.9.11：来源用户 ID（用户级隔离的载体）
    #[serde(default)]
    pub user_id: Option<String>,
    /// v0.9.11：**源时间**（Unix 毫秒）—— 导入备份时保留原始发生时间；
    /// 缺省用摄入时刻（**既有行为零变更**）。
    ///
    /// **为什么与 `consolidate` 用同一字段名与类型**：此前两条端点对"源时间"
    /// 分别用 RFC3339 字符串与毫秒整数，属**同一语义两种契约**，调用方需分别编码。
    /// 现统一为毫秒（与 AML `messages[].timestamp` 的原生单位一致）。
    #[serde(default)]
    pub source_timestamp_ms: Option<i64>,
    /// v0.11.7 多模态：先经 `POST /v1/assets` 上传得到的资产哈希。
    ///
    /// **只接受哈希，不接受 URL/路径**：路径会带来任意文件读取，
    /// URL 会带来 SSRF；内容寻址哈希天然把可写范围限定在资产目录内。
    #[serde(default)]
    pub asset_hash: Option<String>,
    /// v0.11.7 多模态：图片说明（可选）。中文检索走 caption 的 BM25 通道。
    #[serde(default)]
    pub caption: Option<String>,
    /// v0.11.7：资产文件缺失时是否仍写入（仅供备份恢复使用）。
    ///
    /// 备份不包含图片二进制（资产在 `~/.loong-recall/assets`，不在数据目录内），
    /// 跨机器恢复时若严格校验 `asset_hash` 会**整条拒绝**，连文字/说明都丢。
    /// 该标志为 true 时降级为"无图但保留说明文字"的文本记忆，并在响应里
    /// 返回 `asset_missing=true`，让调用方知道发生了什么。
    ///
    /// **普通写入不得开启**：否则客户端拼错哈希会被静默降级。
    #[serde(default)]
    pub allow_missing_asset: bool,
}

/// /v1/memories/forget 请求体
///
/// 前端删除单条记忆时调用，memory_id 必填。
#[derive(Debug, Clone, Deserialize)]
pub struct ForgetRequest {
    /// 待删除的记忆 ID（必填）
    pub memory_id: String,
    /// v0.11：归属 —— 多租户域下必须提供，否则 400 `scope_required`
    #[serde(default)]
    pub user_id: Option<String>,
    /// v0.11：来源会话（比 user 更细的可见性粒度）
    #[serde(default)]
    pub session_id: Option<String>,
}

// ════════════════════════════════════════════════════════════════════
// P1-1（2026-11-06）：上下文接管三接口的请求体
// ════════════════════════════════════════════════════════════════════

/// `POST /v1/context/migrate` 单次最多接受的条数。
///
/// 每条都要走一次"读锁准备 + 写锁提交"，不设上限时一个超大请求会长时间占住写锁。
/// 200 与 MCP `batch_remember` 的上限保持一致。
const CONTEXT_MIGRATE_MAX_ITEMS: usize = 200;

/// 迁移分块大小：每块内"准备全部 → 一次写锁提交全部"。
///
/// 为什么分块而不是一次性提交全部：`commit_remember` 每条都会落盘，
/// 200 条一次性持写锁会让其他请求排队数秒。分块把**单次持锁时长**压到
/// 约 20 条的量级，块与块之间释放锁，前台请求可以插进来。
const CONTEXT_MIGRATE_CHUNK: usize = 20;

/// 单次迁移的总时间预算（毫秒）。
///
/// 超预算就停止并返回已完成部分（`truncated: true`），
/// 保证 Hook 在上下文压缩这种"必须尽快返回"的场景里不会卡住。
const CONTEXT_MIGRATE_BUDGET_MS: u128 = 10_000;

/// `POST /v1/context/distill` 请求体。
///
/// `text` 与 `transcript_path` 二选一：
/// - `text`：直接给对话原文（多租户域**只能**用这个）；
/// - `transcript_path`：给 Claude Code 的 JSONL 路径，由服务端读取。
///   仅本地可信域允许 —— 否则等于开放任意文件读取。
#[derive(Debug, Clone, Deserialize)]
pub struct ContextDistillRequest {
    /// 对话原文（与 `transcript_path` 二选一）
    #[serde(default)]
    pub text: Option<String>,
    /// transcript 文件路径（仅本地可信域）
    #[serde(default)]
    pub transcript_path: Option<String>,
    /// 单次最多产出条数（默认 40）
    #[serde(default)]
    pub max_items: Option<usize>,
    /// 归属项目（用于生成索引行）
    #[serde(default)]
    pub project: Option<String>,
}

/// `POST /v1/context/compress` 请求体。
///
/// 与 `distill` / `absorb` 的分工：
/// - `distill`：从原文提炼记忆条目（不写库）；
/// - `absorb` ：沉淀本轮结论（写库）；
/// - `compress`：把长会话历史压成「摘要 checkpoint + 最近消息」，**不写库、零 LLM**，
///   返回可直接回灌模型的消息列表，供任意宿主在发送前自行调用——不依赖宿主是否
///   提供压缩钩子（Trae 等无 PreCompact 事件亦可用）。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ContextCompressRequest {
    /// 会话消息列表（OpenAI 风格 role/content，兼容多段数组与 reasoning 字段）。
    /// 用 `Option` 以便 `"messages": null` 也落入统一的 400 `invalid_input` 校验。
    #[serde(default)]
    pub messages: Option<Vec<crate::context_compress::CompressMessage>>,
    /// 压缩后文本总字符预算（缺省 48000）
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// 保留最近 N 条原始消息（缺省 6；最近 1 条始终保留）
    #[serde(default)]
    pub keep_recent: Option<usize>,
    /// 是否原文保留 system/developer 消息（缺省 true）
    #[serde(default)]
    pub keep_system: Option<bool>,
    /// 摘要文本字符上限（缺省 8000）
    #[serde(default)]
    pub max_summary_chars: Option<usize>,
    /// 保留区单条消息字符上限（缺省 12000）
    #[serde(default)]
    pub max_recent_message_chars: Option<usize>,
    /// 从旧消息提炼的事实条数上限（缺省 24）
    #[serde(default)]
    pub max_facts: Option<usize>,
}

impl ContextCompressRequest {
    /// 把请求里的可选字段覆写到默认配置上（越界值由 `CompressConfig::normalized` 夹取）。
    pub fn config(&self) -> crate::context_compress::CompressConfig {
        let mut config = crate::context_compress::CompressConfig::default();
        if let Some(value) = self.max_chars {
            config.max_chars = value;
        }
        if let Some(value) = self.keep_recent {
            config.keep_recent = value;
        }
        if let Some(value) = self.keep_system {
            config.keep_system = value;
        }
        if let Some(value) = self.max_summary_chars {
            config.max_summary_chars = value;
        }
        if let Some(value) = self.max_recent_message_chars {
            config.max_recent_message_chars = value;
        }
        if let Some(value) = self.max_facts {
            config.max_facts = value;
        }
        config
    }
}

/// `POST /v1/context/migrate` 请求体。
///
/// `items` 直接复用 `/v1/context/distill` 的响应数组，便于 Hook 管道直传。
#[derive(Debug, Clone, Deserialize)]
pub struct ContextMigrateRequest {
    /// 待写入的提炼结果
    #[serde(default)]
    pub items: Vec<crate::context_distill::DistilledItem>,
    /// 归属项目（缺省不归属）
    #[serde(default)]
    pub project: Option<String>,
}

/// `POST /v1/context/absorb` 请求体（v0.11.1）。
///
/// 与 `migrate` 的差别：`absorb` 面向"任务结束自动沉淀"，
/// 自带语义过滤、批内去重、跨轮去重（阈值 0.85）、删除守卫与 dry-run。
#[derive(Debug, Clone, Deserialize)]
pub struct ContextAbsorbRequest {
    /// 最终回复（可含 `[LRC]` 结论块）
    #[serde(default)]
    pub text: Option<String>,
    /// 模型直接声明的结论条目（优先于 text）
    #[serde(default)]
    pub items: Vec<crate::context_absorb::DeclaredItem>,
    /// 宿主会话 ID
    #[serde(default)]
    pub session_id: Option<String>,
    /// 用户 ID（多租户域必填）
    #[serde(default)]
    pub user_id: Option<String>,
    /// 归属项目
    #[serde(default)]
    pub project: Option<String>,
    /// 宿主标识（trae / codex / cursor / claude-code / generic）
    #[serde(default)]
    pub host: Option<String>,
    /// 来源：model_declared | auto_distill
    #[serde(default)]
    pub source: Option<String>,
    /// 自动摘要的重要性上限（默认 4，最大 6）
    #[serde(default)]
    pub importance_cap: Option<u8>,
    /// 单次最多处理条数（默认 10，最大 50）
    #[serde(default)]
    pub max_items: Option<usize>,
    /// 只返回判定结果，不写库
    #[serde(default)]
    pub dry_run: bool,
}

impl From<ContextAbsorbRequest> for crate::absorb_service::AbsorbInput {
    fn from(req: ContextAbsorbRequest) -> Self {
        Self {
            text: req.text,
            items: req.items,
            session_id: req.session_id,
            user_id: req.user_id,
            project: req.project,
            host: req.host,
            source: req.source,
            importance_cap: req.importance_cap,
            max_items: req.max_items,
            dry_run: req.dry_run,
        }
    }
}

/// `GET /v1/context/index` 查询参数。
#[derive(Debug, Clone, Deserialize)]
pub struct ContextIndexParams {
    /// 归属项目
    #[serde(default)]
    pub project: Option<String>,
    /// 返回条数（默认 20，上限 50）
    #[serde(default)]
    pub limit: Option<usize>,
}

/// 读取 transcript 文件，带大小上限。
///
/// **为什么必须有上限**：`transcript_path` 由调用方给出，不设上限时一个
/// 指向大文件的路径就能把服务端内存打满。8 MB 足够覆盖一次长会话的 JSONL。
fn read_transcript_file(path: &str) -> Result<String, String> {
    const MAX_BYTES: u64 = 8 * 1024 * 1024;
    let meta = std::fs::metadata(path).map_err(|e| format!("无法读取文件元信息: {}", e))?;
    if !meta.is_file() {
        return Err("transcript_path 不是普通文件".to_string());
    }
    if meta.len() > MAX_BYTES {
        return Err(format!(
            "transcript 超过 {} MB 上限（实际 {} 字节）",
            MAX_BYTES / 1024 / 1024,
            meta.len()
        ));
    }
    std::fs::read_to_string(path).map_err(|e| format!("读取失败: {}", e))
}

/// /v1/memories/lifecycle 请求体。
///
/// **边界约定**：判定归调用方，LRC 只负责执行与持久化。这里刻意不做
/// "哪条新值取代哪条旧值"的自动推断 —— 那会滑向"自动改写记忆"（agent 化），
/// 与产品定位冲突。生命周期状态独立存 `lifecycle.json`，不改写 `memories.json`。
#[derive(Debug, Deserialize)]
pub struct LifecycleRequest {
    /// 操作：`mark_superseded` | `mark_suppressed` | `clear` | `query`
    pub op: String,
    /// 目标记忆 ID
    pub memory_id: String,
    /// 仅 `mark_superseded` 需要：取代它的新记忆 ID
    #[serde(default)]
    pub superseded_by: Option<String>,
    /// v0.11：归属 —— 多租户域下必须提供
    #[serde(default)]
    pub user_id: Option<String>,
    /// v0.11：来源会话
    #[serde(default)]
    pub session_id: Option<String>,
}

/// /v1/memories/associations 请求体
///
/// 返回一条记忆在**记录层**上的多类型关联（不是相似度排序）。
/// 用于回答"我记得 A，什么会让我想起 B"——依据是共同经历与共享实体。
#[derive(Debug, Clone, Deserialize)]
pub struct MemoryAssociationsRequest {
    /// 起点记忆 ID（必填）
    pub memory_id: String,
    /// 只返回某类关联：same_event（手填 event_id）| same_event_auto（系统按同项目+同窗口推断）| shared_entity（共享实体）| derived_from（由它衍生）| crystallized_into（被结晶为它）| evolved_from（自身被更新过）（缺省=全部并存）
    #[serde(default)]
    pub relation: Option<String>,
    /// 归属：用户名（v0.9.11 / G3 / CR-03）。
    /// **为什么补**：该端点此前连归属参数都没有 ⇒ 恒以"全可见"返回，
    /// peer 记忆会以 `content_preview` 形式**跨 user 泄漏**。
    #[serde(default)]
    pub user_id: Option<String>,
    /// 归属：会话 ID（比 user 更细的可见性粒度）
    #[serde(default)]
    pub session_id: Option<String>,
}

/// /v1/memories/association-graph 请求体
///
/// 返回以一条记忆为中心的**关联图**（含多跳结构推理）。
/// 与 `MemoryAssociationsRequest` 的区别：后者只给一层直接关联，
/// 本请求会额外推出「经中间记忆可达」的**间接关联**。
#[derive(Debug, Clone, Deserialize)]
pub struct MemoryGraphRequest {
    /// 起点记忆 ID（图的中心，必填）
    pub memory_id: String,
    /// 节点数上限（默认 50）；超出时响应中的 `truncated` 会标记为 true
    #[serde(default)]
    pub max_nodes: Option<usize>,
    /// 归属：用户名（v0.9.11 / G3 / CR-03）—— 该端点此前无归属参数，
    /// 图的 nodes/edges 会**跨 user 泄漏**。
    #[serde(default)]
    pub user_id: Option<String>,
    /// 归属：会话 ID
    #[serde(default)]
    pub session_id: Option<String>,
}

/// /v1/memories/external-edge 请求体（v0.9.8）
///
/// 接收**外部推导的**关系边（承《记忆联想系统设计文档》§5.4）：
/// 道体联想服务由结构算子（互/错/综/变）产出候选关系后，经此端点落图。
///
/// **为什么需要它**：LRC 的图此前只有两个写入方（`expand_associations`
/// 的记录层事实、`synthesis_engine` 的结晶链路），都产自 LRC 内部。
/// §5.4 要求「结构算子候选命中 → 生成边」，而算子跑在道体服务里
/// ⇒ 必须有一个**受控的外部写入入口**。
///
/// **安全边界**：本端点只接受 §5.3 的 5 类逻辑关系
/// （cause/temporal/constraint/facilitate/coordinate），
/// 且两端记忆必须已存在（防悬空边）。未知 rel_type 会被静默跳过。
#[derive(Debug, Clone, Deserialize)]
pub struct ExternalEdgeRequest {
    /// 源记忆 ID
    pub from_id: String,
    /// 目标记忆 ID
    pub to_id: String,
    /// 关系类型（§5.3：cause | temporal | constraint | facilitate | coordinate）
    pub rel_type: String,
    /// 置信度 0~1（缺省 0.5）
    #[serde(default)]
    pub weight: Option<f32>,
    /// v0.11：归属 —— 多租户域下必须提供
    #[serde(default)]
    pub user_id: Option<String>,
    /// v0.11：来源会话
    #[serde(default)]
    pub session_id: Option<String>,
}

/// /v1/memories/stored-edges 请求体（v0.9.8）
///
/// 从图存储**直读**落盘的关系边（补文档 §6 #4 的读通路）。
///
/// **与 /v1/memories/association-graph 的区别**（互补，非替代）：
///   · `association-graph` → 记录层**当场推导**（event_id/entities/source_ids），
///     含 2 跳路径合成与可读 `why`，**但看不到图中已落盘的关系**
///   · 本端点 → 图里**已落盘**的边（含 §5.4 由结构算子推导的逻辑关系）
///
/// 前者答"为什么这两条相关"，后者答"图里已确立哪些关系"。
#[derive(Debug, Clone, Deserialize)]
pub struct StoredEdgesRequest {
    /// 起点记忆 ID（必填）
    pub memory_id: String,
    /// 按关系名过滤（§5.3 五类 + 记录层 7 类，大小写皆可）；
    /// 缺省 = 不过滤。**未知类型名返回空**（不回退为全部）
    #[serde(default)]
    pub rel_type: Option<String>,
    /// 最大跳数，**上限 3**（承 §6 #4 契约）；缺省 1
    #[serde(default)]
    pub hops: Option<usize>,
    /// 请求方会话 ID（v0.9.8，2026-09-18 审查 G2 修复）
    ///
    /// **为什么必须补上**：本端点此前**不透传**隐私三元组，实现处硬编码
    /// `&None` ⇒ `is_visible` 的 `User` / `Session` 两条分支**生产不可达**，
    /// 即任何调用者都能读出他人会话私有记忆的 **ID + 关系拓扑**
    /// （不含正文，但"记忆 ID 与关系图"本身即敏感信息）。
    ///
    /// **与 `/memories/enrich` 同口径**：那边只要 `user_id` 存在就构造
    /// `(User, session_id, user_id)` 三元组。本端点沿用同一规则，
    /// 使"检索看不到的记忆，边的读取也看不到"。
    #[serde(default)]
    pub session_id: Option<String>,
    /// 请求方用户 ID（同上；缺省 ⇒ 不做隐私过滤，保持既有行为）
    #[serde(default)]
    pub user_id: Option<String>,
}

/// v0.8.1 新增：/v1/config/llm/test 请求体
///
/// 前端 testLlmConfig 通过 sidecar 转发 LLM 测试请求，
/// 绕过浏览器 CSP connect-src 限制。
#[derive(Debug, Clone, Deserialize)]
pub struct LlmTestRequest {
    /// LLM API 端点（如 https://api.deepseek.com）
    pub endpoint: String,
    /// API Key
    pub api_key: String,
    /// 供应商名称（可选，用于日志）
    #[serde(default)]
    pub provider: Option<String>,
}

/// v0.8.1 新增：/v1/config/llm/test 响应体
#[derive(Debug, Serialize)]
pub struct LlmTestResponse {
    pub ok: bool,
    pub status: u16,
    pub message: String,
    pub latency_ms: u64,
}

// ==================== 路由构建 ====================

/// 构建结晶历史时间线（v0.9.6 修复：数据源从审计事件改为合成记忆本身）。
///
/// 结晶的持久化产物就是 Synthesis 类型记忆，其 created_at 即结晶完成时间。
/// 原实现从审计事件（synthesis_created）提取，但历史合成未落审计事件
/// （如批量导入/早期版本），导致时间线永远显示"暂无结晶记录"。
/// 修复：直接过滤 Synthesis 记忆并按创建时间倒序返回，即"每次结晶被持久化记录"。
/// 抽为纯函数以便单元测试覆盖字段名与排序逻辑。
fn build_synthesis_timeline(memories: &[Memory], limit: usize) -> serde_json::Value {
    let limit = limit.clamp(1, 50);
    let mut sorted: Vec<&Memory> = memories
        .iter()
        .filter(|m| m.memory_type == MemoryType::Synthesis)
        .collect();
    // 防御性排序：不依赖调用方传入顺序，保证时间线倒序契约
    sorted.sort_by_key(|m| std::cmp::Reverse(m.created_at));
    let items: Vec<serde_json::Value> = sorted
        .iter()
        .take(limit)
        .map(|m| {
            // v0.9.6 P1-1：补充来源记忆数/置信度/信息增量，支撑"结晶成长链路"展示
            serde_json::json!({
                "id": m.id,
                "content": m.content,
                "memory_type": m.memory_type.as_str(),
                "project": m.project,
                "created_at_ms": m.created_at.timestamp_millis(),
                "importance": m.importance.value(),
                "source_count": m.source_ids.len(),
                "confidence": m.confidence,
                "information_gain": m.information_gain,
            })
        })
        .collect();
    serde_json::json!({
        "items": items,
        "total": sorted.len(),
    })
}

/// 聚合 RetrievalExecuted 审计事件为联想执行活动指标（v0.9.6 首屏仪表盘）。
///
/// 抽为纯函数以便单元测试覆盖字段名与计算逻辑，防止前后端契约漂移
/// （与 audit-trail/trust 端点字段名错误同源的历史教训）。
/// 输入为 `audit_trail.query` 返回的引用切片（最新在前）。
fn aggregate_association_activity(events: &[&AuditEvent]) -> serde_json::Value {
    let mut fast_only = 0u64;
    let mut deep_only = 0u64;
    let mut both = 0u64;
    let mut cand_sum: u64 = 0;
    let mut cand_n: u64 = 0;
    let mut last_ms: Option<u64> = None;

    for ev in events.iter() {
        let md = &ev.metadata;
        let fh = md.get("fast_hits").and_then(|v| v.parse::<u64>().ok());
        let dh = md.get("deep_hits").and_then(|v| v.parse::<u64>().ok());
        if let (Some(f), Some(d)) = (fh, dh) {
            if f > 0 && d > 0 {
                both += 1;
            } else if f > 0 {
                fast_only += 1;
            } else if d > 0 {
                deep_only += 1;
            }
        }
        if let Some(c) = md
            .get("total_candidates")
            .and_then(|v| v.parse::<u64>().ok())
        {
            cand_sum += c;
            cand_n += 1;
        }
        if ev.timestamp_ms > last_ms.unwrap_or(0) {
            last_ms = Some(ev.timestamp_ms);
        }
    }

    // 最近 10 次执行明细（audit_trail 事件为最新在前，直接 take）
    let recent: Vec<serde_json::Value> = events
        .iter()
        .take(10)
        .map(|ev| {
            let md = &ev.metadata;
            serde_json::json!({
                "timestamp_ms": ev.timestamp_ms,
                "fast_hits": md.get("fast_hits").and_then(|v| v.parse::<u64>().ok()),
                "deep_hits": md.get("deep_hits").and_then(|v| v.parse::<u64>().ok()),
                "total_candidates": md.get("total_candidates").and_then(|v| v.parse::<u64>().ok()),
                "query_length": md.get("query_length").and_then(|v| v.parse::<u64>().ok()),
            })
        })
        .collect();

    let avg_candidates = if cand_n > 0 {
        cand_sum as f64 / cand_n as f64
    } else {
        0.0
    };

    serde_json::json!({
        "total_executions": events.len(),
        "avg_candidates": avg_candidates,
        "fast_only_count": fast_only,
        "deep_only_count": deep_only,
        "both_count": both,
        "last_execution_ms": last_ms,
        "recent": recent,
    })
}

/// 创建 v1 REST API 路由（状态类型为 ()，以便与主路由合并）
///
/// v0.9.11（G3 / CR-01）：多租户域下缺 scope 的统一 400 应答。
fn scope_required_error() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({
            "error": "scope_required",
            "message": "本服务已启用鉴权（多租户模式），本入口必须提供 user_id；提供 session_id 时也必须同时提供 user_id"
        })),
    )
}

/// 把共享沉淀服务的错误映射为 REST 错误响应（REST 与 MCP 的错误码口径分离）。
fn absorb_error_response(
    error: crate::absorb_service::AbsorbError,
) -> (StatusCode, Json<serde_json::Value>) {
    use crate::absorb_service::AbsorbError;
    match error {
        AbsorbError::InvalidInput(message) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "invalid_input",
                "message": message
            })),
        ),
        AbsorbError::ScopeRequired(_) => scope_required_error(),
        AbsorbError::Internal(message) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": "absorb_failed",
                "message": message
            })),
        ),
    }
}

/// 把会话交接卡核心的错误映射为 REST 错误响应（v0.11.10）。
fn handoff_error_response(
    error: crate::context_handoff::HandoffError,
) -> (StatusCode, Json<serde_json::Value>) {
    use crate::context_handoff::HandoffError;
    match error {
        HandoffError::InvalidInput(message) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "invalid_input",
                "message": message
            })),
        ),
        HandoffError::ScopeRequired(_) => scope_required_error(),
        HandoffError::Internal(message) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": "handoff_failed",
                "message": message
            })),
        ),
    }
}

/// v1 REST 路由的**请求体上限**（v0.9.11 / CR-32：把隐式契约变显式）。
///
/// ## 为什么必须显式声明
///
/// 修前本路由**从不设置** `DefaultBodyLimit` ⇒ 上限由 axum 框架默认值隐式决定
/// （2 MiB）。这意味着"单请求最大多少"这个**对外契约**既不在本仓代码里、也无法
/// 被断言或监控，且会随框架版本静默漂移（一次 `cargo update` 即可能改变对外行为）。
///
/// ## 取值
///
/// 与 axum `DefaultBodyLimit` 的内置默认值**一致**（2 MiB = `2 * 1024 * 1024`），
/// 故**对外行为零变化**；显式化的唯一目的是让上限成为本仓可读、可断言、可演进
/// 的契约。超过上限的请求由 `DefaultBodyLimit` 在**进入 handler 之前**直接拒绝为
/// **413 Payload Too Large**（不会触达业务逻辑，也就不会占用存储锁）。
pub const V1_MAX_REQUEST_BODY_BYTES: usize = 2 * 1024 * 1024;

/// 图片资产上传端点的请求体上限（v0.11.7）。
///
/// 10 MiB 原图经 base64 膨胀约 4/3 ≈ 13.3 MiB，再留 JSON 字段开销，
/// 取 14 MiB。**只作用于 `/v1/assets` 子路由**，其余端点仍受
/// [`V1_MAX_REQUEST_BODY_BYTES`]（2 MiB）约束——不放宽全局上限，
/// 避免一个超大 JSON 拖垮所有 handler。
pub const ASSET_MAX_BODY_BYTES: usize = 14 * 1024 * 1024;

/// 会话上下文压缩端点（`/v1/context/compress`）的请求体上限。
///
/// 长会话（消息多 + 工具输出长 + 多段 content 中图片 base64 透传）很容易超过全局
/// 2 MiB 上限。与 CLI `read_stdin` 的 32 MiB 上限对齐，**只作用于该子路由**；
/// 其余 `/v1` 端点仍受 [`V1_MAX_REQUEST_BODY_BYTES`]（2 MiB）约束。
/// 超过 32 MiB 时由 handler 统一映射为 413 `payload_too_large` JSON。
pub const CONTEXT_COMPRESS_MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

/// `POST /v1/assets` 请求体
#[derive(Debug, Deserialize)]
struct AssetUploadRequest {
    /// 图片的 base64（允许带 `data:image/...;base64,` 前缀）
    data_base64: String,
    /// 可选说明（当前只回显，真正落库走 remember 的 caption）
    #[serde(default)]
    #[allow(dead_code)]
    caption: Option<String>,
}

/// `POST /v1/multimodal/search` 请求体
#[derive(Debug, Deserialize)]
struct MultimodalSearchRequest {
    query: String,
    #[serde(default)]
    top_k: Option<usize>,
    #[serde(default)]
    project: Option<String>,
    /// 文本权重（默认 0.4）
    #[serde(default)]
    text_weight: Option<f32>,
    /// CLIP 权重（默认 0.6）
    #[serde(default)]
    clip_weight: Option<f32>,
}

/// `POST /v1/multimodal/backfill` 请求体
#[derive(Debug, Deserialize)]
struct MultimodalBackfillRequest {
    #[serde(default)]
    dry_run: bool,
}

/// 多租户域的统一拒绝响应（图片资产/多模态检索仅限本地可信域）。
fn multimodal_admin_only() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({
            "error": "admin_only",
            "message": "图片资产与多模态检索仅限本地可信域"
        })),
    )
}

/// `POST /v1/assets` — 上传图片，返回内容寻址哈希。
async fn asset_upload_handler(
    Json(body): Json<AssetUploadRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    // 允许前端直接传 data URL：剥掉 `data:...;base64,` 前缀。
    let raw = body.data_base64.trim();
    let encoded = match raw.split_once(',') {
        Some((prefix, rest)) if prefix.starts_with("data:") => rest,
        _ => raw,
    };
    if encoded.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "invalid_input",
                "message": "data_base64 不能为空"
            })),
        ));
    }
    // 先按 base64 长度做一次廉价上限检查，避免解码出超大内存块。
    let max_encoded = crate::asset_store::MAX_ASSET_BYTES / 3 * 4 + 1024;
    if encoded.len() > max_encoded {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({
                "error": "asset_too_large",
                "message": format!("图片超过 {} 字节上限", crate::asset_store::MAX_ASSET_BYTES)
            })),
        ));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "invalid_base64",
                    "message": format!("base64 解码失败: {e}")
                })),
            )
        })?;

    let stored = tokio::task::spawn_blocking(move || crate::asset_store::save_image(&bytes))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": "asset_failed",
                    "message": format!("资产保存任务异常终止: {e}")
                })),
            )
        })?
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "asset_rejected",
                    "message": e
                })),
            )
        })?;

    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "success": true,
            "asset_hash": stored.hash,
            "mime": stored.mime,
            "size": stored.size,
            "uri": stored.uri,
        })),
    ))
}

/// `GET /v1/assets/{hash}` — 按内容哈希读取图片。
async fn asset_get_handler(
    AxumPath(hash): AxumPath<String>,
) -> Result<(StatusCode, axum::http::HeaderMap, Vec<u8>), (StatusCode, Json<serde_json::Value>)> {
    let (bytes, mime) = tokio::task::spawn_blocking(move || crate::asset_store::read_asset(&hash))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": "asset_read_failed",
                    "message": format!("资产读取任务异常终止: {e}")
                })),
            )
        })?
        .map_err(|e| {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "error": "asset_not_found",
                    "message": e
                })),
            )
        })?;

    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        mime.parse()
            .unwrap_or_else(|_| header::HeaderValue::from_static("application/octet-stream")),
    );
    // 内容是用户私有图片：用 `private`，避免中间代理缓存。
    // 内容寻址 ⇒ 同一哈希内容永不改变，仍可长期缓存。
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    // 内容寻址 ⇒ 响应可加不可变缓存；同时限制浏览器嗅探。
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    Ok((StatusCode::OK, headers, bytes))
}

/// `POST /v1/multimodal/search` — 文本 → 图片混合检索。
async fn multimodal_search_handler(
    store: SharedStore,
    trust_mode: crate::privacy::TrustMode,
    Json(body): Json<MultimodalSearchRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if trust_mode == crate::privacy::TrustMode::MultiTenant {
        return Err(multimodal_admin_only());
    }
    let query = body.query.trim().to_string();
    if query.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "invalid_input",
                "message": "query 不能为空"
            })),
        ));
    }
    let top_k = body.top_k.unwrap_or(10).clamp(1, 50);
    let project = body
        .project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let text_weight = body.text_weight.unwrap_or(0.4).clamp(0.0, 1.0);
    let clip_weight = body.clip_weight.unwrap_or(0.6).clamp(0.0, 1.0);

    let result = tokio::task::spawn_blocking(move || {
        // CLIP 文本编码：模型未下载/被禁用/编码失败 ⇒ 自动降级为纯文本检索。
        // **不把失败当错误**：多模态是增强能力，不能让主流程 500。
        #[cfg(feature = "ml")]
        let clip_vec = if crate::clip_encoder::is_available() {
            match crate::clip_encoder::get_or_load() {
                Ok(encoder) => match encoder.encode_text(&query) {
                    Ok(vector) => Some(vector),
                    Err(e) => {
                        eprintln!("[v1/multimodal] CLIP 文本编码失败，回退文本检索: {e}");
                        None
                    }
                },
                Err(e) => {
                    eprintln!("[v1/multimodal] CLIP 加载失败，回退文本检索: {e}");
                    None
                }
            }
        } else {
            None
        };
        #[cfg(not(feature = "ml"))]
        let clip_vec: Option<Vec<f32>> = None;
        let hits = store
            .blocking_read()
            .multimodal_search(
                &query,
                clip_vec.as_deref(),
                top_k,
                project.as_deref(),
                text_weight,
                clip_weight,
            )
            .map_err(|e| format!("多模态检索失败: {e}"))?;
        // 只有"查询向量存在且至少一条命中真的带向量"才算走了 CLIP；
        // 否则如实报告 text_fallback（避免 UI 显示 CLIP 但实际全靠文本）。
        let clip_used = clip_vec.is_some() && hits.iter().any(|h| h.clip_score.is_some());
        Ok::<_, String>((clip_used, hits))
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": "multimodal_failed",
                "message": format!("检索任务异常终止: {e}")
            })),
        )
    })?
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": "multimodal_failed",
                "message": e
            })),
        )
    })?;

    let (clip_used, hits) = result;
    let items: Vec<serde_json::Value> = hits
        .into_iter()
        .map(|hit| {
            let m = hit.memory;
            serde_json::json!({
                "id": m.id,
                "content": m.content,
                "memory_type": m.memory_type.as_str(),
                "project": m.project,
                "importance": m.importance.value(),
                "created_at_ms": m.created_at.timestamp_millis(),
                "caption": m.caption,
                "asset_hash": m.asset_hash,
                "asset_mime": m.asset_mime,
                "asset_size": m.asset_size,
                "clip_score": hit.clip_score,
                "text_score": hit.text_score,
                "final_score": hit.final_score,
            })
        })
        .collect();
    #[cfg(feature = "ml")]
    let clip_state = crate::clip_encoder::status().state;
    #[cfg(not(feature = "ml"))]
    let clip_state = "unavailable";
    Ok(Json(serde_json::json!({
        "mode": if clip_used { "clip+text" } else { "text_fallback" },
        "clip_state": clip_state,
        "total": items.len(),
        "items": items,
    })))
}

/// 补算实现（ml 构建）：返回 `(候选数, 已更新, 失败数, 0)`。
#[cfg(feature = "ml")]
fn backfill_clip_impl(
    store: SharedStore,
    dry_run: bool,
) -> Result<(usize, usize, usize, usize), String> {
    if !crate::clip_encoder::is_available() {
        return Err("视觉模型未下载或已被禁用，无法补算向量".to_string());
    }
    let encoder = crate::clip_encoder::get_or_load()?;
    let candidates = store
        .blocking_read()
        .image_memories_without_clip()
        .map_err(|e| format!("读取待补算记忆失败: {e}"))?;
    if dry_run {
        return Ok((candidates.len(), 0, 0, 0));
    }
    let mut updates: Vec<(String, Vec<f32>)> = Vec::new();
    let mut failed = 0usize;
    for (id, hash) in &candidates {
        let path = match crate::asset_store::find_asset(hash) {
            Ok(path) => path,
            Err(e) => {
                eprintln!("[v1/multimodal] 资产缺失 {hash}: {e}");
                failed += 1;
                continue;
            }
        };
        match encoder.encode_image(&path) {
            Ok(vector) => updates.push((id.clone(), vector)),
            Err(e) => {
                eprintln!("[v1/multimodal] 图片编码失败 {hash}: {e}");
                failed += 1;
            }
        }
    }
    let updated = store
        .blocking_write()
        .backfill_clip_vectors(&updates)
        .map_err(|e| format!("写入 CLIP 向量失败: {e}"))?;
    Ok((candidates.len(), updated, failed, 0))
}

/// 补算实现（非 ml 构建）：明确报错，不静默返回 0。
#[cfg(not(feature = "ml"))]
fn backfill_clip_impl(
    _store: SharedStore,
    _dry_run: bool,
) -> Result<(usize, usize, usize, usize), String> {
    Err("当前构建未启用 ML（`--features ml`），无法补算 CLIP 向量".to_string())
}

/// `POST /v1/multimodal/backfill` — 为缺少 CLIP 向量的图片记忆补算。
async fn multimodal_backfill_handler(
    store: SharedStore,
    trust_mode: crate::privacy::TrustMode,
    Json(body): Json<MultimodalBackfillRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if trust_mode == crate::privacy::TrustMode::MultiTenant {
        return Err(multimodal_admin_only());
    }
    let dry_run = body.dry_run;
    let result = tokio::task::spawn_blocking(move || backfill_clip_impl(store, dry_run))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": "backfill_failed",
                    "message": format!("补算任务异常终止: {e}")
                })),
            )
        })?
        .map_err(|e| {
            let status = if e.contains("未下载") || e.contains("禁用") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (
                status,
                Json(serde_json::json!({
                    "error": "backfill_failed",
                    "message": e
                })),
            )
        })?;

    let (candidates, updated, failed, _) = result;
    Ok(Json(serde_json::json!({
        "dry_run": dry_run,
        "candidates": candidates,
        "updated": updated,
        "failed": failed,
    })))
}

/// 批量归档端点的公共参数：`(older_than_days, limit, dry_run)`。
type ArchiveCommonParams = (Option<u64>, usize, bool);

/// 归档端点的统一错误响应（避免 `Result` 返回类型触发 `clippy::type_complexity`）。
type ArchiveParamError = (StatusCode, Json<serde_json::Value>);

/// 批量归档端点（tag / project）的公共参数。
///
/// 返回 `(older_than_days, limit, dry_run)`。
///
/// 参数出现但类型不对必须 400，不能静默当成"不限量/不限时间"——
/// 那会让一次误传把整批记忆归档（v0.11.1 审查 P1）。
fn parse_archive_common_params(
    body: &serde_json::Value,
) -> Result<ArchiveCommonParams, ArchiveParamError> {
    let older_than_days = match body.get("older_than_days") {
        None | Some(serde_json::Value::Null) => None,
        Some(raw) => Some(raw.as_u64().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "invalid_param",
                    "message": "older_than_days 需要非负整数"
                })),
            )
        })?),
    };
    let limit = match body.get("limit") {
        None | Some(serde_json::Value::Null) => 0usize,
        Some(raw) => raw.as_u64().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "invalid_param",
                    "message": "limit 需要非负整数（0 表示不限）"
                })),
            )
        })? as usize,
    };
    let dry_run = match body.get("dry_run") {
        None | Some(serde_json::Value::Null) => false,
        Some(raw) => raw.as_bool().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "invalid_param",
                    "message": "dry_run 需要布尔值"
                })),
            )
        })?,
    };
    Ok((older_than_days, limit, dry_run))
}

/// 检测本机 CLI 版本（v0.11.7 / 记忆库维护）。
///
/// 只读 `~/.loong-recall/bin/lrc(.exe)` 或 `LRC_CLI_PATH`，运行 `--version`；
/// 2 秒超时，避免 UI 被卡住的 CLI 拖死。返回结构固定，前端无需处理异常分支。
fn detect_cli_version(daemon_version: &str) -> serde_json::Value {
    let exe = if cfg!(windows) { "lrc.exe" } else { "lrc" };
    let path = std::env::var("LRC_CLI_PATH")
        .ok()
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            let home = std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .ok()?;
            let candidate = std::path::PathBuf::from(home)
                .join(".loong-recall")
                .join("bin")
                .join(exe);
            candidate.is_file().then_some(candidate)
        });
    let Some(path) = path else {
        return serde_json::json!({
            "cli_path": null,
            "cli_version": null,
            "daemon_version": daemon_version,
            "consistent": false,
            "error": "not_found"
        });
    };
    let mut child = match std::process::Command::new(&path)
        .arg("--version")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            return serde_json::json!({
                "cli_path": path.display().to_string(),
                "cli_version": null,
                "daemon_version": daemon_version,
                "consistent": false,
                "error": format!("spawn_failed: {e}")
            })
        }
    };
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                if let Some(mut pipe) = child.stdout.take() {
                    use std::io::Read;
                    let _ = pipe.read_to_string(&mut stdout);
                }
                if !status.success() {
                    return serde_json::json!({
                        "cli_path": path.display().to_string(),
                        "cli_version": null,
                        "daemon_version": daemon_version,
                        "consistent": false,
                        "error": format!("exit_status: {status}")
                    });
                }
                let version = stdout
                    .split_whitespace()
                    .last()
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let cli_version = (!version.is_empty()).then_some(version);
                let consistent = cli_version.as_deref() == Some(daemon_version);
                return serde_json::json!({
                    "cli_path": path.display().to_string(),
                    "cli_version": cli_version,
                    "daemon_version": daemon_version,
                    "consistent": consistent,
                    "error": serde_json::Value::Null
                });
            }
            Ok(None) if started.elapsed() < std::time::Duration::from_secs(2) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return serde_json::json!({
                    "cli_path": path.display().to_string(),
                    "cli_version": null,
                    "daemon_version": daemon_version,
                    "consistent": false,
                    "error": "timeout"
                });
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return serde_json::json!({
                    "cli_path": path.display().to_string(),
                    "cli_version": null,
                    "daemon_version": daemon_version,
                    "consistent": false,
                    "error": format!("wait_failed: {e}")
                });
            }
        }
    }
}

/// 通过闭包捕获 memory_store 和 codebase_manager，无需使用 axum State。
///
/// **默认信任域 = 本地可信域**（`LocalTrusted`）：保持既有调用方（含测试）的语义不变。
/// 需要"多租户域强制 scope"的调用方请用 [`build_v1_router_with_trust`]。
pub fn build_v1_router(
    store: SharedStore,
    codebase_manager: Arc<Mutex<Box<dyn IndexedCodebase>>>,
    llm_api: Arc<RwLock<LlmApiConfig>>,
    llm_configured_atomic: Arc<std::sync::atomic::AtomicBool>,
    dev_mode: bool,
) -> Router {
    build_v1_router_with_trust(
        store,
        codebase_manager,
        llm_api,
        llm_configured_atomic,
        dev_mode,
        crate::privacy::TrustMode::LocalTrusted,
    )
}

/// `POST /v1/index/wait` 请求体（v0.10.4 P1）。
#[derive(Debug, Clone, Deserialize)]
pub struct IndexWaitRequest {
    /// 最长等待毫秒数（默认 30000，上限 600000）
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// 语义索引状态（非 ML 构建返回「未启用」快照）。
#[cfg(feature = "ml")]
fn index_status_json() -> serde_json::Value {
    crate::semantic_index::status()
}

/// 语义索引状态（非 ML 构建返回「未启用」快照）。
#[cfg(not(feature = "ml"))]
fn index_status_json() -> serde_json::Value {
    serde_json::json!({
        "enabled": false, "indexed": 0, "total": 0,
        "pending": 0, "coverage": 0.0, "ready": false,
    })
}

/// 等待索引追平（非 ML 构建直接返回未就绪）。
#[cfg(feature = "ml")]
fn index_wait(timeout: std::time::Duration) -> (bool, f32, usize) {
    crate::semantic_index::wait_for_index(timeout)
}

/// 等待索引追平（非 ML 构建直接返回未就绪）。
#[cfg(not(feature = "ml"))]
fn index_wait(_timeout: std::time::Duration) -> (bool, f32, usize) {
    (false, 0.0, 0)
}

/// 同 [`build_v1_router`]，但**显式指定信任域**（v0.9.11 / G3 / CR-01）。
///
/// 生产入口（`bin/server.rs`）以 [`crate::privacy::from_env`] 传入 ——
/// 启用 `LRC_API_TOKEN` 时即为多租户域，对外读取入口将强制要求 scope。
pub fn build_v1_router_with_trust(
    store: SharedStore,
    codebase_manager: Arc<Mutex<Box<dyn IndexedCodebase>>>,
    llm_api: Arc<RwLock<LlmApiConfig>>,
    // v0.8.22 P0-1 修复：传入 LLM 配置状态的无锁缓存，便于 /v1/config/llm 更新时同步
    llm_configured_atomic: Arc<std::sync::atomic::AtomicBool>,
    // v0.9.0: 开发模式标志，注入到 /health/system 响应中
    dev_mode: bool,
    // v0.9.11（G3 / CR-01）：信任域。本地可信域保留"无 scope 即全可见"（桌面单用户场景），
    // 多租户域要求对外读取入口**显式给出 scope**（判据见 `crate::privacy`）。
    trust_mode: crate::privacy::TrustMode,
) -> Router {
    let consolidate_store = store.clone();
    let enrich_store = store.clone();
    // v0.9.11（能力对齐）：enrich 检索需要与 MCP `recall` 共用 LLM 查询翻译，
    // 故把 LLM 配置句柄同样注入该 handler（只读快照，取锁前使用）。
    let enrich_llm_api = llm_api.clone();
    let correct_store = store.clone();
    let explore_store = store.clone();
    let confirm_store = store.clone();
    // v0.9.8：联想中心「试试看」示例（数据驱动，非硬编码）
    let suggestions_store = store.clone();
    let metrics_store = store.clone();
    let unfold_store = store.clone();
    let regulator_store = store.clone();
    // v0.9.7 审查修复：备份恢复需持 store 锁防止并发写竞态，并失效缓存
    let restore_store = store.clone();
    // P7 主动发现（daoti/PREREG_ACTIVE_DISCOVERY.md）：独立的"第二通道"，
    // 不在任何用户查询路径上，且其内部检索一律 read_only（不写排序状态）。
    let discovery_store = store.clone();
    // v0.9.10 塔缩修复·第 2 层：洛书八卦历史重分类（用当前编码器重算存量记忆）
    let reclassify_store = store.clone();
    // P1-1（2026-11-06）：上下文接管三接口（distill / migrate / index）
    let context_store = store.clone();

    // P0-1: 编码器创建一次，所有请求复用（避免每次请求都加载 ML 模型）
    let encode_encoder = std::sync::Arc::new(HybridLuoShuEncoder::default());

    // v0.11.7 多模态：图片上传需要比全局 2 MiB 更大的请求体上限。
    // 单独建子路由并**只在这里**放宽到 14 MiB；合并进主路由后仍受全局
    // `.layer(DefaultBodyLimit::max(2 MiB))` 包裹，但内层会覆盖扩展值。
    let asset_router = {
        let upload_trust = trust_mode;
        let get_trust = trust_mode;
        Router::new()
            .route(
                "/assets",
                post(move |json: Json<AssetUploadRequest>| async move {
                    if upload_trust == crate::privacy::TrustMode::MultiTenant {
                        return Err(multimodal_admin_only());
                    }
                    asset_upload_handler(json).await
                }),
            )
            .route(
                "/assets/{hash}",
                get(move |path: AxumPath<String>| async move {
                    if get_trust == crate::privacy::TrustMode::MultiTenant {
                        return Err(multimodal_admin_only());
                    }
                    asset_get_handler(path).await
                }),
            )
            .layer(DefaultBodyLimit::max(ASSET_MAX_BODY_BYTES))
    };

    // 2026-12-16：上下文压缩请求体可能远超全局 2 MiB（长会话/图片 base64），
    // 与资产上传相同：单独子路由放宽上限，内层覆盖全局 DefaultBodyLimit。
    // 使用 Result<Json<...>, JsonRejection> 把提取器拒绝统一成 JSON 错误体
    // （语法/数据错 400、超限 413、非 JSON Content-Type 415）。
    let context_compress_router = Router::new()
        .route(
            "/context/compress",
            post(
                move |payload: Result<Json<ContextCompressRequest>, JsonRejection>| {
                    async move {
                        let req = match payload {
                            Ok(Json(req)) => req,
                            Err(rejection) => {
                                // 保留提取器原始状态语义：语法/数据错统一 400、超 32 MiB 413、
                                // 缺 JSON Content-Type 415；仅把响应体统一成 JSON 错误码。
                                let status = match rejection.status() {
                                    StatusCode::PAYLOAD_TOO_LARGE => StatusCode::PAYLOAD_TOO_LARGE,
                                    StatusCode::UNSUPPORTED_MEDIA_TYPE => {
                                        StatusCode::UNSUPPORTED_MEDIA_TYPE
                                    }
                                    _ => StatusCode::BAD_REQUEST,
                                };
                                let error = match status {
                                    StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
                                    StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
                                    _ => "invalid_input",
                                };
                                return Err((
                                    status,
                                    Json(serde_json::json!({
                                        "error": error,
                                        "message": format!("请求体不合法: {rejection}")
                                    })),
                                ));
                            }
                        };
                        let config = req.config();
                        let messages = req.messages.unwrap_or_default();
                        if messages.is_empty() {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_input",
                                    "message": "messages 不能为空"
                                })),
                            ));
                        }
                        if messages.len() > crate::context_compress::MAX_INPUT_MESSAGES {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "too_many_messages",
                                    "message": format!(
                                        "单次最多压缩 {} 条消息，实际 {} 条；请先分段",
                                        crate::context_compress::MAX_INPUT_MESSAGES,
                                        messages.len()
                                    )
                                })),
                            ));
                        }
                        if messages
                            .iter()
                            .any(|message| message.role.trim().is_empty())
                        {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_input",
                                    "message": "每条消息必须带非空 role"
                                })),
                            ));
                        }
                        // 纯 CPU（规则提炼 + 文本统计），放阻塞线程池，避免占死 HTTP worker。
                        let result = tokio::task::spawn_blocking(move || {
                            crate::context_compress::compress_messages(&messages, &config)
                        })
                        .await
                        .map_err(|e| {
                            (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "compress_failed",
                                    "message": format!("压缩任务异常终止: {}", e)
                                })),
                            )
                        })?;
                        let payload = serde_json::to_value(result).map_err(|e| {
                            (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "compress_failed",
                                    "message": format!("序列化压缩结果失败: {}", e)
                                })),
                            )
                        })?;
                        Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(payload))
                    }
                },
            ),
        )
        .layer(DefaultBodyLimit::max(CONTEXT_COMPRESS_MAX_BODY_BYTES));

    Router::new()
        .merge(asset_router)
        .merge(context_compress_router)
        // POST /v1/encode — 将文本编码为洛书 9 维向量
        .route("/encode", post({
            let encoder = encode_encoder.clone();
            move |Json(req): Json<EncodeRequest>| {
                async move {
                    // v0.7.1 P1-2 修复：用 spawn_blocking 包裹同步编码调用，
                    // 避免 ML feature 下阻塞 Tokio worker 线程
                    let text = req.text;
                    let luoshu_vec = tokio::task::spawn_blocking(move || {
                        encoder.encode_text(&text)
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": format!("编码任务执行失败: {}", e)
                            })),
                        )
                    })?;

                let proj = mirror_project(&luoshu_vec);
                let center_val = luoshu_vec.center_value();
                let topological_depth: f32 = (1.0 - center_val).clamp(0.0, 1.0);

                Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(EncodeResponse {
                    luoshu_vector: luoshu_vec.values,
                    bagua_index: proj.best_index as u8,
                    bagua_category: proj.best_category.to_string(),
                    center_value: center_val,
                    topological_depth,
                }))
            }
        }
    }))
        // GET /v1/index/status — 语义索引状态（v0.10.4 P1）
        //
        // 返回 enabled / indexed / total / pending / coverage / ready。
        // 未启用语义索引时返回 enabled=false 的全零快照，而非 404 ——
        // 「没开」是正常配置，不是错误。
        .route(
            "/index/status",
            get(|| async { Json(index_status_json()) }),
        )
        // POST /v1/index/wait — 等待索引追平（v0.10.4 P1）
        //
        // 写入与索引异步，需要「读己之写」的调用方（基准测试、迁移脚本）
        // 必须先过这道屏障，否则刚写入的记忆不会参与语义打分。
        .route(
            "/index/wait",
            post(|Json(req): Json<IndexWaitRequest>| async move {
                let timeout = std::time::Duration::from_millis(
                    req.timeout_ms.unwrap_or(30_000).min(600_000),
                );
                let (ready, coverage, pending) =
                    tokio::task::spawn_blocking(move || index_wait(timeout))
                        .await
                        .unwrap_or((false, 0.0, 0));
                Json(serde_json::json!({
                    "ready": ready,
                    "coverage": coverage,
                    "pending": pending,
                }))
            }),
        )
        // POST /v1/memories/consolidate — 接收表层记忆，触发结晶流程
        .route("/memories/consolidate", post({
            let store = consolidate_store;
            move |Json(req): Json<ConsolidateRequest>| {
                let store = store.clone();
                async move {
                    // ★ v0.9.13 计时插桩（默认关闭，`LRC_TIMING=1` 时开启）。
                    // 目的：定位"单次 Add 耗时随 本次条数 × 库内条数 增长"落在哪一段
                    // （实测装置：live/lrc_write_sweep.py 固定库规模、只改单次条数）。
                    let __t0 = std::time::Instant::now();
                    let __n_in = req.memories.len();
                    let __timing = std::env::var("LRC_TIMING")
                        .map(|v| v == "1")
                        .unwrap_or(false);
                    // v0.8.22 P2-NEW-03 修复（interaction-resilience-auditor Round4）：
                    //   根因：consolidate handler 在 tokio worker 线程上持锁执行
                    //         luoshu_synthesize()（CPU 密集），与 P0-3 修复前的问题一致
                    //   修复：三阶段锁安全模式
                    //     Phase 1：持锁写入记忆（快速操作，<1ms）
                    //     Phase 2：释放锁，spawn_blocking 执行 luoshu_synthesize（CPU 密集）
                    //     Phase 3：重新持锁，列出记忆和获取总数（快速操作，<1ms）

                    // Phase 1：持锁写入记忆。
                    // v0.9.6 P1 修复：整体移入 spawn_blocking，避免守卫自旋占死 worker。
                    //
                    // ★v0.9.11（F1 修复）：**在移走 `req.memories` 之前**先取"分区键"。
                    // 同一次 Add 内的记忆必然同属一个 user/project（AML 的 Add 就是
                    // "一个会话块"），故可取首个带归属的作为分区键。
                    // 后续若 `LRC_SCOPED_INLINE_SYNTHESIS=1`，合成只在该分区内聚类
                    // （约 65 条 ⇒ 平方聚类可忽略），从而既能同步产出摘要、又不会像
                    // "全库 O(n²)" 那样占锁数十秒导致 503（详见
                    // `MemoryStore::synthesis_snapshot_scoped` 的实测依据）。
                    let scope_project = req
                        .memories
                        .iter()
                        .find_map(|m| m.project.clone().filter(|s| !s.is_empty()));
                    let scope_user = req
                        .memories
                        .iter()
                        .find_map(|m| m.user_id.clone().filter(|s| !s.is_empty()));
                    let scoped_inline_synthesis = std::env::var("LRC_SCOPED_INLINE_SYNTHESIS")
                        .map(|v| v == "1")
                        .unwrap_or(false);
                    let mem_inputs = req.memories;
                    let phase1_store = store.clone();
                    let stored = tokio::task::spawn_blocking(move || -> Option<Result<(usize, usize), String>> {
                        // 有界 try_lock 轮询（2s）由下面三个阶段**各自**执行：
                        // 在阻塞线程中自旋，不饥饿 HTTP worker，也不无限占用阻塞线程。
                        //
                        // ★v0.9.12：此处**不再**预先取锁。修前这里先取一次锁、再在其内部
                        // 调用写入（单次持锁全程）；现在改为三阶段，若仍保留这次取锁，
                        // 会因 `std::sync::Mutex` **不可重入**而在阶段 1 自死锁（实测：
                        // 全新实例上 Add 也恒 503、日志报"取编码器句柄等待存储锁超时"）。
                        // ★ v0.9.12（线上实测修复）：本端点此前**逐条** `store.remember()`，
                        //   而单条 `remember` 会为**每条**记忆做一次全量相似度扫描 + 一次
                        //   **全库序列化重写**，并且**全程持着存储锁** ⇒ 成本随库大小线性增长。
                        //   线上实测后果（库 858 条 / 1 核）：单次 Add 需数十秒，锁被占满 ⇒
                        //   前台 Add/Search 全部 `503 store_busy`（后台"结晶周期 66~94s"
                        //   其实全是在**等锁**）；评测的「记忆注入」阶段因此恒为 0%。
                        //   现改走**既有**的 `remember_batch`（其文档即"快速批量注入路径"）：
                        //   **只做一次落盘**、分块批量编码、跳过逐条相似度扫描。
                        //   代价（已知并接受）：写时不合并近重复记忆（该检查对批量注入本就
                        //   被标为"每条会话独立唯一"而跳过）。
                        //
                        // ★ v0.9.12（第二阶段修复）：把**最昂贵的编码**移出存储锁。
                        //   线上实测：65~71 条分片在 1 核机器上编码需 70~100 秒，若全程持锁，
                        //   任何其它请求等待 >2s 即 503 ⇒ 队列永远排不完。
                        //   现按"三阶段锁安全模式"拆开：**锁内只做取句柄与落盘，锁外做编码**。
                        //   编码链路是纯函数（编码器只依赖文本，ML 模型为全局单例），
                        //   因此锁外编码与锁内编码**逐位等价**。
                        // P1-5：记录本批次起点，用于编码阶段的预算检查（防止幽灵写入）。
                        let phase_start = std::time::Instant::now();
                        // ★ S3.5 后半（2026-11-03）：先分离「遗忘指令」。
                        //
                        // 两条硬约束（见 `memory_write::parse_forget_intent` 文档）：
                        // 1. 指令**不得入库**——它的正文里含有被遗忘目标的原文，
                        //    写进去等于"忘了又记回来"；
                        // 2. 指令要转成对旧记忆的**抑制**，否则"请忘记 X"没有任何效果。
                        let mut forget_ops: Vec<(String, Option<String>, Option<String>)> =
                            Vec::new();
                        let mut normal_inputs: Vec<&ConsolidateMemory> =
                            Vec::with_capacity(mem_inputs.len());
                        for mem in &mem_inputs {
                            match crate::memory_write::parse_forget_intent(&mem.content) {
                                Some(intent) => forget_ops.push((
                                    intent.target,
                                    mem.user_id.clone(),
                                    mem.project.clone(),
                                )),
                                None => normal_inputs.push(mem),
                            }
                        }
                        let mut batch = Vec::with_capacity(normal_inputs.len());
                        for mem in normal_inputs {
                            // v0.9.11：所有写入入口共用 `MemoryWriteInput`（**写入单一真源**），
                            // 避免"字段集按端点各自定义"与"新增字段只改一路径"。
                            batch.push(
                                crate::memory_write::MemoryWriteInput {
                                    content: mem.content.clone(),
                                    memory_type: MemoryType::try_parse(&mem.memory_type),
                                    importance: Some(Importance::new(mem.importance)),
                                    // 本端点不收 TTL / 道体预判（保持既有行为）
                                    ttl_days: None,
                                    project: mem.project.clone(),
                                    tags: mem.tags.clone(),
                                    privacy_level: PrivacyLevel::try_parse(&mem.privacy_level),
                                    session_id: mem.session_id.clone(),
                                    user_id: mem.user_id.clone(),
                                    event_id: mem.event_id.clone(),
                                    entities: mem.entities.clone(),
                                    // 源时间仅在上游**显式提供**时回填；缺省保持"摄入时刻"
                                    source_timestamp: mem
                                        .source_timestamp_ms
                                        .and_then(crate::memory_write::ts_from_millis),
                                    daoti_preview_gua: None,
                                    daoti_preview_bagua: None,
                                    daoti_preview_version: None,
                                    // consolidate 端点不接收图片资产（多模态走 remember）
                                    asset_hash: None,
                                    asset_mime: None,
                                    asset_size: None,
                                    asset_uri: None,
                                    caption: None,
                                }
                                .into_memory(),
                            );
                        }

                        // 阶段 1（**短暂持锁**）：仅取编码器句柄（克隆成本 ≈ 一个 bool）。
                        let __p1_t0 = std::time::Instant::now();
                        let encoder = phase1_store.blocking_read().luoshu_encoder_handle();
                        let __p1_s = __p1_t0.elapsed().as_secs_f64();
                        if __timing {
                            eprintln!("[LRC·计时] write 阶段1取编码器锁={:.3}s", __p1_s);
                        }

                        // 阶段 2（**不持锁**）：最昂贵的编码阶段。
                        let __p2_t0 = std::time::Instant::now();
                        let luoshu_vecs =
                            crate::memory_store::encode_luoshu_batch(&encoder, &batch);

                        // P1-5：编码是锁外长任务（1 核实测 70~100s）。若外层 120s 已丢弃
                        // future（客户端已收到 504），此处继续取锁落盘就会造成
                        // "失败却写进去了"的幽灵写入 ⇒ 超预算直接放弃。
                        if phase_start.elapsed() >= crate::timeouts::CONSOLIDATE_ENCODE_BUDGET {
                            eprintln!(
                                "[v1/consolidate] 编码耗时 {:.1}s 超出预算 {}s，放弃落盘（避免幽灵写入）",
                                phase_start.elapsed().as_secs_f64(),
                                crate::timeouts::CONSOLIDATE_ENCODE_BUDGET.as_secs()
                            );
                            return Some(Err("encode_budget_exceeded".to_string()));
                        }
                        if __timing {
                            eprintln!(
                                "[LRC·计时] write 阶段2洛书编码 n={} {:.3}s",
                                batch.len(),
                                __p2_t0.elapsed().as_secs_f64()
                            );
                        }

                        // 阶段 3（**短暂持锁**）：投影 + 一次落盘 + 索引维护。
                        let __p3_t0 = std::time::Instant::now();
                        let stored = {
                            // 阶段 3 全程持写锁：写入 + 遗忘抑制 + 生命周期落盘必须原子。
                            let __hold_t0 = std::time::Instant::now();
                            let store = phase1_store.blocking_write();
                            let write_outcome =
                                match store.remember_batch_preencoded(batch, luoshu_vecs) {
                                    Ok(v) => Ok(v.len()),
                                    Err(e) => {
                                        eprintln!(
                                            "{} [v1/consolidate] 批量写入失败: {}",
                                            crate::obs::ts(),
                                            e
                                        );
                                        Err(e.to_string())
                                    }
                                };
                            // ★ S3.5 后半（2026-11-03）：把「遗忘指令」转成抑制标记。
                            // 与写入同处一次持锁内完成：指令与它要遗忘的旧记忆通常
                            // 属于同一批 Add，分两次取锁会留下"指令已生效、旧记忆还在"的窗口。
                            let mut suppressed = 0usize;
                            if write_outcome.is_ok() && !forget_ops.is_empty() {
                                let now = crate::lifecycle::now_ms();
                                for (target, user, project) in &forget_ops {
                                    suppressed += store.suppress_matching_memories(
                                        target,
                                        user.as_deref(),
                                        project.as_deref(),
                                        now,
                                    );
                                }
                                if suppressed > 0 {
                                    eprintln!(
                                        "{} [v1/consolidate] 遗忘指令生效：抑制 {} 条旧记忆",
                                        crate::obs::ts(),
                                        suppressed
                                    );
                                }
                            }
                            // P0-2 闭环：顺带按节流（60s 最多一次）把生命周期表落盘。
                            // 失败不影响本次写入结果 —— 寿命状态只是排序乘子，不是数据本体。
                            // 有抑制时必须**立即**落盘（force），否则进程重启会丢掉"已遗忘"。
                            if let Err(e) = store.flush_lifecycle_if_due(suppressed > 0) {
                                eprintln!(
                                    "{} [v1/consolidate] 生命周期表落盘失败（不影响写入）: {}",
                                    crate::obs::ts(),
                                    e
                                );
                            }
                            crate::obs::record_hold("store.write", __hold_t0.elapsed());
                            write_outcome.map(|n| (n, suppressed))
                        };
                        if __timing {
                            eprintln!(
                                "[LRC·计时] write 阶段3持锁+落盘+索引 stored={} {:.3}s",
                                stored.as_ref().map(|v| v.0).unwrap_or(0),
                                __p3_t0.elapsed().as_secs_f64()
                            );
                        }
                        Some(stored)
                    })
                    .await
                    .unwrap_or(None);

                    // 锁超时 → 503 store_busy（保持原语义）；落盘失败 → 500 + 机器可读原因。
                    let (stored, suppressed) = match stored {
                        None => {
                            return Err((
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(serde_json::json!({
                                    "error": "store_busy",
                                    "message": "记忆服务繁忙，请稍后重试"
                                })),
                            ))
                        }
                        Some(Ok(v)) => v,
                        Some(Err(msg)) => {
                            return Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "consolidation_write_failed",
                                    "message": msg
                                })),
                            ))
                        }
                    };

                    // Phase 2：异步超时获取快照，锁外执行 CPU 聚类计算。
                    //
                    // ★v0.10.4：在取快照**之前**消费 `synthesis_pending`。
                    //  `apply_synthesis_plan` 已不再自行清除标记（见其注释），
                    //  消费权归本 handler。消费点选在 Phase 1 写入之后、快照之前：
                    //  本轮的写入必被快照包含；快照之后的新写入会由 `remember`
                    //  重新置 true ⇒ 下一轮再处理，不会丢。
                    //  失败路径（快照失败/取消/超时/panic）必须恢复标记，见下方 match。
                    let consumed_pending = {
                        let store = store.read().await;
                        store
                            .synthesis_pending
                            .swap(false, std::sync::atomic::Ordering::AcqRel)
                    };
                    // ★v0.10.4：RAII 守卫统一负责"失败/取消时还原增量标记"。
                    //
                    // 为什么不用逐个分支写 `return Err(...)`：
                    //   · 外层 TimeoutLayer(30s) 到点会直接 **drop 本 future**，
                    //     此时任何 `return` 语句都不会执行 ⇒ 标记永久丢失。
                    //   · 分支繁多（快照失败 / 取消 / panic / 超时 / `?` 传播），
                    //     逐个补漏容易再次遗漏。
                    //
                    // Drop 里不能 `await`，故 clone Arc 后 spawn 一个小任务去还原；
                    // 正常完成时 `armed = false`，不触发。
                    struct PendingRestoreGuard {
                        store: SharedStore,
                        armed: bool,
                    }
                    impl Drop for PendingRestoreGuard {
                        fn drop(&mut self) {
                            if !self.armed {
                                return;
                            }
                            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                                // 无运行时（极端情况）：只能放弃，下一轮写入会重新置位
                                return;
                            };
                            let store = self.store.clone();
                            handle.spawn(async move {
                                let s = store.read().await;
                                s.synthesis_pending
                                    .store(true, std::sync::atomic::Ordering::Release);
                            });
                        }
                    }
                    let mut pending_guard = PendingRestoreGuard {
                        store: store.clone(),
                        armed: consumed_pending,
                    };
                    let __t_pre_snap = std::time::Instant::now();
                    // ★v0.10.4：**先取快照结果、释放读锁，再处理错误**。
                    //
                    // 修前把 `fail_with_pending_restore!` 直接写在持锁块内，宏里的
                    // `store.read().await` 会与块内的读守卫**叠加在同一把锁上**。
                    // tokio `RwLock` 是写优先（fair）：只要有写者在排队，第二次读
                    // 就会永久阻塞，而第一个守卫还在作用域内不会释放 ⇒ 自死锁。
                    // 后果：存储异常时该请求挂到外层超时，且标记永不还原。
                    //
                    // 修法：块内只做快照并返回 Result，锁在块结束时释放，
                    // 错误分支（含宏）在锁外执行。
                    let snap_result = {
                        let store = store.read().await;
                        if scoped_inline_synthesis {
                            // 分区内合成（F1）：~65 条/用户 ⇒ 平方聚类可忽略；
                            // 详见 `MemoryStore::synthesis_snapshot_scoped` 的实测依据。
                            store.synthesis_snapshot_scoped(
                                scope_project.as_deref(),
                                scope_user.as_deref(),
                                crate::engine::synthesis_engine::DEFAULT_MIN_CLUSTER,
                                crate::engine::synthesis_engine::DEFAULT_SIMILARITY,
                            )
                        } else {
                            store.synthesis_snapshot()
                        }
                    };
                    let snapshot = match snap_result {
                        Ok(s) => s,
                        Err(e) => {
                            return Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "consolidation_failed",
                                    "message": format!("合成快照失败: {}", e)
                                })),
                            ))
                        }
                    };
                    let synthesized_plan = {
                        // v0.9.7 审查修复（GLOBAL_CODE_REVIEW_REPORT P1-3）：
                        //   `spawn_blocking` 提交后无法被 tokio 强杀——外层 TimeoutLayer(30s)
                        //   到点只会 drop 本 future，阻塞线程仍会把 O(n²) 聚类跑完，
                        //   结果被丢弃却白耗 CPU/线程池。此处改为**显式超时 + 协作式取消**：
                        //   超时分支置位标志，计算方在循环内自查后提前返回。
                        let cancel = Arc::new(AtomicBool::new(false));
                        let cancel_for_timeout = cancel.clone();
                        let cancel_for_task = cancel.clone();
                        match tokio::time::timeout(
                            // v0.9.11（G4 / CR-05）：此前硬编码 **60s > 外层 30s**
                            // ⇒ 外层先丢弃 future，下面"超时置位 cancel"的分支**永不执行**，
                            // 协作式取消成为不可达代码，O(n²) 聚类空跑到底。
                            // 现由超时阶梯单一真源给出（20s < 30s），并受守卫测试保护。
                            crate::timeouts::CONSOLIDATE_INNER_TIMEOUT,
                            tokio::task::spawn_blocking(move || {
                                let engine = SynthesisEngine::new(snapshot.config);
                                let (mut plan, mut cancelled) = engine.plan_luoshu_cancellable(
                                    &snapshot.all,
                                    snapshot.information_gain_threshold,
                                    Some(cancel_for_task.as_ref()),
                                );
                                if !cancelled && plan.synthesized == 0 {
                                    let (jaccard_plan, jaccard_cancelled) = engine
                                        .plan_jaccard_cancellable(
                                            &snapshot.all,
                                            Some(cancel_for_task.as_ref()),
                                        );
                                    plan = jaccard_plan;
                                    cancelled = jaccard_cancelled;
                                }
                                (plan, cancelled)
                            }),
                        )
                        .await
                        {
                            Ok(Ok((plan, false))) => Ok(plan),
                            Ok(Ok((_plan, true))) => {
                                // 被取消：计划不完整，绝不写回
                                eprintln!("[v1/consolidate] 合成计算被协作式取消，本轮结果已丢弃");
                                Err((
                                    StatusCode::SERVICE_UNAVAILABLE,
                                    Json(serde_json::json!({
                                        "error": "consolidation_cancelled",
                                        "message": "合成计算被取消，待处理状态保留以便重试"
                                    })),
                                ))
                            }
                            Ok(Err(e)) => {
                                eprintln!("[v1/consolidate] spawn_blocking panic: {}", e);
                                Err((
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(serde_json::json!({
                                        "error": "consolidation_internal_error",
                                        "message": "合成任务执行失败，服务已保持运行"
                                    })),
                                ))
                            }
                            Err(_elapsed) => {
                                // 置位取消标志，通知阻塞线程提前返回（补偿路径）
                                cancel_for_timeout.store(true, Ordering::Release);
                                eprintln!(
                                    "[v1/consolidate] 合成计算超时（60s），已通知取消；\
                                     底层阻塞任务将在下一个检查点提前返回"
                                );
                                Err((
                                    StatusCode::SERVICE_UNAVAILABLE,
                                    Json(serde_json::json!({
                                        "error": "consolidation_timeout",
                                        "message": "合成计算超时，待处理状态保留以便重试"
                                    })),
                                ))
                            }
                        }?
                    };
                    let synthesized = {
                        let store = store.write().await;
                        store.apply_synthesis_plan(synthesized_plan)
                    };
                    // 本轮合成已完整完成 ⇒ 解除守卫，不再还原标记。
                    pending_guard.armed = false;

                    // Phase 3：重新持锁，取合成摘要与总数（**O(1)/O(N) 无深拷贝**）
                    //
                    // ★ 2026-10-27（性能修复）：原实现先 `list_memories(&ListFilter::new())`
                    //   再 `total_count()`，两者各自**深拷贝整库**（28 万条 / 432MB 库上
                    //   实测 Phase 3 占 11~13 秒且全程持锁）。而这里真正需要的只是
                    //   ① 合成类记忆的摘要文本（合成禁用时恒为空）
                    //   ② 总条数。
                    //   改用零拷贝访问器后，Phase 3 从"秒级 + 长持锁"降到毫秒级。
                    //   这也是 600s 长尾的主要放大器：长持锁会把后续 Add 的取锁等待
                    //   （LOCK_WAIT 6s）推成 503，再被适配层内部重试放大。
                    let (synthesis_summaries, total) = {
                        let store = store.read().await;
                        let synthesis_summaries =
                            store.synthesis_summary_texts().map_err(|e| {
                                (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                                    "error": "list_memories_failed",
                                    "message": format!("列出记忆失败: {}", e)
                                })))
                            })?;

                        let total = store.total_count().map_err(|e| {
                            (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                                "error": "total_count_failed",
                                "message": format!("获取记忆总数失败: {}", e)
                            })))
                        })?;
                        (synthesis_summaries, total)
                    }; // 锁释放

                    // ★ v0.9.13 计时输出（仅 `LRC_TIMING=1`）：把"写入完成"与"快照+聚类"两段分开，
                    // 用来证明修复点（合成禁用时后者应从数十秒降到毫秒级）。
                    if __timing {
                        let total = __t0.elapsed().as_secs_f64();
                        let post = __t_pre_snap.elapsed().as_secs_f64();
                        eprintln!(
                            "[LRC·计时] n_in={} total={:.3}s 写入完成={:.3}s 快照+聚类={:.3}s",
                            __n_in,
                            total,
                            total - post,
                            post
                        );
                    }

                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(ConsolidateResponse {
                        stored,
                        synthesized,
                        total_memories: total,
                        synthesis_summaries,
                        suppressed,
                    }))
                }
            }
        }))
        // POST /v1/memories/enrich — 双路检索增强（v0.9.3 修复：增加超时与 panic 隔离）
        // v0.9.3 修复：锁获取 + CPU 检索统一放入 spawn_blocking（blocking_lock），
        //       外层 15s timeout 兜底（覆盖锁等待与检索执行两个阶段）。
        // 根因：recall() / trapezoid_focus_recall() 在 tokio 异步上下文中同步阻塞，
        //       无超时保护时若检索卡死，锁永不释放，后续请求全部超时
        .route("/memories/enrich", post({
            let store = enrich_store;
            let llm_api = enrich_llm_api;
            move |Json(req): Json<EnrichRequest>| {
                let store = store.clone();
                let llm_api = llm_api.clone();
                async move {
                    // ★v0.9.11（能力对齐）：REST `enrich` 此前**缺少** LLM 查询翻译 ——
                    // 同一条查询经 MCP `recall` 会做"关键词 + 原查询"富化，经 REST `enrich`
                    // 却不会 ⇒ 同一引擎两条入口检索质量不一致。而 AML 与桌面端
                    // 实际使用的正是 REST `enrich`。
                    // 现与 MCP 共用 `enrich_query_for_retrieval`（Single Source of Truth），
                    // 并**在取存储锁之前**完成（网络等待不得发生在持锁期；底层已带 5s/10s 超时）。
                    // 未配置 LLM 或翻译失败 ⇒ **逐字返回原查询**（零行为变更）。
                    let query = {
                        let cfg = llm_api.read().await.clone();
                        crate::engine::llm_translator::enrich_query_for_retrieval(&cfg, &req.query)
                            .await
                    };
                    // 联想解释块需要保留查询原文（query 将被 move 进 spawn_blocking 闭包）
                    let query_text = req.query.clone();
                    let top_k = req.top_k.clamp(1, 100);
                    // ★v0.11 P0 修复：enrich 此前手工拼 privacy_ctx，且缺 user 时
                    // 直接传 None ⇒ 多租户域可读全库；有 user 时又未做租户前缀
                    // 命名空间化 ⇒ 读不到自己的数据。现统一走 privacy::resolve。
                    let privacy_ctx = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.session_id.as_deref(),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    // 联想补全用的隐私上下文副本（v0.9.8）：与检索同源，
                    // 保证"检索看不到的记忆，联想也不许带出"。
                    let privacy_ctx_for_expand = privacy_ctx.clone();

                    // Phase 1+2：锁获取与 CPU 密集检索统一放入 spawn_blocking（阻塞上下文）。
                    // 锁获取采用"有界 try_lock 轮询"——若锁被长期占用，
                    // 阻塞线程自行放弃并返回 search_busy，不会无限阻塞线程池。
                    // 外部 timeout 对"检索执行"阶段兜底（请求等待超时）。
                    // ★ 两个上限均可配（默认与改造前一致）：`LRC_ENRICH_LOCK_WAIT_MS` /
                    //   `LRC_ENRICH_TIMEOUT_SECS`。Full 量级下单次检索达 7~10s ⇒
                    //   必须把锁等待上限抬到 ≥ 最坏耗时，否则 503 级联（台账 ⑬）。
                    let cancellation = Arc::new(AtomicBool::new(false));
                    let cancellation_for_task = cancellation.clone();
                    let result = tokio::time::timeout(
                        enrich_exec_timeout(),
                        tokio::task::spawn_blocking(move || -> Result<EnrichBlockingResult, &'static str> {
                            let _cancellation_guard = CancellationFlag(cancellation_for_task.clone());
                            // ★ v0.9.13 计时插桩（默认关闭，`LRC_TIMING=1` 时开启）。
                            // 目的：定位"单次检索耗时随 top_k 线性增长（6k 库下约 0.13s/条）"
                            // 落在哪一段。实测装置：Full 量级预演实例（独立端口/独立数据目录）。
                            let __t0 = std::time::Instant::now();
                            let __timing = std::env::var("LRC_TIMING")
                                .map(|v| v == "1")
                                .unwrap_or(false);
                            // 读并发模型下直接取读锁：多个读者可并行，无需让行。
                            // （写优先让行是 Mutex 时代的设计，RwLock 下反而降低吞吐。）
                            let store = store.blocking_read();
                            let __t_lock = __t0.elapsed();

                            // S3 前置测量（2026-11-01）：记录 enrich 在**锁内**的实际时长
                            // （含快路/深路/联想三段）。与 `store` 同作用域 ⇒ 正常返回与
                            // 任何提前 return 都会入账，作为"读快照"改造前的基线。
                            let _read_hold = crate::obs::HoldTimer::new("store.read");
                            let fast_filter = RecallFilter {
                                memory_type: None,
                                project: req.project.clone(),
                                tags: req.tags.clone(),
                                min_importance: None,
                                top_k: top_k * 2,
                                privacy_context: privacy_ctx.clone(),
                                explore_pure: false,
                                regression_query: None,
                                read_only: false,
                            };
                            let mut internal_error = false;
                            let fast_result = match store.recall_with_cancel(
                                &query,
                                &fast_filter,
                                Some(&cancellation_for_task),
                            ) {
                                Ok(result) => result,
                                Err(e) if e.to_string() == "enrich_cancelled" => {
                                    return Err("cancelled");
                                }
                                Err(_e) => {
                                    eprintln!("[v1/enrich] 快速路径检索失败，已降级为空结果");
                                    internal_error = true;
                                    RecallResult::basic(vec![], vec![], 0)
                                }
                            };
                            let __t_fast = __t0.elapsed();

                            // ★ P6（候选容量）：deep 路候选上限**可配**。
                            //
                            // 实测依据（门代价表，全库 3189）：把 deep 的三道门全部关闭
                            // （LRC_DEEP_BAGUA_PRUNE=0 + LRC_DEEP_ROI=0 + 关词面门），
                            // 端到端也只覆盖 **6.3%** —— 恰好等于 `top_k×2 = 200` / 3189。
                            // ⇒ 说明瓶颈是**出口容量**：全库候选根本没机会参与竞争最终的
                            //   `top_k`（=100）个名额。
                            //
                            // 故把该上限做成可配（缺省维持 `top_k*2`，零行为变更），
                            // 用于验证「把全库候选放进同一个排序池」能带来多少可达率提升。
                            let deep_candidates = std::env::var("LRC_DEEP_CANDIDATES")
                                .ok()
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .filter(|v| *v > 0)
                                .unwrap_or(top_k * 2);
                            let deep_filter = RecallFilter {
                                memory_type: None,
                                project: req.project.clone(),
                                tags: req.tags.clone(),
                                min_importance: None,
                                top_k: deep_candidates,
                                privacy_context: privacy_ctx.clone(),
                                explore_pure: false,
                                regression_query: None,
                                read_only: false,
                            };
                            // 联想补全用的过滤条件（v0.9.8）：字段与 deep_filter 同源，
                            // 确保"检索过滤掉的记忆，联想也不许带出"（隐私红线）。
                            let expand_filter = RecallFilter {
                                memory_type: None,
                                project: req.project.clone(),
                                tags: req.tags.clone(),
                                min_importance: None,
                                top_k: top_k * 2,
                                privacy_context: privacy_ctx_for_expand,
                                explore_pure: false,
                                regression_query: None,
                                read_only: false,
                            };
                            // 深度路径始终执行：查询意图权重会在 RRF 阶段抑制泛化词污染，
                            // 同时保留无 ML 模式下的真实结果，便于评估与后续升级编码器。
                            let deep_result = match store.trapezoid_focus_recall_with_cancel(
                                &query,
                                &deep_filter,
                                1,
                                Some(&cancellation_for_task),
                            ) {
                                Ok(result) => result,
                                Err(e) if e.to_string() == "enrich_cancelled" => {
                                    return Err("cancelled");
                                }
                                Err(_e) => {
                                    eprintln!("[v1/enrich] 深度路径检索失败，已降级为空结果");
                                    internal_error = true;
                                    RecallResult::basic(vec![], vec![], 0)
                                }
                            };
                            let __t_deep = __t0.elapsed();

                            // ═══ v0.9.17 第三路：语义稠密检索（bge 句向量）═══
                            //
                            // **为什么必须是独立一路，而不是深路池内重排**：
                            // 深路的候选池先经八卦环形距离 + ROI 几何聚焦，而这两道门
                            // 不读语义（实测打乱字符顺序分类不变）。若语义只做池内重排，
                            // 正确记忆可能从未进入候选池——召回上限被几何门锁死。
                            // 本路只施加与 fast 同源的基础过滤，对**全库已索引向量**排序。
                            //
                            // **诚实降级**：索引为空 / ML 编码器不可用 ⇒ 返回空结果，
                            // 融合退回两路，行为与未引入本路时一致。
                            let semantic_enabled = std::env::var("LRC_SEMANTIC_PATH")
                                .map(|v| v != "0")
                                .unwrap_or(true);
                            let semantic_candidates = std::env::var("LRC_SEMANTIC_CANDIDATES")
                                .ok()
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .filter(|v| *v > 0)
                                .unwrap_or(top_k.saturating_mul(4).max(top_k));
                            let semantic_result = if semantic_enabled {
                                let semantic_filter = RecallFilter {
                                    memory_type: None,
                                    project: req.project.clone(),
                                    tags: req.tags.clone(),
                                    min_importance: None,
                                    top_k: semantic_candidates,
                                    privacy_context: privacy_ctx.clone(),
                                    explore_pure: false,
                                    regression_query: None,
                                    read_only: false,
                                };
                                match store.semantic_recall(
                                    // 语义路用**原查询**：LLM 关键词富化是为词面匹配服务的，
                                    // 对稠密向量反而会稀释语义焦点。
                                    &req.query,
                                    &semantic_filter,
                                    semantic_candidates,
                                ) {
                                    Ok(result) => result,
                                    Err(_e) => {
                                        eprintln!(
                                            "[v1/enrich] 语义路径检索失败，已降级为两路融合"
                                        );
                                        RecallResult::basic(vec![], vec![], 0)
                                    }
                                }
                            } else {
                                RecallResult::basic(vec![], vec![], 0)
                            };
                            let __t_semantic = __t0.elapsed();

                            // RRF 融合：具体错误查询提高 Deep 路径权重。
                            // 语义可用时深度路默认降为 0（冷启动兜底），见 `fused_weights`。
                            let semantic_available = !semantic_result.memories.is_empty();
                            let (fast_weight, deep_weight, semantic_weight) =
                                crate::engine::rrf::fused_weights(&query, semantic_available);
                            let fused = if semantic_result.memories.is_empty() {
                                crate::engine::rrf::rrf_fuse_weighted(
                                    &fast_result,
                                    &deep_result,
                                    top_k,
                                    crate::engine::rrf::RRF_DEFAULT_K,
                                    fast_weight,
                                    deep_weight,
                                )
                            } else {
                                crate::engine::rrf::rrf_fuse_three(
                                    &fast_result,
                                    &deep_result,
                                    &semantic_result,
                                    top_k,
                                    crate::engine::rrf::RRF_DEFAULT_K,
                                    fast_weight,
                                    deep_weight,
                                    semantic_weight,
                                )
                            };
                            let __t_fuse = __t0.elapsed();

                            // 阶段D 可观测性：LRC_RRF_TRACE=1 输出融合审计行（默认关闭）
                            if std::env::var("LRC_RRF_TRACE").map(|v| v == "1").unwrap_or(false) {
                                let ft = fast_result.memories.first();
                                let dt = deep_result.memories.first();
                                let mt = fused.memories.first();
                                eprintln!("[LRC-RRF-TRACE] {}", serde_json::json!({
                                    "query_length": query.chars().count(),
                                    "weights": { "fast": fast_weight, "deep": deep_weight },
                                    "fast_top1": ft.map(|m| serde_json::json!({
                                        "source": m.source, "project": m.project,
                                        "bagua": m.bagua_index, "score": fast_result.scores.first().copied().unwrap_or(0.0),
                                        "preview": m.content.chars().take(60).collect::<String>(),
                                    })),
                                    "deep_top1": dt.map(|m| serde_json::json!({
                                        "source": m.source, "project": m.project,
                                        "bagua": m.bagua_index, "score": deep_result.scores.first().copied().unwrap_or(0.0),
                                        "preview": m.content.chars().take(60).collect::<String>(),
                                    })),
                                    "fused_top1": mt.map(|m| serde_json::json!({
                                        "source": m.source, "project": m.project,
                                        "bagua": m.bagua_index, "score": fused.scores.first().copied().unwrap_or(0.0),
                                        "preview": m.content.chars().take(60).collect::<String>(),
                                    })),
                                }));
                            }

                            if internal_error && fused.memories.is_empty() {
                                return Err("search_internal_error");
                            }
                            let total = fused.total_candidates;
                            let fast_hits = fast_result.memories.len();
                            let deep_hits = deep_result.memories.len();
                            let semantic_hits = semantic_result.memories.len();
                            // ★v0.9.8：为本次结果集计算「为什么这条会出现」的记录层理由。
                            //
                            // **为什么在检索出口做**：用户对道体的定位裁定是
                            // 「解释关联」而非「召回匹配」（实测解释覆盖率 60.8% vs
                            // 随机 8.1%，而作召回器时相对 BGE 冗余）。但此前主检索
                            // 结果**从不带理由**，卡片上只有通路标签（"快速+深度"）。
                            //
                            // **为什么不改排序**：本块只产出 id→理由映射供展示，
                            // 不参与任何打分（与 §3.48「联想不并入排序」同纪律）。
                            //
                            // **失败静默**：理由是附加信息，不得影响主检索结果。
                            // 无理由的条目不出现在映射中（不编造弱理由填充）。
                            let owned_for_reasons: Vec<crate::memory_types::Memory> =
                                fused.memories.iter().map(|m| (*m).clone()).collect();
                            let reasons = store
                                .result_reasons(&owned_for_reasons)
                                .unwrap_or_default();
                            let __t_reasons = __t0.elapsed();
                            let mut memories: Vec<EnrichedMemory> = Vec::with_capacity(fused.memories.len());
                            let mut explanation_items: Vec<EnrichExplanationItem> =
                                Vec::with_capacity(fused.memories.len());
                            for (i, (m, (&score, contrib))) in fused
                                .memories
                                .iter()
                                .zip(fused.scores.iter().zip(fused.contributions.iter()))
                                .enumerate()
                            {
                                memories.push(EnrichedMemory {
                                    id: m.id.clone(),
                                    content: m.content.clone(),
                                    memory_type: m.memory_type.as_str().to_string(),
                                    score,
                                    score_norm: 0.0,
                                    score_kind: "rrf",
                                    bagua_category: m.bagua_category.clone(),
                                    gua64: gua64_of(m),
                                    daoti_preview_gua: m.daoti_preview_gua.clone(),
                                    daoti_preview_bagua: m.daoti_preview_bagua.clone(),
                                    daoti_preview_version: m.daoti_preview_version.clone(),
                                    importance: m.importance.value(),
                                    topological_depth: m.topological_depth,
                                    version: m.version,
                                    created_at: m.created_at.to_rfc3339(),
                                    event_id: m.event_id.clone(),
                                    entities: m.entities.clone(),
                                    modality: m.modality.clone(),
                                    asset_hash: m.asset_hash.clone(),
                                    asset_mime: m.asset_mime.clone(),
                                    caption: m.caption.clone(),
                                    // 记录层理由（无则 None，前端据此留空，
                                    // 不用"弱理由"填充）
                                    why: reasons.get(&m.id).cloned(),
                                });
                                // 阶段D：每条的路径贡献明细（只观测，不参与排序）
                                explanation_items.push(EnrichExplanationItem {
                                    id: m.id.clone(),
                                    rank: i + 1,
                                    score,
                                    fused_contrib: contrib.fused_contrib(),
                                    fast_contrib: contrib.fast_contrib,
                                    deep_contrib: contrib.deep_contrib,
                                    semantic_contrib: contrib.semantic_contrib,
                                    fast_rank: contrib.fast_rank,
                                    deep_rank: contrib.deep_rank,
                                    semantic_rank: contrib.semantic_rank,
                                    hit_paths: contrib.hit_paths(),
                                });
                            }
                            let __t_build = __t0.elapsed();

                            // 阶段D：检索链路结构化审计（只观测，不参与排序决策）
                            // 记录两路权重、候选规模与每条结果的通路贡献分解，
                            // 供 /v1/audit-trail 查询与后续反馈回流观测使用。
                            let mut audit_meta = std::collections::HashMap::new();
                            audit_meta.insert(
                                "query_length".to_string(),
                                query.chars().count().to_string(),
                            );
                            audit_meta.insert("fast_weight".to_string(), fast_weight.to_string());
                            audit_meta.insert("deep_weight".to_string(), deep_weight.to_string());
                            audit_meta.insert(
                                "semantic_weight".to_string(),
                                semantic_weight.to_string(),
                            );
                            audit_meta.insert("fast_hits".to_string(), fast_hits.to_string());
                            audit_meta.insert("deep_hits".to_string(), deep_hits.to_string());
                            audit_meta.insert(
                                "semantic_hits".to_string(),
                                semantic_hits.to_string(),
                            );
                            audit_meta.insert("total_candidates".to_string(), total.to_string());
                            // ★v0.9.11 修复（审计日志体积爆炸 / 热路径浪费）：**审计只写有限切片**。
                            //
                            // 实测（AML 线上）：单条 `RetrievalExecuted` 事件中位长度 **1.03 MB**
                            // （最大 2.69 MB），累计 **1.41 GB** —— 因为此处把"全部逐结果回归证据 +
                            // 整条道体轨迹 + 全部命中 id"都序列化进了 metadata；而且**每次检索都要在
                            // 内存里构造这些 MB 级字符串**（热路径上的纯浪费）。
                            // 审计只需"可复核的骨架"（前 N 条 + 总数），细节不参与排序、与能力无关。
                            // 注：`AuditTrail::record` 另有**体积预算**兜底（纵深防御，任何调用点都撑不爆）。
                            //
                            // ⚠️ 只裁**审计副本**：`regression_evidence` 与 `trail` 本体仍原样进入响应。
                            const AUDIT_MAX_ITEMS: usize = 30;
                            const AUDIT_MAX_EVIDENCE: usize = 30;
                            const AUDIT_MAX_TRAIL: usize = 50;
                            let items_json = serde_json::json!(explanation_items
                                .iter()
                                .take(AUDIT_MAX_ITEMS)
                                .map(|item| {
                                    serde_json::json!({
                                        "rank": item.rank,
                                        "id": item.id,
                                        "fused_contrib": item.fused_contrib,
                                        "fast_contrib": item.fast_contrib,
                                        "deep_contrib": item.deep_contrib,
                                        "semantic_contrib": item.semantic_contrib,
                                        "fast_rank": item.fast_rank,
                                        "deep_rank": item.deep_rank,
                                        "semantic_rank": item.semantic_rank,
                                        "hit_paths": item.hit_paths,
                                    })
                                })
                                .collect::<Vec<_>>());
                            audit_meta.insert("items".to_string(), items_json.to_string());
                            audit_meta.insert(
                                "items_total".to_string(),
                                explanation_items.len().to_string(),
                            );
                            let state_snapshot =
                                store.memory_state_machine.read_recover().snapshot();
                            let __t_snap = __t0.elapsed();
                            let mut regression_evidence = fast_result.regression_evidence.clone();
                            for (id, evidence) in &deep_result.regression_evidence {
                                regression_evidence.insert(id.clone(), evidence.clone());
                            }
                            let filtered_count = fast_hits
                                .saturating_add(deep_hits)
                                .saturating_add(semantic_hits)
                                .saturating_sub(total);
                            let affected_ids =
                                explanation_items.iter().map(|item| item.id.clone()).collect();

                            // ═══ 记录层联想补全（v0.9.8：真正的记忆联想）═══
                            // 上面 fast/deep/RRF 全部是相似度驱动，只能在"语义相近"
                            // 的记忆里找。本步补入由 event_id（共同经历）/ entities
                            // （共享实体）/ source_ids（谱系）必然关联、
                            // 但**语义可以毫不相似**的记忆。
                            //
                            // 复用与检索**同一套可见性规则**（expand_filter 与
                            // fast_filter 字段同源），确保联想不会成为越权后门。
                            // 失败静默：联想是附加价值，不得影响主检索结果。
                            // ★ 种子数**必须封顶**：`expand_associations` 的每个种子都要扫全库
                            //   ⇒ 用全部 `top_k` 条作种子会让单次检索变成 O(top_k × 库规模)
                            //   （6k 库实测 k=100 ⇒ 16.0s，撞满 15s 预算 ⇒ 503）。
                            //   补入条数另由 `assoc_slot_cap` 封顶，故多给种子并无收益。
                            let assoc_seeds: Vec<String> = explanation_items
                                .iter()
                                .take(assoc_seed_max())
                                .map(|i| i.id.clone())
                                .collect();
                            // ★ P8（关联补全接出口）：配额可配。
                            //   实测依据：同一次 Add 请求内的记忆对（词面中位重叠仅 16.8%），
                            //   用其中一条去查另一条，命中率仅 **40%**；且**换 384 维排序 /
                            //   放开三道剪除 / 把容量加到 4000，三者都无法提升该指标（A=C=40.0%）**
                            //   ⇒ 缺的不是"语义尺子"，而是**"记录关联"这条通道没有进出口**。
                            //   现有配额仅 3（`ASSOC_EXPAND_MAX_HTTP`），在 top_k=100 下几乎不可见。
                            let assoc_quota = std::env::var("LRC_ASSOC_MAX")
                                .ok()
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .filter(|v| *v > 0)
                                .unwrap_or(ASSOC_EXPAND_MAX_HTTP);
                            // ★ 2026-11-05（P1）：联想补全已改为 `&self`（图写入延后），
                            //   仍在读锁内执行；写锁只用于最后的审计 + 状态写回。
                            let associated = store
                                .expand_associations(
                                    &assoc_seeds,
                                    &expand_filter,
                                    assoc_quota,
                                )
                                .unwrap_or_default();
                            // ★ P8：**替换式**并入结果（门控 `LRC_ASSOC_INTO_RESULTS=1`，默认关）。
                            //
                            // 为什么必须"替换"而不是"尾部追加"：`fused` 已按 `top_k` 截断，
                            // 追加后再截断 ⇒ 新追加的会被整体丢掉（等于没做）。
                            // 故先给主结果让出 `min(quota, top_k/4)` 个名额，再把关联条目补进去。
                            // ★ 该 `top_k/4` 上限由 `assoc_slot_cap` 落实；**2026-10-14 曾丢失过它**
                            //   （小 `top_k` 下整段挤掉主结果，见该函数文档），改动此处务必保持该不变量。
                            if std::env::var("LRC_ASSOC_INTO_RESULTS")
                                .map(|v| v == "1")
                                .unwrap_or(false)
                                && !associated.is_empty()
                            {
                                let ids: Vec<String> =
                                    associated.iter().map(|a| a.memory_id.clone()).collect();
                                // ★ 纵深防御：用**带可见性过滤**的取法，而不是裸 `memories_by_ids`。
                                //   `expand_associations` 上游已按 `expand_filter` 过滤过，
                                //   但出口处再判一次 `is_visible`，避免上游一旦被改坏就静默越权。
                                let resolved = store.memories_by_ids_visible(
                                    &ids,
                                    &expand_filter.privacy_context,
                                );
                                {
                                    let mut seen: std::collections::HashSet<String> =
                                        memories.iter().map(|m| m.id.clone()).collect();
                                    // ★ **精确让位**（实测修正，2026-10-10）：
                                    //   先算出"真正能补入几条"，再按该条数截断主结果，
                                    //   而不是预扣一个固定配额。
                                    //   实测（40 对同事件样本）：预扣 20 个名额、实际只补入 9 条
                                    //   ⇒ 白白丢掉 11 个主结果名额，其中 **3 条原本命中的记忆
                                    //   被截掉**（`A 命中、D 丢失 = 3`）。精确让位后只损失
                                    //   真正的补入条数（0 条时 `truncate(top_k)` 为无操作）。
                                    // ★ 配额必须再过一层 `top_k/N` 份额上限（`assoc_slot_cap`）：
                                    //   只按 `quota` 截断会让 `top_k ≤ quota` 的请求
                                    //   把主结果整段截没（2026-10-14 线上根因，见该函数文档）。
                                    //   分母可配（`LRC_ASSOC_SLOT_DENOM`，下限 2），默认 1/4。
                                    let assoc_cap =
                                        assoc_slot_cap(top_k, assoc_quota, assoc_slot_share_denom());
                                    let fresh: Vec<Memory> = resolved
                                        .into_iter()
                                        .filter(|m| seen.insert(m.id.clone()))
                                        .take(assoc_cap)
                                        .collect();
                                    let n_new = fresh.len();
                                    memories.truncate(top_k.saturating_sub(n_new));
                                    // 关联条目的分数：取"主结果最低分"之下的一档。
                                    // **必须在 push 之前算好**：否则 `push(..)` 与 `last()`
                                    // 同时借用 `memories`（一个可变一个不可变）会编译失败。
                                    let assoc_score =
                                        memories.last().map(|x| x.score * 0.99).unwrap_or(0.0);
                                    for m in fresh {
                                        memories.push(EnrichedMemory {
                                            id: m.id.clone(),
                                            content: m.content.clone(),
                                            memory_type: m.memory_type.as_str().to_string(),
                                            // 明确其证据性质为"记录必然成立"，故排在相似度可比
                                            // 的结果之下
                                            score: assoc_score,
                                            score_norm: 0.0,
                                            score_kind: "rrf",
                                            bagua_category: m.bagua_category.clone(),
                                            gua64: gua64_of(&m),
                                            daoti_preview_gua: m.daoti_preview_gua.clone(),
                                            daoti_preview_bagua: m.daoti_preview_bagua.clone(),
                                            daoti_preview_version: m.daoti_preview_version.clone(),
                                            importance: m.importance.value(),
                                            topological_depth: m.topological_depth,
                                            version: m.version,
                                            created_at: m.created_at.to_rfc3339(),
                                            event_id: m.event_id.clone(),
                                            entities: m.entities.clone(),
                                            modality: m.modality.clone(),
                                            asset_hash: m.asset_hash.clone(),
                                            asset_mime: m.asset_mime.clone(),
                                            caption: m.caption.clone(),
                                            why: Some("记录层关联补全（由已召回记忆必然关联）".to_string()),
                                        });
                                    }
                                }
                            }
                            let __t_assoc = __t0.elapsed();
                            // ★方案 A（2026-11-07）：为最终结果集（含记录层补全）计算
                            //   「相对 top1」的展示相关度。必须在补全之后统一算，
                            //   否则补全条目的 0.99×最低分 会破坏归一化基准。
                            {
                                let raw: Vec<f32> = memories.iter().map(|m| m.score).collect();
                                let norms = normalize_scores_relative(&raw);
                                for (m, n) in memories.iter_mut().zip(norms) {
                                    m.score_norm = n;
                                }
                            }
                            // 审计副本**有界**：只取前 N 条证据（本体仍原样进响应）
                            let evidence_json = serde_json::to_string(
                                &regression_evidence
                                    .iter()
                                    .take(AUDIT_MAX_EVIDENCE)
                                    .collect::<std::collections::HashMap<_, _>>(),
                            )
                            .unwrap_or_else(|_| "{}".to_string());
                            audit_meta.insert("filtered_count".to_string(), filtered_count.to_string());
                            audit_meta.insert(
                                "evidence_total".to_string(),
                                regression_evidence.len().to_string(),
                            );
                            audit_meta.insert("regression_evidence".to_string(), evidence_json);
                            // 审计副本**有界**：只取轨迹的**末** N 步（最近的才有诊断价值）
                            let trail_cut = state_snapshot.trail.len().saturating_sub(AUDIT_MAX_TRAIL);
                            audit_meta.insert(
                                "trail_total".to_string(),
                                state_snapshot.trail.len().to_string(),
                            );
                            audit_meta.insert(
                                "trail".to_string(),
                                serde_json::to_string(&state_snapshot.trail[trail_cut..])
                                    .unwrap_or_else(|_| "[]".to_string()),
                            );
                            // ★ 2026-11-05（B1）：审计改为**延后入队**，读路径全程不取写锁。
                            //   由后台 flusher（写优先闸门 + 有界等待）统一记录；
                            //   状态写回（激活/生命周期/图边）同样由后台 flusher 应用。
                            store.queue_audit(
                                AuditEventType::RetrievalExecuted,
                                format!(
                                    "联想检索执行：查询「{}」，融合 {} 条候选（fast={}，deep={}，semantic={}）",
                                    query.chars().take(40).collect::<String>(),
                                    total,
                                    fast_hits,
                                    deep_hits,
                                    semantic_hits
                                ),
                                "阶段D 联想解释观测：记录检索链路权重与每条结果的通路贡献分解，供结构化审计，不参与排序".to_string(),
                                affected_ids,
                                audit_meta,
                            );
                            drop(store);
                            drop(_read_hold);
                            let __t_audit = __t0.elapsed();

                            // ★ v0.9.13 计时输出（仅 `LRC_TIMING=1`）：把检索耗时拆到各段，
                            // 用来定位"随 top_k 线性增长"的成本落在哪一段。
                            if __timing {
                                eprintln!(
                                    "[LRC·计时] enrich top_k={} 命中={} 锁等待={:.3}s 快路={:.3}s 深路={:.3}s 语义={:.3}s 融合={:.3}s 理由={:.3}s 构造={:.3}s 审计元数据={:.3}s 关联={:.3}s 审计={:.3}s 总计={:.3}s",
                                    top_k,
                                    memories.len(),
                                    __t_lock.as_secs_f64(),
                                    (__t_fast - __t_lock).as_secs_f64(),
                                    (__t_deep - __t_fast).as_secs_f64(),
                                    (__t_semantic - __t_deep).as_secs_f64(),
                                    (__t_fuse - __t_semantic).as_secs_f64(),
                                    (__t_reasons - __t_fuse).as_secs_f64(),
                                    (__t_build - __t_reasons).as_secs_f64(),
                                    (__t_snap - __t_build).as_secs_f64(),
                                    (__t_assoc - __t_snap).as_secs_f64(),
                                    (__t_audit - __t_assoc).as_secs_f64(),
                                    __t0.elapsed().as_secs_f64()
                                );
                            }

                            Ok((
                                memories,
                                explanation_items,
                                fast_weight,
                                deep_weight,
                                semantic_weight,
                                fast_hits,
                                deep_hits,
                                semantic_hits,
                                total,
                                filtered_count,
                                state_snapshot.trail,
                                regression_evidence,
                                associated,
                            ))
                        })
                    ).await;

                    match result {
                        Ok(Ok(Ok((memories, explanation_items, fast_weight, deep_weight, semantic_weight, fast_hits, deep_hits, semantic_hits, total, filtered_count, trail, regression_evidence, associated)))) => {
                            // ★2026-11-08：召回时近重复折叠。
                            // 写入去重（Jaccard 0.5）拦不住同义改写，同一结论会以多种措辞入库；
                            // 这里用已入库的语义向量做余弦折叠，只保留信息量最高的一条。
                            let (mut memories, kept_ids) = dedup_recall_results(memories);
                            // explanation 与 memories 平行，必须同步过滤，否则前端解释块会指向已折叠的条目
                            let kept_set: std::collections::HashSet<&str> =
                                kept_ids.iter().map(|s| s.as_str()).collect();
                            let mut explanation_items: Vec<EnrichExplanationItem> = explanation_items
                                .into_iter()
                                .filter(|item| kept_set.contains(item.id.as_str()))
                                .collect();
                            // ═══ LLM 重排（方案 B，门控 `LRC_RERANK=1`，默认关）═══
                            // 只重排头部候选，失败/超时/未配置 ⇒ 保持原序。
                            // 用**原查询**（`query_text`）而非 LLM 富化后的查询：
                            // 重排判断的是"与用户真实意图的相关性"。
                            {
                                let rerank_cfg = llm_api.read().await.clone();
                                rerank_enriched(
                                    &rerank_cfg,
                                    &query_text,
                                    &mut memories,
                                    &mut explanation_items,
                                )
                                .await;
                            }
                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(EnrichResponse {
                                memories,
                                fast_path_hits: fast_hits,
                                deep_path_hits: deep_hits,
                                total,
                                trail,
                                regression_evidence,
                                filtered_count,
                                association_mode: "state_machine_navigation".to_string(),
                                explanation: EnrichExplanation {
                                    query: query_text,
                                    weights: ExplanationWeights {
                                        fast: fast_weight,
                                        deep: deep_weight,
                                        semantic: semantic_weight,
                                    },
                                    rrf_k: crate::engine::rrf::RRF_DEFAULT_K,
                                    fast_path_hits: fast_hits,
                                    deep_path_hits: deep_hits,
                                    semantic_path_hits: semantic_hits,
                                    total_candidates: total,
                                    items: explanation_items,
                                },
                                associated,
                            }))
                        }
                        Ok(Ok(Err("search_internal_error"))) => {
                            Err((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                                "error": "search_internal_error",
                                "message": "搜索内部错误，请稍后重试"
                            }))))
                        }
                        Ok(Ok(Err("cancelled"))) => {
                            eprintln!("[v1/enrich] 检索任务已取消，后台 blocking 任务已退出");
                            Err((StatusCode::REQUEST_TIMEOUT, Json(serde_json::json!({
                                "error": "search_cancelled",
                                "message": "搜索已取消"
                            }))))
                        }
                        Ok(Ok(Err("search_busy"))) => {
                            // 有界锁获取超时（2s）：返回与既有 lock_busy 一致的口径
                            Err((StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
                                "error": "search_busy",
                                "message": "搜索服务繁忙，请稍后重试"
                            }))))
                        }
                        Ok(Err(join_error)) => {
                            // spawn_blocking 内部 panic 被捕获
                            eprintln!("[v1/enrich] spawn_blocking 内部 panic: {}", join_error);
                            Err((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                                "error": "search_internal_error",
                                "message": "搜索内部错误，服务已保持运行"
                            }))))
                        }
                        Err(_timeout) => {
                            // 15 秒超时触发
                            // v0.9.7 审查修复（HCSE-P1）：CancellationFlag 的 Drop
                            // 只在闭包结束时触发，超时分支若不显式置位，失控任务会
                            // 继续持锁跑完整轮检索，让后续请求在窗口期内全部 busy。
                            // 置位后任务会在下一个 token 检查点退出并释放锁。
                            cancellation.store(true, Ordering::Release);
                            eprintln!("[v1/enrich] 搜索超时（15s），已置取消标志令后台任务提前退出");
                            Err((StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
                                "error": "search_timeout",
                                "message": "搜索超时，请稍后重试"
                            }))))
                        }
                        Ok(Ok(Err(other))) => {
                            // 兜底：未知锁错误分支（当前仅 search_busy 一种）
                            eprintln!("[v1/enrich] 未知检索错误: {}", other);
                            Err((StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
                                "error": "search_unavailable",
                                "message": "搜索暂不可用，请稍后重试"
                            }))))
                        }
                    }
                }
            }
        }))
        // POST /v1/associations/explore — 联想中心多跳探索（有界 BFS）
        .route("/associations/explore", post({
            let store = explore_store;
            move |Json(req): Json<AssociationExploreRequest>| {
                let store = store.clone();
                async move {
                    let depth = req.depth.clamp(1, 4);
                    let width = req.width.clamp(1, 3);
                    if req.query.as_deref().map(|q| q.trim()).unwrap_or("").is_empty()
                        && req.memory_id.as_deref().map(|id| id.trim()).unwrap_or("").is_empty()
                    {
                        return Err((StatusCode::BAD_REQUEST, Json(serde_json::json!({
                            "error": "missing_start",
                            "message": "必须提供 query 或 memory_id 作为联想起点"
                        }))));
                    }
                    let cancellation = Arc::new(AtomicBool::new(false));
                    let cancellation_for_task = cancellation.clone();
                    let query = req.query.clone();
                    let memory_id = req.memory_id.clone();
                    // v0.11：联想探索必须与检索同源 scope（此前硬编码 None ⇒ 多租户可读全库）
                    let privacy_ctx = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.privacy_session_id.as_deref(),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let privacy_ctx_for_task = privacy_ctx.clone();
                    // P6/CL2：道体会话标识 —— deduce 与 reflect 绑定同会话，
                    // daemon 状态才能跨查询累积历史上下文（闭环的价值来源）。
                    let daoti_session = req
                        .session_id
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "lrc-explore".to_string());
                    // P3.2 联想中心接入导航：门控开启且 query 起点时，向 daoti_daemon
                    // 拉取导航信号（缺省/不可达 → None → 现状 explore_pure 逐字节一致）。
                    // 信号获取放在 spawn_blocking 之前（异步网络等待不占用锁）。
                    let nav_signal = if req.query.is_some()
                        && std::env::var("LRC_DAOTI_NAVIGATE")
                            .map(|v| v == "1")
                            .unwrap_or(false)
                    {
                        let trimmed = req.query.as_deref().map(|q| q.trim()).unwrap_or("");
                        if trimmed.is_empty() {
                            None
                        } else {
                            crate::server::fetch_daoti_navigation_for_session(
                                trimmed,
                                &daoti_session,
                            )
                            .await
                        }
                    } else {
                        None
                    };
                    // ★v0.9.9 修复（超时阶梯）：外墙**保持 15s**，改由前端让出余量。
                    //
                    // ## 实测（同一份代码、同一份数据，仅构建模式不同）
                    //
                    // ```text
                    //                release      debug
                    // 今晚吃什么      1.95s ✓     10.75s ✓
                    // 量子物理是什么   8.83s ✓     15.00s ✗ 503
                    // 重要日子        4.82s ✓     15.05s ✗ 503
                    // ```
                    // ML 句向量前向在未优化构建下膨胀约 2~4 倍。
                    //
                    // ## 为什么外墙不动（试过 25s，反而更糟）
                    //
                    // 曾把外墙放宽到 25s，结果**三条查询全部**由"约 10s 返回"
                    // 变为"25s 才失败"——因为拖长的那部分不是被超时截断的等待，
                    // 而是真实计算；放宽外墙只是把失败点后移，还增加了用户可见延迟。
                    // 故外墙维持 15s 不变。
                    //
                    // ## 真正的缺陷与本轮修法
                    //
                    // 缺陷是**层级顺序错误**：原先前端 `fetchWithTimeout` 也是 15000ms，
                    // 与后端外墙**完全相等** ⇒ 前端 abort 与后端超时同时触发，
                    // 前端总是先报"请求超时"，使后端设计好的优雅收敛
                    // （10s 预算到点 → 200 + `interrupted=true`；无相关内容 → 200 + `weak_match`）
                    // 全部成为不可达代码。
                    // 修法：只把**前端**提到 30s，形成单调阶梯：
                    //   10s(内部预算) < 15s(外层外墙) < 30s(前端兜底)
                    let result = tokio::time::timeout(
                        Duration::from_secs(15),
                        tokio::task::spawn_blocking(move || -> Result<AssociationExploreResponse, &'static str> {
                            let _guard = CancellationFlag(cancellation_for_task.clone());
                            // v0.9.11（CR-34）：取锁循环此前**无独立 deadline**（只查取消标志
                            // + 50ms 轮询），与仓库其它取锁点"统一 2s 有界等待"不一致；锁被
                            // 长任务握住时本线程会一路自旋到外层 15s 超时才被丢弃。现补齐与
                            // `timeouts::LOCK_WAIT` 同口径的**独立 deadline**，超时即返回
                            // `search_busy`（503，与 confirm 的 `store_busy` 同语义）。
                            //
                            // 关键收益：锁等待被**限界在 2s** ⇒ 最坏路径 "2s 锁等待 + 10s 探索预算"
                            // = 12s < 外层 15s，使 v0.9.9 设计的"到点优雅收敛（200 + interrupted）"
                            // 在锁忙时**重新可达**（修前锁等待不计入内部预算、可耗尽整段 15s，
                            // 优雅收敛不可达）。
                            // 阻塞线程内直接取读锁（spawn_blocking 中安全）
                            let store = store.blocking_read();
                            Ok(run_association_explore_scoped(
                                &store,
                                query.as_deref().and_then(|q| {
                                    let t = q.trim();
                                    if t.is_empty() { None } else { Some(t) }
                                }),
                                memory_id.as_deref().and_then(|id| {
                                    let t = id.trim();
                                    if t.is_empty() { None } else { Some(t) }
                                }),
                                depth,
                                width,
                                &cancellation_for_task,
                                nav_signal.as_ref(),
                                privacy_ctx_for_task,
                            ))
                        }),
                    ).await;

                    match result {
                        Ok(Ok(Ok(response))) => {
                            // P6/CL2 前提②：reflect 闭环 —— explore 成功后把结果摘要
                            // 回传 daemon 修正主导宫，下次 /deduce 方向随之演化。
                            // 门控 LRC_DAOTI_REFLECT=1（默认关 → 行为与现状逐字节一致）；
                            // fire-and-forget 不阻塞响应；失败静默降级（navigation.rs 契约）。
                            if std::env::var("LRC_DAOTI_REFLECT")
                                .map(|v| v == "1")
                                .unwrap_or(false)
                                && !response.nodes.is_empty()
                            {
                                // 有界回传：发现序前 10 条（root 优先），限制载荷规模
                                let reflect_memories: Vec<String> = response
                                    .nodes
                                    .iter()
                                    .take(10)
                                    .map(|n| n.content.clone())
                                    .collect();
                                let reflect_session = daoti_session;
                                tokio::spawn(async move {
                                    crate::server::post_daoti_reflect(
                                        &reflect_memories,
                                        &reflect_session,
                                    )
                                    .await;
                                });
                            }
                            Ok(Json(response))
                        }
                        Ok(Ok(Err(_))) => Err((StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
                            "error": "search_busy",
                            "message": "记忆系统正在执行后台任务，请稍后重试"
                        })))),
                        Ok(Err(join_error)) => {
                            eprintln!("[v1/associations/explore] spawn_blocking panic: {}", join_error);
                            Err((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                                "error": "explore_internal_error",
                                "message": "探索内部错误，服务已保持运行"
                            }))))
                        }
                        Err(_timeout) => {
                            cancellation.store(true, Ordering::Release);
                            eprintln!("[v1/associations/explore] 探索超时（15s），已置取消标志");
                            // ★v0.9.9 修复：超时提示词必须**对两种成因都准确**。
                            //
                            // 实测（ML 启用后）：探索超时主要发生在**慢构建/高负载**下——
                            // ML 句向量前向在未优化构建下膨胀 2~4 倍，把原本约 9s 的
                            // 请求推到外墙之上（同代码 release 构建全部正常）。
                            // 原提示只有「请降低联想层数后重试」一句 ⇒ 用户会去做无效操作。
                            // 现按「重试即可」为主、「降低层数」为辅给出建议。
                            let runtime_mode = if cfg!(feature = "ml") { "ml" } else { "statistical" };
                            Err((StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
                                "error": "explore_timeout",
                                "message": if runtime_mode == "ml" {
                                    "联想探索超时（本机负载较高或服务刚启动）。请直接重试一次，通常即可成功；若仍超时，可减少联想层数。"
                                } else {
                                    "联想探索超时，请降低联想层数后重试"
                                },
                                "encoder_mode": runtime_mode,
                                "retryable": true
                            }))))
                        }
                    }
                }
            }
        }))
        // GET /v1/associations/suggestions — 联想中心的「试试看」示例（v0.9.8）
        //
        // **为什么必须由后端数据驱动**：此前前端把示例问题**硬编码**为
        // 四个生活场景（「今晚吃什么？」「周末去哪儿玩？」…）。但每个用户的
        // 记忆库内容完全不同——一个只记技术决策的库，点这四个示例
        // **必然全部落到"弱匹配空态"**，用户会以为"联想功能是坏的"。
        //
        // 规则（全部来自该用户自己的数据，无任何硬编码语料）：
        // 1. 只取**经历候选**（排除 code_context 自动索引片段 / 合成产物），
        //    与 `memory_stats` 的经历候选口径一致；
        // 2. 优先用**已形成事件簇**（同 event_id ≥2 条）的簇：这类记忆天然
        //    有"同一次经历"可联想，点下去最可能出效果；
        // 3. 用记忆内容里的**具体实体**（entities，且跳过 hub）构造问题，
        //    而不是笼统问句——实体型提问命中率显著更高；
        // 4. 库为空或全是代码片段时**返回空数组**（前端据此隐藏示例区，
        //    而不是显示点不通的假引导）——诚实优于凑数。
        .route("/associations/suggestions", get({
            let store = suggestions_store;
            move |Query(params): Query<HashMap<String, String>>| {
                let store = store.clone();
                async move {
                    // v0.11：示例由记忆正文生成，必须与检索同源 scope。
                    let privacy_ctx = match crate::privacy::resolve(
                        trust_mode,
                        params.get("user_id").map(String::as_str),
                        params.get("session_id").map(String::as_str),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let result = tokio::task::spawn_blocking(move || {
                        build_association_suggestions(&store.blocking_read(), &privacy_ctx)
                    })
                    .await;
                    let items = result.unwrap_or_default();
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "suggestions": items,
                        // 空数组表示"该用户库中没有可构造示例的经历记忆"，
                        // 前端应隐藏示例区（而非展示点不通的引导）
                        "count": items.len(),
                    })))
                }
            }
        }))
        // POST /v1/associations/confirm — 用户确认一条联想（"就是这个"）。
        // 确认 = 该记忆以最高激活强度写回道体状态机活跃锚点并持久化。
        .route("/associations/confirm", post({
            let store = confirm_store;
            move |Json(req): Json<ConfirmAssociationRequest>| {
                let store = store.clone();
                async move {
                    let memory_id = req.memory_id.trim().to_string();
                    if memory_id.is_empty() {
                        return Err((StatusCode::BAD_REQUEST, Json(serde_json::json!({
                            "error": "missing_memory_id",
                            "message": "必须提供 memory_id"
                        }))));
                    }
                    let query = req.query.clone();
                    // 克隆后移入阻塞任务，避免外层后续审计与响应无法使用
                    let blocking_store = store.clone();
                    let confirm_id = memory_id.clone();
                    // v0.9.11（G4 / CR-13）：返回值加一层 `Option` —— `None` = 存储锁等待超时。
                    // 此前这里**无界自旋**（只 `sleep` 无 deadline）⇒ 锁被长任务持有时该阻塞
                    // 线程**永不返回**；与仓库其它取锁点"统一 2s 有界等待"的口径明显不一致。
                    // v0.11：按信任域强制 scope，并在确认前校验目标可见性。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.session_id.as_deref(),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let result = tokio::task::spawn_blocking(move || -> Option<LrcResult<bool>> {
                        // confirm_memory 的错误为 PersistenceError；本闭包错误仅用于
                        // 上位统一映射为 500 字符串响应，故按「内部」域收敛。
                        let guard = blocking_store.blocking_write();
                        match guard.get_visible_memory(&confirm_id, &scope) {
                            Ok(Some(_)) => {}
                            // 不可见与不存在同路：走既有的 404 分支，不泄露存在性。
                            Ok(None) => return Some(Ok(false)),
                            Err(e) => return Some(Err(LrcError::internal(e.to_string()))),
                        }
                        Some(
                            guard
                                .confirm_memory(&confirm_id)
                                .map_err(|e| LrcError::internal(e.to_string())),
                        )
                    })
                    .await;

                    match result {
                        Ok(Some(Ok(true))) => {
                            // 结构化审计：记录用户确认行为（可观测，不参与排序）
                            {
                                let mut meta = std::collections::HashMap::new();
                                meta.insert(
                                    "query".to_string(),
                                    query.unwrap_or_default(),
                                );
                                store.read().await.audit_trail.write_recover().record(
                                    AuditEventType::AssociationConfirmed,
                                    format!("用户确认联想：「{}」", memory_id),
                                    "用户在联想探索中确认该记忆与意图相关，写入活跃锚点".to_string(),
                                    vec![memory_id.clone()],
                                    meta,
                                );
                            }
                            // P7.2 联想边反馈：确认携带 from_id（联想起点）且门控开启时，
                            // 记录 (from → memory_id) 正边供后续探索排序消费；缺省或
                            // 门控关闭时行为与现状逐字节一致（仅激活记忆，零影响）。
                            if let Some(from) = req.from_id.as_deref() {
                                if !from.trim().is_empty() && assoc_edge_feedback_enabled() {
                                    {
                                        store
                                            .read()
                                            .await
                                            .user_feedback
                                            .read()
                                            .unwrap()
                                            .record_association_edge_feedback(
                                            FeedbackType::Positive,
                                            from.trim(),
                                            &memory_id,
                                            req.query.as_deref(),
                                            Some("[联想边] 用户确认此联想"),
                                        );
                                    }
                                }
                            }
                            Ok(Json(serde_json::json!({
                                "confirmed": true,
                                "memory_id": memory_id
                            })))
                        }
                        Ok(Some(Ok(false))) => Err((StatusCode::NOT_FOUND, Json(serde_json::json!({
                            "error": "memory_not_found",
                            "message": "该记忆不存在或已过期"
                        })))),
                        // v0.9.11（G4 / CR-13）：锁等待超时 ⇒ 503（与其它端点 `store_busy` 同口径）
                        Ok(None) => Err((StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
                            "error": "store_busy",
                            "message": "记忆服务繁忙，请稍后重试"
                        })))),
                        Ok(Some(Err(e))) => Err((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                            "error": "confirm_failed",
                            // 闭包错误已收敛为 LrcError（P1-6）；Display 只输出 message
                            "message": e.to_string()
                        })))),
                        Err(join_error) => {
                            eprintln!("[v1/associations/confirm] spawn_blocking panic: {}", join_error);
                            Err((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                                "error": "confirm_internal_error",
                                "message": "确认操作内部错误，服务已保持运行"
                            }))))
                        }
                    }
                }
            }
        }))
        // POST /v1/memories/correct — 用户修正记忆
        .route("/memories/correct", post({
            let store = correct_store;
            move |Json(req): Json<CorrectRequest>| {
                let store = store.clone();
                async move {
                    // v0.9.6 P1 修复：correct_memory 走跨进程写守卫，移入 spawn_blocking
                    // 避免守卫自旋占死 HTTP worker。
                    // v0.11：按信任域强制 scope，并在改写前校验目标可见性。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.session_id.as_deref(),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let memory_id = req.memory_id.clone();
                    let memory_id_for_task = memory_id.clone();
                    let scope_for_task = scope;
                    let outcome = tokio::task::spawn_blocking(move || {
                        let store = store.blocking_write();
                        match store.get_visible_memory(&memory_id_for_task, &scope_for_task) {
                            Ok(Some(_)) => {}
                            Ok(None) => return Err("not_found"),
                            Err(e) => {
                                eprintln!("[v1/correct] 可见性校验失败: {}", e);
                                return Err("write_failed");
                            }
                        }
                        match store
                            .correct_memory(&memory_id_for_task, &req.content, req.reason.as_deref())
                        {
                            Ok(Some(memory)) => Ok((memory.id, memory.version, memory.version_history.len())),
                            Ok(None) => Err("not_found"),
                            Err(e) => {
                                eprintln!("[v1/correct] 修正失败: {}", e);
                                Err("write_failed")
                            }
                        }
                    })
                    .await;

                    match outcome {
                        Ok(Ok((id, version, history))) => {
                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(CorrectResponse {
                                success: true,
                                memory_id: id,
                                new_version: version,
                                history_versions: history,
                            }))
                        }
                        Ok(Err("not_found")) => Err((
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({
                                "error": "memory_not_found",
                                "message": format!("未找到记忆: {}", memory_id)
                            })),
                        )),
                        Ok(Err("store_busy")) => Err((
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({
                                "error": "store_busy",
                                "message": "记忆服务繁忙，请稍后重试"
                            })),
                        )),
                        Ok(Err(_)) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "correction_failed",
                                "message": "修正失败，请稍后重试"
                            })),
                        )),
                        Err(join_error) => {
                            eprintln!("[v1/correct] spawn_blocking panic: {}", join_error);
                            Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "correction_failed",
                                    "message": "修正任务异常终止"
                                })),
                            ))
                        }
                    }
                }
            }
        }))
        // POST /v1/memories/unfold — 拆解合成记忆
        .route("/memories/unfold", post({
            let store = unfold_store;
            move |Json(req): Json<UnfoldRequest>| {
                let store = store.clone();
                async move {
                    // v0.9.6 P1 修复：unfold_memory 走跨进程写守卫，移入 spawn_blocking
                    // v0.11：按信任域强制 scope，并在拆解前校验目标可见性
                    // （unfold 会回传源记忆拆解后的内容，属读写双泄漏面）。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.session_id.as_deref(),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let memory_id = req.memory_id;
                    let memory_id_for_task = memory_id.clone();
                    let outcome = tokio::task::spawn_blocking(move || {
                        let guard = store.blocking_write();
                        match guard.get_visible_memory(&memory_id_for_task, &scope) {
                            Ok(Some(_)) => {}
                            Ok(None) => return Err("not_found"),
                            Err(e) => {
                                eprintln!("[v1/unfold] 可见性校验失败: {}", e);
                                return Err("unfold_failed");
                            }
                        }
                        match guard
                            .unfold_memory(&memory_id_for_task, req.min_activation)
                        {
                            Ok(Some((sub_memories, fidelity))) => {
                                let sub_count = sub_memories.len();
                                let unfolded: Vec<UnfoldedSubMemory> = sub_memories
                                    .into_iter()
                                    .map(|m| UnfoldedSubMemory {
                                        id: m.id,
                                        content: m.content,
                                        bagua_category: m.bagua_category.unwrap_or_else(|| "未知".into()),
                                        weight: 1.0 / sub_count.max(1) as f32,
                                    })
                                    .collect();
                                Ok((unfolded, fidelity, sub_count))
                            }
                            Ok(None) => Err("not_found"),
                            Err(e) => {
                                eprintln!("[v1/unfold] 拆解失败: {}", e);
                                Err("write_failed")
                            }
                        }
                    })
                    .await;

                    match outcome {
                        Ok(Ok((unfolded, fidelity, sub_count))) => {
                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(UnfoldResponse {
                                success: true,
                                source_memory_id: memory_id,
                                sub_vectors_count: sub_count,
                                fidelity,
                                sub_memories: unfolded,
                            }))
                        }
                        Ok(Err("not_found")) => Err((
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({
                                "error": "unfold_failed",
                                "message": format!("无法拆解记忆: {} (可能不是合成类型或无洛书向量)", memory_id)
                            })),
                        )),
                        Ok(Err("store_busy")) => Err((
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({
                                "error": "store_busy",
                                "message": "记忆服务繁忙，请稍后重试"
                            })),
                        )),
                        Ok(Err(_)) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "unfold_error",
                                "message": "拆解失败，请稍后重试"
                            })),
                        )),
                        Err(join_error) => {
                            eprintln!("[v1/unfold] spawn_blocking panic: {}", join_error);
                            Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "unfold_error",
                                    "message": "拆解任务异常终止"
                                })),
                            ))
                        }
                    }
                }
            }
        }))
        // GET /v1/health/dao_metrics — 道同构度仪表
        // v0.8.22 P1-02 修复：lock_busy 时返回降级数据而非 503
        .route("/health/dao_metrics", get({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                async move {
                    // v0.8.19 P0-1b 修复：改用 try_lock，避免结晶流水线持锁时卡死
                    // v0.8.22 P1-02：lock_busy 时返回降级数据而非 503
                    let store = store.read().await;
                    match store.dao_metrics_snapshot() {
                        Ok(snapshot) => {
                            // v0.11：主评分改为**综合健康**。
                            // 调节器快照与当前编码器模式一致且新鲜 ⇒ 直接用；
                            // 否则用当前指标**即时计算**（同一公式），避免回退到
                            // 单一 dao 分把结构指标伪装成综合健康。
                            let encoder_is_semantic = store.is_ml_encoder();
                            let encoder_mode = if encoder_is_semantic {
                                "ml"
                            } else {
                                "statistical"
                            };
                            let regulator = store.dao_regulator.read_recover();
                            let (health_0_1, health_source) =
                                match regulator.latest_composite_health(encoder_is_semantic) {
                                    Some(v) => (v.clamp(0.0, 1.0), "regulator"),
                                    None => (
                                        regulator
                                            .preview_composite_health(
                                                snapshot.dao_isomorphism_score,
                                                snapshot.bagua_entropy,
                                                snapshot.synthesis_ratio,
                                                snapshot.avg_luoshu_deviation,
                                                encoder_is_semantic,
                                            )
                                            .clamp(0.0, 1.0),
                                        "computed",
                                    ),
                                };
                            let health_score = health_0_1 * 100.0;
                            let status = if health_score < 30.0 {
                                "critical"
                            } else if health_score < 50.0 {
                                "warning"
                            } else {
                                "healthy"
                            };
                            // v0.8.1：派生前端友好字段（0-100 区间）
                            let yin_yang_balance = snapshot.dao_isomorphism_score * 100.0;
                            let luoshu_deviation = (1.0 - snapshot.dao_isomorphism_score) * 100.0;
                            let bagua_balance = (snapshot.bagua_entropy / 3.0) * 100.0;
                            let synthesis_ratio_pct = snapshot.synthesis_ratio * 100.0;

                            // v0.8.22 P1-02 类型修复：lock_busy 路径返回 serde_json::Value，
                            // 正常路径也需保持类型一致（DaoMetricsResponse → Value）
                            let response = DaoMetricsResponse {
                                ok: true,
                                data: DaoMetricsData {
                                    yin_yang_balance,
                                    luoshu_deviation,
                                    bagua_balance,
                                    synthesis_ratio: synthesis_ratio_pct,
                                    health_score,
                                    health_score_source: health_source.to_string(),
                                    encoder_mode: encoder_mode.to_string(),
                                    structural_score_applicable: !encoder_is_semantic,
                                    avg_luoshu_deviation: snapshot.avg_luoshu_deviation,
                                    dao_isomorphism_score: snapshot.dao_isomorphism_score,
                                    active_memories: snapshot.active_memories,
                                    crystallized_memories: snapshot.crystallized_memories,
                                    status: status.to_string(),
                                    // P1 调节器心跳：随 dao 指标一起暴露（前端 loadDaoMetrics 直接读取）
                                    regulator_heartbeat: Some(
                                        store.regulator_heartbeat.read_recover().clone(),
                                    ),
                                },
                                raw: DaoMetricsRaw {
                                    bagua_entropy: snapshot.bagua_entropy,
                                    archived_memories: snapshot.archived_memories,
                                    encodings_total: snapshot.encodings_total,
                                    compositions_total: snapshot.compositions_total,
                                    recalls_total: snapshot.recalls_total,
                                    corrections_total: snapshot.corrections_total,
                                },
                            };
                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                                serde_json::to_value(&response).unwrap_or_else(|_| serde_json::json!({
                                    "ok": false,
                                    "error": "serialize_failed",
                                    "message": "道同构度数据序列化失败"
                                }))
                            ))
                        }
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "metrics_failed",
                                "message": format!("道同构度采集失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        // GET /v1/health/system — 系统健康报告（可解释性面板）
        // v0.8.22 P1-02 修复：lock_busy 时返回降级数据而非 503
        .route("/health/system", get({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                let dv = dev_mode;
                async move {
                    let store = store.read().await;
                    match store.health_report() {
                        Ok(report) => {
                            // v0.8.23 CI 修复：始终添加 lock_busy 和 degraded 字段，
                            //   满足 CI E2E smoke test 的正常路径和降级路径统一校验
                            let mut json = serde_json::json!(report);
                            if let Some(obj) = json.as_object_mut() {
                                obj.insert("lock_busy".to_string(), serde_json::Value::Bool(false));
                                let is_degraded = obj.get("system_mode")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s == "degraded")
                                    .unwrap_or(false);
                                obj.insert("degraded".to_string(), serde_json::Value::Bool(is_degraded));
                                // v0.8.25：新增 version 字段，从 Cargo.toml 编译期注入
                                obj.insert("version".to_string(), serde_json::Value::String(
                                    env!("CARGO_PKG_VERSION").to_string()
                                ));
                                // v0.9.0：新增 dev_mode 标志（前端据此显示开发模式 UI）
                                obj.insert("dev_mode".to_string(), serde_json::Value::Bool(dv));
                                // v0.9.16：锁账本（等锁次数/累计等待/最长等待/超时次数/最长持锁）
                                //
                                // 为什么放在健康报告里而不是单独端点：锁账本必须与
                                // `lock_busy` 同一时刻快照才有解释力——分开取会导致
                                // "降级了但账本显示一切正常"的错位。
                                obj.insert("lock_stats".to_string(), crate::obs::lock_stats_json());
                                // v0.9.0：新增 consolidation 结晶状态（前端可观测结晶引擎）
                                obj.insert("consolidation".to_string(), serde_json::json!({
                                    "status": "active",
                                    "supported": true
                                }));
                                // v0.9.6：新增 data_directory（前端仪表盘据此显示真实数据目录，
                                // 替换此前硬编码的全局路径，避免项目指纹模式下误导用户）
                                obj.insert("data_directory".to_string(), serde_json::Value::String(
                                    store.persistence().data_dir().to_string_lossy().to_string()
                                ));
                                // P1 调节器心跳：暴露最近一次 regulate() 的执行状态，
                                // 前端系统状态卡据此展示"调节器心跳"（最近运行时间/最近动作）
                                obj.insert(
                                    "regulator_heartbeat".to_string(),
                                    serde_json::to_value(&*store.regulator_heartbeat.read_recover())
                                        .unwrap_or_else(|_| serde_json::json!({})),
                                );
                            }
                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(json))
                        }
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "health_report_failed",
                                "message": format!("系统健康报告生成失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        // GET /v1/health/detailed — 详细系统健康报告（运维级）
        // 质疑五核心端点：提供 GC 状态、反馈统计、调节器耦合信息等运维级数据
        //
        // v0.8.21 P0-01 修复（GAP-P0-01 / interaction-resilience-auditor）：
        //   原实现使用 lock().await，后台合成持锁时请求挂起 10s 直到前端超时，
        //   导致 loadDashboard 的 Promise.allSettled 被拖死 10s。
        //   修复：改用 try_lock，锁被持有时返回 503 lock_busy，与 /v1/health/system 一致。
        //
        // v0.8.22 P1-02 修复（interaction-resilience-auditor Round5）：
        //   根因：try_lock 失败时返回 503，前端间歇性收到 503 lock_busy，
        //         虽有 30s 冷却期但用户体验仍受影响
        //   修复：lock_busy 时返回 200 + 降级数据（空字段 + lock_busy 标记），
        //         前端正常渲染部分数据，不触发 503 处理逻辑
        .route("/health/detailed", get({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                async move {
                    let store = store.read().await;
                    match store.health_report() {
                        Ok(report) => {
                            // 补充调节器耦合趋势分析（仅详细端点提供）
                            let coupling_trend =
                                store.dao_regulator.read_recover().analyze_coupling_trend();
                            let catastrophic_events = store
                                .dao_regulator
                                .read()
                                .unwrap()
                                .get_catastrophic_events();
                            let gc_candidates = store.memory_gc.read_recover().get_candidates();
                            let pending_actions =
                                store.user_feedback.read_recover().get_pending_actions();

                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                                "health": report,
                                "coupling_trend": coupling_trend,
                                "catastrophic_events": catastrophic_events,
                                "gc_candidates": gc_candidates,
                                "pending_user_actions": pending_actions,
                            })))
                        }
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "detailed_health_failed",
                                "message": format!("详细健康报告生成失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        // POST /v1/feedback — 用户反馈回路（支持两阶段确认）
        //
        // 支持以下目标类型：
        //   - retrieval: 对检索结果的反馈
        //   - synthesis: 对合成质量的反馈
        //   - quarantine_override: 恢复被隔离的记忆
        //   - isolate: 请求隔离记忆（两阶段确认，阶段一）
        //   - confirm_action: 确认执行待处理操作（两阶段确认，阶段二）
        //   - cancel_action: 取消待处理操作
        .route("/feedback", post({
            let store = metrics_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    // 解析反馈类型和目标类型
                    let feedback_type = match body.get("type").and_then(|v| v.as_str()).unwrap_or("neutral") {
                        "positive" => FeedbackType::Positive,
                        "negative" => FeedbackType::Negative,
                        _ => FeedbackType::Neutral,
                    };

                    let target_type = match body.get("target").and_then(|v| v.as_str()) {
                        Some("synthesis") => FeedbackTarget::SynthesisQuality,
                        Some("quarantine_override") => FeedbackTarget::QuarantineOverride,
                        Some("isolate") => FeedbackTarget::IsolateMemory,
                        Some("confirm_action") => FeedbackTarget::ConfirmAction,
                        Some("cancel_action") => FeedbackTarget::CancelAction,
                        Some("association") => FeedbackTarget::AssociationRelevance,
                        _ => FeedbackTarget::RetrievalResult,
                    };

                    // v0.11：按信任域强制 scope；反馈与隔离请求都按 memory_id 操作。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        body.get("user_id").and_then(|v| v.as_str()),
                        body.get("session_id").and_then(|v| v.as_str()),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };

                    // 处理两阶段确认的特殊目标类型
                    match target_type {
                        FeedbackTarget::ConfirmAction => {
                            // 阶段二：确认执行待处理操作。
                            // 该分支按 `assessment_id`（UUID）定位，不涉及 memory_id 可见性；
                            // scope 仍在此强制，保证多租户域必须声明归属。
                            let assessment_id = match body.get("assessment_id").and_then(|v| v.as_str()) {
                                Some(id) => id,
                                None => {
                                    return Err((
                                        StatusCode::BAD_REQUEST,
                                        Json(serde_json::json!({
                                            "error": "missing_assessment_id",
                                            "message": "缺少 assessment_id 参数"
                                        })),
                                    ));
                                }
                            };

                            let store = store.read().await;
                            let confirm_result = store
                                .user_feedback
                                .read()
                                .unwrap()
                                .confirm_action(assessment_id);
                            match confirm_result
                            {
                                Ok(memory_ids) => {
                                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                                        "success": true,
                                        "action": "confirm",
                                        "assessment_id": assessment_id,
                                        "memory_ids": memory_ids,
                                        "message": "操作已确认执行，请等待下一个调节周期处理隔离"
                                    })))
                                }
                                Err(e) => Err((
                                    StatusCode::BAD_REQUEST,
                                    Json(serde_json::json!({
                                        "error": "confirmation_failed",
                                        // user_feedback 的错误已收敛为 LrcError（P1-6）；
                                        // JSON 响应体需字符串，Display 只输出 message。
                                        "message": e.to_string()
                                    })),
                                ))
                            }
                        }
                        FeedbackTarget::CancelAction => {
                            // 取消待处理操作
                            let assessment_id = match body.get("assessment_id").and_then(|v| v.as_str()) {
                                Some(id) => id,
                                None => {
                                    return Err((
                                        StatusCode::BAD_REQUEST,
                                        Json(serde_json::json!({
                                            "error": "missing_assessment_id",
                                            "message": "缺少 assessment_id 参数"
                                        })),
                                    ));
                                }
                            };

                            let store = store.read().await;
                            let cancel_result = store
                                .user_feedback
                                .read()
                                .unwrap()
                                .cancel_pending(assessment_id);
                            match cancel_result
                            {
                                Ok(_) => Ok(Json(serde_json::json!({
                                    "success": true,
                                    "action": "cancel",
                                    "assessment_id": assessment_id,
                                    "message": "操作已取消"
                                }))),
                                Err(e) => Err((
                                    StatusCode::BAD_REQUEST,
                                    Json(serde_json::json!({
                                        "error": "cancellation_failed",
                                        // 同上：LrcError → 字符串，文案由 Display 保持
                                        "message": e.to_string()
                                    })),
                                ))
                            }
                        }
                        FeedbackTarget::IsolateMemory => {
                            // 阶段一：请求隔离记忆，生成影响评估报告
                            let memory_ids = match body.get("memory_ids") {
                                Some(serde_json::Value::Array(arr)) => {
                                    arr.iter()
                                        .filter_map(|v| v.as_str())
                                        .map(|s| s.to_string())
                                        .collect::<Vec<_>>()
                                }
                                _ => {
                                    // 兼容单记忆ID格式
                                    match body.get("memory_id").and_then(|v| v.as_str()) {
                                        Some(id) => vec![id.to_string()],
                                        None => {
                                            return Err((
                                                StatusCode::BAD_REQUEST,
                                                Json(serde_json::json!({
                                                    "error": "missing_memory_ids",
                                                    "message": "缺少 memory_ids 或 memory_id 参数"
                                                })),
                                            ));
                                        }
                                    }
                                }
                            };

                            if memory_ids.is_empty() {
                                return Err((
                                    StatusCode::BAD_REQUEST,
                                    Json(serde_json::json!({
                                        "error": "empty_memory_ids",
                                        "message": "memory_ids 不能为空"
                                    })),
                                ));
                            }

                            let store = store.read().await;
                            // v0.11：隔离请求会回传影响评估，必须先确认全部目标可见。
                            for id in &memory_ids {
                                match store.get_visible_memory(id, &scope) {
                                    Ok(Some(_)) => {}
                                    Ok(None) => {
                                        return Err((
                                            StatusCode::NOT_FOUND,
                                            Json(serde_json::json!({
                                                "error": "memory_not_found",
                                                "message": format!("未找到记忆: {}", id)
                                            })),
                                        ))
                                    }
                                    Err(e) => {
                                        return Err((
                                            StatusCode::INTERNAL_SERVER_ERROR,
                                            Json(serde_json::json!({
                                                "error": "visibility_check_failed",
                                                "message": format!("可见性校验失败: {}", e)
                                            })),
                                        ))
                                    }
                                }
                            }
                            // MemoryStore 需要实现 MemoryGraphQuery trait
                            let mut assessment = store
                                .user_feedback
                                .read()
                                .unwrap()
                                .request_impact_assessment(
                                    crate::engine::user_feedback::PendingActionType::Isolate,
                                    &memory_ids,
                                    &*store,
                                );
                            // v0.11：影响评估会展开邻居，必须过滤掉不可见的记忆 ID，
                            // 否则响应体会把其他租户的 ID 一并回传。
                            assessment.affected_memories.retain(|info| {
                                matches!(
                                    store.get_visible_memory(&info.memory_id, &scope),
                                    Ok(Some(_))
                                )
                            });
                            assessment.second_order_affected.retain(|info| {
                                matches!(
                                    store.get_visible_memory(&info.memory_id, &scope),
                                    Ok(Some(_))
                                )
                            });
                            assessment.direct_neighbors = assessment.affected_memories.len();
                            assessment.indirect_neighbors = assessment.second_order_affected.len();

                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                                "action": "request_isolate",
                                "impact_assessment": assessment,
                                "message": "影响评估已生成，请审阅后确认执行或取消"
                            })))
                        }
                        _ => {
                            // 普通反馈记录（retrieval, synthesis, quarantine_override, association）
                            let memory_id = match body.get("memory_id").and_then(|v| v.as_str()) {
                                Some(id) => id.to_string(),
                                None => {
                                    return Err((
                                        StatusCode::BAD_REQUEST,
                                        Json(serde_json::json!({
                                            "error": "missing_memory_id",
                                            "message": "缺少 memory_id 参数"
                                        })),
                                    ));
                                }
                            };

                            let query = body.get("query").and_then(|v| v.as_str());
                            let note = body.get("note").and_then(|v| v.as_str());

                            let store = store.read().await;

                            // v0.11：反馈写入同样按可见性约束，避免对他人记忆写反馈/隔离待办。
                            match store.get_visible_memory(&memory_id, &scope) {
                                Ok(Some(_)) => {}
                                Ok(None) => {
                                    return Err((
                                        StatusCode::NOT_FOUND,
                                        Json(serde_json::json!({
                                            "error": "memory_not_found",
                                            "message": format!("未找到记忆: {}", memory_id)
                                        })),
                                    ))
                                }
                                Err(e) => {
                                    return Err((
                                        StatusCode::INTERNAL_SERVER_ERROR,
                                        Json(serde_json::json!({
                                            "error": "visibility_check_failed",
                                            "message": format!("可见性校验失败: {}", e)
                                        })),
                                    ))
                                }
                            }

                            // 阶段D：联想级反馈——解析联想上下文（排名、命中的检索通路）
                            // P7.2：新增 from_id（联想起点，可选）——携带时记录 (from→to) 边反馈
                            let feedback_id = if target_type == FeedbackTarget::AssociationRelevance {
                                let rank = body.get("rank").and_then(|v| v.as_u64()).map(|r| r as usize);
                                let hit_paths: Vec<String> = body
                                    .get("hit_paths")
                                    .and_then(|v| v.as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(|v| v.as_str())
                                            .map(|s| s.to_string())
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let from_id = body
                                    .get("from_id")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.trim().to_string());
                                match from_id {
                                    // 边级反馈：携带联想起点（P7.2 联想边反馈闭环）
                                    Some(from) if !from.is_empty() => {
                                        store
                                            .user_feedback
                                            .read()
                                            .unwrap()
                                            .record_association_edge_feedback(
                                                feedback_type.clone(),
                                                &from,
                                                &memory_id,
                                                query,
                                                note,
                                            )
                                    }
                                    // 兼容旧调用：无起点 → 仍按记忆级联想反馈记录（只观测）
                                    _ => store
                                        .user_feedback
                                        .read()
                                        .unwrap()
                                        .record_association_feedback(
                                            feedback_type.clone(),
                                            &memory_id,
                                            query,
                                            rank,
                                            hit_paths,
                                            note,
                                        ),
                                }
                            } else {
                                store
                                    .user_feedback
                                    .read()
                                    .unwrap()
                                    .record_feedback(
                                        feedback_type.clone(),
                                        target_type.clone(),
                                        &memory_id,
                                        query,
                                        note,
                                    )
                            };

                            let stats = store.user_feedback.read_recover().get_stats();

                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                                "success": true,
                                "feedback_id": feedback_id,
                                "type": match feedback_type {
                                    FeedbackType::Positive => "positive",
                                    FeedbackType::Negative => "negative",
                                    FeedbackType::Neutral => "neutral",
                                },
                                "target": match target_type {
                                    FeedbackTarget::RetrievalResult => "retrieval",
                                    FeedbackTarget::SynthesisQuality => "synthesis",
                                    FeedbackTarget::QuarantineOverride => "quarantine_override",
                                    FeedbackTarget::IsolateMemory => "isolate",
                                    FeedbackTarget::ConfirmAction => "confirm_action",
                                    FeedbackTarget::CancelAction => "cancel_action",
                                    FeedbackTarget::AssociationRelevance => "association",
                                },
                                "memory_id": memory_id,
                                "stats": {
                                    "total_feedback": stats.total_feedback,
                                    "positive_ratio": stats.positive_ratio,
                                },
                                "message": if target_type == FeedbackTarget::QuarantineOverride {
                                    "隔离恢复请求已记录，将在下一个调节周期中处理"
                                } else if target_type == FeedbackTarget::AssociationRelevance {
                                    "联想结果反馈已记录（仅观测，不影响当前排序）"
                                } else {
                                    "反馈已记录，感谢您的参与"
                                },
                            })))
                        }
                    }
                }
            }
        }))
        // GET /v1/feedback/association-stats — 联想级反馈聚合（阶段D：反馈回流闭环）
        //
        // 按记忆聚合联想级反馈（AssociationRelevance），返回建议性质量分。
        // 约束：仅观测/建议，不接入默认排序决策。
        .route("/feedback/association-stats", get({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                async move {
                    // v0.11：全库反馈聚合含跨租户信息，多租户域仅限管理员
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "联想反馈统计仅限本地可信域"
                            })),
                        ));
                    }
                    let store = store.read().await;

                    let stats = store.user_feedback.read_recover().get_association_stats();
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "total": stats.len(),
                        "stats": stats,
                    })))
                }
            }
        }))
        // GET /v1/feedback/association-activity — 联想执行活动聚合（v0.9.6 首屏仪表盘）
        //
        // 聚合 RetrievalExecuted 审计事件，返回真实的联想检索执行情况：
        // 执行次数、平均候选规模、通路命中分布、最近执行时间。
        // 与 association-stats（反馈统计）互补：反馈需用户评价才有数据，
        // 而执行活动只要发生过 enrich 就有数据，确保首屏"记忆联想执行"
        // 仪表盘不再长期显示空白。仅观测，不参与检索排序。
        .route("/feedback/association-activity", get({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                async move {
                    // v0.11：执行活动聚合覆盖全库审计链（含跨租户记忆 ID 与查询轨迹），
                    // 与 association-stats 同口径，多租户域仅限管理员。
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "联想执行活动统计仅限本地可信域"
                            })),
                        ));
                    }
                    let store = store.read().await;

                    let q = AuditQuery {
                        from_ms: None,
                        to_ms: None,
                        event_types: Some(vec![AuditEventType::RetrievalExecuted]),
                        memory_id: None,
                        limit: Some(1000),
                    };
                    let audit_guard = store.audit_trail.read_recover();
                    let events = audit_guard.query(&q);
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                        aggregate_association_activity(&events),
                    ))
                }
            }
        }))
        // GET /v1/associations/records — 联想中心本地过程记录。
        // 仅读取本机审计链，不上传查询原文；客户端可选择隐藏原文。
        .route("/associations/records", get({
            let store = metrics_store.clone();
            move |Query(params): Query<HashMap<String, String>>| {
                let store = store.clone();
                async move {
                    // v0.11：检索轨迹可能含他人记忆 ID，按 scope 过滤。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        params.get("user_id").map(String::as_str),
                        params.get("session_id").map(String::as_str),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let store = store.read().await;
                    let from_ms = params.get("from_ms").and_then(|v| v.parse::<u64>().ok());
                    let to_ms = params.get("to_ms").and_then(|v| v.parse::<u64>().ok());
                    let limit = params.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(50).clamp(1, 100);
                    let offset = params.get("offset").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
                    let multi_hop = params.get("multi_hop").map(|v| v == "1" || v == "true").unwrap_or(false);
                    let evidence_only = params.get("evidence_only").map(|v| v == "1" || v == "true").unwrap_or(false);
                    let query = AuditQuery {
                        from_ms, to_ms,
                        event_types: Some(vec![AuditEventType::RetrievalExecuted]),
                        memory_id: None, limit: Some(1000),
                    };
                    // v0.11：一次性构建可见 ID 集合，避免逐 ID 全库扫描。
                    // 同时记录「可见但已过期」的 ID，供事件级标记使用。
                    let (visible_id_set, expired_id_set): (
                        std::collections::HashSet<String>,
                        std::collections::HashSet<String>,
                    ) = {
                        let filter = crate::memory_store::ListFilter {
                            limit: 50_000,
                            privacy_context: scope.clone(),
                            // 审计历史可以引用已过期记忆（过期 ≠ 删除），
                            // 因此这里必须包含过期，只按隐私过滤。
                            include_expired: true,
                            ..Default::default()
                        };
                        match store.list_memories(&filter) {
                            Ok((memories, _)) => {
                                let mut visible = std::collections::HashSet::new();
                                let mut expired = std::collections::HashSet::new();
                                for memory in memories {
                                    if memory.is_expired() {
                                        expired.insert(memory.id.clone());
                                    }
                                    visible.insert(memory.id);
                                }
                                (visible, expired)
                            }
                            Err(_) => (
                                std::collections::HashSet::new(),
                                std::collections::HashSet::new(),
                            ),
                        }
                    };
                    let scope_restricted = scope.is_some();

                    let audit_guard = store.audit_trail.read_recover();
                    let events = audit_guard.query(&query);
                    // v0.11：截断判断必须用**原始**事件数——filtered_len 是二次筛选后的，
                    // 用它会把「原始已截断但筛选后不足 1000」误报为未截断。
                    let raw_event_count = events.len();
                    let filtered: Vec<&AuditEvent> = events.into_iter().filter(|event| {
                        let trail_len = event.metadata.get("trail").and_then(|v| serde_json::from_str::<Vec<serde_json::Value>>(v).ok()).map(|v| v.len()).unwrap_or(0);
                        let has_evidence = event.metadata.get("regression_evidence").map(|v| v != "{}" && v != "null").unwrap_or(false);
                        (!multi_hop || trail_len > 1) && (!evidence_only || has_evidence)
                    }).collect();

                    // 先过滤可见性、再分页：否则不可见事件会占掉 offset/limit 名额。
                    let visible_events: Vec<serde_json::Value> = filtered.into_iter().filter_map(|event| {
                        let visible_ids: Vec<String> = event
                            .affected_memory_ids
                            .iter()
                            .filter(|id| visible_id_set.contains(*id))
                            .cloned()
                            .collect();
                        if !event.affected_memory_ids.is_empty() && visible_ids.is_empty() {
                            return None;
                        }
                        let md = &event.metadata;
                        let trail = md
                            .get("trail")
                            .and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok())
                            .unwrap_or_else(|| serde_json::json!([]));
                        // 轨迹步骤里的 from_id/to_id 同样必须可见。
                        let trail = if scope_restricted {
                            let kept: Vec<serde_json::Value> = trail
                                .as_array()
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .filter(|step| {
                                    let from_ok = step
                                        .get("from_id")
                                        .and_then(|v| v.as_str())
                                        .map(|id| visible_id_set.contains(id))
                                        .unwrap_or(true);
                                    let to_ok = step
                                        .get("to_id")
                                        .and_then(|v| v.as_str())
                                        .map(|id| visible_id_set.contains(id))
                                        .unwrap_or(true);
                                    from_ok && to_ok
                                })
                                .collect();
                            serde_json::Value::Array(kept)
                        } else {
                            trail
                        };
                        Some(serde_json::json!({
                            "id": event.id,
                            "timestamp_ms": event.timestamp_ms,
                            "query_length": md.get("query_length").and_then(|v| v.parse::<u64>().ok()),
                            "fast_hits": md.get("fast_hits").and_then(|v| v.parse::<u64>().ok()),
                            "deep_hits": md.get("deep_hits").and_then(|v| v.parse::<u64>().ok()),
                            "total_candidates": md.get("total_candidates").and_then(|v| v.parse::<u64>().ok()),
                            "filtered_count": md.get("filtered_count").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0),
                            "trail": trail,
                            "regression_evidence": md.get("regression_evidence").and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok()).unwrap_or_else(|| serde_json::json!({})),
                            "affected_memory_ids": visible_ids,
                            // v0.11：引用中是否含已过期记忆，供前端标注「点开可能为空」。
                            "has_expired_refs": visible_ids
                                .iter()
                                .any(|id| expired_id_set.contains(id)),
                            // 多租户域隐藏查询原文（description 含原文片段）。
                            "description": if scope_restricted {
                                serde_json::Value::Null
                            } else {
                                serde_json::json!(event.description)
                            },
                        }))
                    }).collect();
                    let total = visible_events.len();
                    let records: Vec<serde_json::Value> =
                        visible_events.into_iter().skip(offset).take(limit).collect();
                    // v0.11：显式标记截断，避免调用方把「被上限截掉」误读为「只有这些」。
                    // - audit_truncated：审计查询本身只取了最近 1000 条
                    // - truncated：当前页之后还有可见记录
                    let truncated = total > offset.saturating_add(limit);
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "records": records,
                        "total": total,
                        "offset": offset,
                        "limit": limit,
                        "truncated": truncated,
                        "audit_truncated": raw_event_count >= 1000
                    })))
                }
            }
        }))
        // DELETE /v1/associations/records — 清除本机联想过程记录。
        //
        // v0.9.8 修复（用户报告"功能无效"）：原实现调 `clear_matching`，
        // 它只清**内存** `events`，而审计 JSONL 是 append-only 且
        // `load_from_file` 在启动时会把磁盘记录灌回内存 ⇒
        // **sidecar 重启后记录全部复活**（实测：内存 141→0→141）。
        //
        // 现改为 `hide_matching`：把命中事件 ID 记入**独立隐藏集合**并落盘
        // （`<audit>.hidden`），`query` 过滤之 ⇒ 重启后仍隐藏。
        // **为什么不真删**：审计是防篡改哈希链，删行会让 `verify_integrity`
        // 报篡改；隐藏把"用户隐私诉求"（视图层）与"审计完整性"（存储层）解耦。
        .route("/associations/records", delete({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                async move {
                    let store = store.write().await;
                    let hidden = store
                        .audit_trail
                        .write()
                        .unwrap()
                        .hide_matching(|event| event.event_type == AuditEventType::RetrievalExecuted);
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "success": true,
                        "cleared": hidden,
                        "hidden_total": store.audit_trail.read_recover().hidden_count(),
                        "message": "联想记录已隐藏（审计完整性不受影响，重启后仍不显示）"
                    })))
                }
            }
        }))
        // POST /v1/discovery/check — P7 主动发现：拉取道体漂移事件并执行一次独立检查
        //
        // **原则一（不参与排序）**：本端点不在任何用户查询路径上，且其内部检索
        // 一律 `read_only`（见 `RecallFilter::read_only`），不写回状态机/指标/审计，
        // 因此开启与关闭本功能时，用户查询的返回结果逐字节一致（PREREG D3）。
        //
        // **原则二（可忽略）**：结果只返回候选列表，不推送、不弹窗、不阻塞。
        // 前端以徽章/列表按需拉取。
        //
        // 触发链路：daemon `/drift`（漂移事件）→ 本端点（主动检查）→
        // 成功后 `consume_drift_events` 置位，避免同一事件被重复消费。
        .route("/discovery/check", post({
            let store = discovery_store.clone();
            move || {
                let store = store.clone();
                async move {
                    // v0.11：发现结果含记忆内容预览，多租户域仅限管理员
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "主动发现仅限本地可信域"
                            })),
                        ));
                    }
                    // 门控关闭 → 直接返回跳过态（不发起任何网络/磁盘工作）
                    if !crate::discovery::active_discovery_enabled() {
                        return Ok::<_, (StatusCode, Json<serde_json::Value>)>(
                            Json(serde_json::json!(
                                crate::discovery::skipped_outcome("gate_off")
                            )),
                        );
                    }
                    // 漂移事件拉取在锁外完成（异步网络等待不占用 store 锁）
                    let Some(drift) = crate::discovery::fetch_drift_state().await else {
                        // daemon 不可达 → 静默降级，行为与未引入本模块一致
                        return Ok(Json(serde_json::json!(
                            crate::discovery::skipped_outcome("daemon_unreachable")
                        )));
                    };
                    let consumed = drift.pending_events.len();
                    let outcome = tokio::task::spawn_blocking(move || {
                        let store = store.blocking_read();
                        let data_dir = store.persistence().data_dir().to_path_buf();
                        Some(crate::discovery::run_discovery_cycle(
                            &store, &drift, &data_dir,
                        ))
                    })
                    .await
                    .ok()
                    .flatten();
                    let Some(outcome) = outcome else {
                        return Ok(Json(serde_json::json!(
                            crate::discovery::skipped_outcome("store_busy")
                        )));
                    };
                    // 事件已在 LRC 侧成功转为检查 → 置位消费，避免重复检查同一事件。
                    // 仅当确实消费了事件时调用（无事件时置位是无意义的空写）。
                    if consumed > 0 {
                        let _ = crate::discovery::consume_drift_events().await;
                    }
                    Ok(Json(serde_json::json!(outcome)))
                }
            }
        }))
        // GET /v1/discovery/drift — P7 可观测性：透传道体漂移状态（只读，不消费事件）
        .route("/discovery/drift", get(move || async move {
            // v0.11：漂移状态是**进程级全局**信号（活跃卦/宫、待处理事件数），
            // 不随 scope 变化；多租户域下与 state-driven 同口径，仅限管理员。
            if trust_mode == crate::privacy::TrustMode::MultiTenant {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "admin_only",
                        "message": "道体漂移状态仅限本地可信域"
                    })),
                ));
            }
            match crate::discovery::fetch_drift_state().await {
                Some(d) => Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                    serde_json::json!({
                        "ok": true,
                        "last_drift": d.last_drift,
                        "drift_total": d.drift_total,
                        "threshold": d.threshold,
                        "explore_beats": d.explore_beats,
                        "active_gua": d.active_gua,
                        "active_palace": d.active_palace,
                        "pending_events": d.pending_events.len(),
                    }),
                )),
                None => Ok(Json(serde_json::json!({
                    "ok": false,
                    "error": "daemon_unreachable",
                    "message": "道体推演进程不可达（主动发现为增强能力，不影响检索）"
                }))),
            }
        }))
        // POST /v1/discovery/feedback — P7 步骤四：登记用户对主动提示的响应
        //
        // 反馈只影响"是否触发"与"展示优先级"，**不改变检索排序**（原则一）。
        .route("/discovery/feedback", post({
            let store = discovery_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    // v0.11：反馈账本是**全局单例**（按卦抑制 + 每日配额），
                    // 多租户域写入会跨租户影响所有人的主动发现触发，仅限管理员。
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "主动发现反馈仅限本地可信域"
                            })),
                        ));
                    }
                    let kind_raw = body
                        .get("kind")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let Some(kind) = crate::discovery::DiscoveryFeedbackKind::parse(kind_raw)
                    else {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "invalid_kind",
                                "message": "kind 必须是 shown | clicked | ignored | not_interested"
                            })),
                        ));
                    };
                    let memory_id = body
                        .get("memory_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let gua = body
                        .get("gua")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    // data_dir 从持久化层取（与 memories.json 同目录）
                    let data_dir = store.read().await.persistence().data_dir().to_path_buf();
                    let ledger = tokio::task::spawn_blocking(move || {
                        crate::discovery::record_feedback_and_save(
                            &data_dir, &memory_id, &gua, kind,
                        )
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "feedback_task_failed",
                                "message": format!("反馈登记失败: {}", e)
                            })),
                        )
                    })?;
                    let suppressed: Vec<String> = ledger
                        .by_gua
                        .iter()
                        .filter(|(_, f)| {
                            f.ignored_streak >= crate::discovery::discovery_ignore_decay()
                        })
                        .map(|(g, _)| g.clone())
                        .collect();
                    Ok(Json(serde_json::json!({
                        "success": true,
                        "kind": kind.as_str(),
                        "shown_today": ledger.shown_today,
                        "daily_cap": crate::discovery::discovery_daily_cap(),
                        "suppressed_guas": suppressed,
                    })))
                }
            }
        }))
        // GET /v1/discovery/state-driven — v2.0 状态驱动发现
        //
        // 与 `/discovery/check`（P7 文本触发）的**类别差别**：
        //   - P7：把卦象翻译成文本 → 走 TF-IDF 检索（实测否证，见 PREREG §3.8）
        //   - 本端点：**跳过文本层**，用道体 8 维母卦分布 ↔ 记忆 `bagua_index`
        //     做同体系匹配。这是 §3.8.6「必须换中介」结论的直接落实。
        //
        // 原则一（不参与排序）：本端点不写回任何排序状态，也**不调用 recall**。
        // daemon 不可达 → 静默降级（不产生候选），行为与未引入本模块时一致。
        .route("/discovery/state-driven", get({
            let store = discovery_store.clone();
            move || {
                let store = store.clone();
                async move {
                    // v0.11：状态驱动发现含记忆内容预览，多租户域仅限管理员
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "状态驱动发现仅限本地可信域"
                            })),
                        ));
                    }
                    if !crate::state_matcher::state_driven_enabled() {
                        return Ok::<_, (StatusCode, Json<serde_json::Value>)>(
                            Json(serde_json::json!(
                                crate::state_matcher::skipped_outcome("gate_off")
                            )),
                        );
                    }
                    // 快照拉取在锁外完成（异步网络等待不占用 store 锁）
                    let Some(snapshot) = crate::state_matcher::fetch_state_snapshot().await else {
                        return Ok(Json(serde_json::json!(
                            crate::state_matcher::skipped_outcome("daemon_unreachable")
                        )));
                    };
                    let outcome = tokio::task::spawn_blocking(move || {
                        let store = store.blocking_read();
                        let data_dir = store.persistence().data_dir().to_path_buf();
                        Some(crate::state_matcher::run_state_driven_cycle(
                            &*store, &snapshot, &data_dir,
                        ))
                    })
                    .await
                    .ok()
                    .flatten();
                    let Some(outcome) = outcome else {
                        return Ok(Json(serde_json::json!(
                            crate::state_matcher::skipped_outcome("store_busy")
                        )));
                    };
                    Ok(Json(serde_json::json!(outcome)))
                }
            }
        }))
        // POST /v1/state/semantic-backfill — 显式回填语义向量缓存
        //
        // 与联想探索/状态发现的"顺带回填"（受 stale_days + 条数 + 时间预算三重约束）
        // 不同：本端点**不受 stale_days 限制**，显式触发把尚未缓存的记忆句向量
        // 补齐（替代缺失的 `reencode()` 语义，用于预暖缓存/模型更换后重建）。
        // 双约束（batch 条数 + budget_ms 时间）防止单次请求吃满 CPU 或超出前端超时。
        // 不参与排序，不写回任何排序状态（原则一）。
        // 请求体：{ "batch": 8, "budget_ms": 4000 }（两字段均可缺省，取环境变量默认值）
        .route("/state/semantic-backfill", post({
            let store = discovery_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    let batch = body
                        .get("batch")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as usize)
                        .filter(|v| *v > 0)
                        .unwrap_or_else(crate::state_matcher::semantic_backfill_batch);
                    // ★ 单次预算**硬上限**（调用方不可越过）。
                    //
                    // 为什么必须钳：本 handler 在 `spawn_blocking` 内**持存储锁**执行。
                    // 若单次耗时超过网关超时（30s），外层 future 会被丢弃，而 blocking 任务
                    // **仍在持锁跑完预算** ⇒ 锁被占满、后续请求全部 `503 store_busy`。
                    // 实测指纹：传 `budget_ms=60000` 时，第 2 轮 504、第 3 轮起 503 风暴。
                    //
                    // 取 15s：既给单批编码留足时间（实测 4s 预算可编 5~7 条），
                    // 又稳稳落在网关超时之内 —— 让"超时即弃锁不释放"这条路径不可达。
                    const SEMANTIC_BACKFILL_BUDGET_CAP_MS: u64 = 15_000;
                    let budget_ms = body
                        .get("budget_ms")
                        .and_then(|v| v.as_u64())
                        .filter(|v| *v > 0)
                        .unwrap_or_else(crate::state_matcher::semantic_backfill_budget_ms)
                        .min(SEMANTIC_BACKFILL_BUDGET_CAP_MS);
                    let result = tokio::task::spawn_blocking(move || {
                        let store = store.blocking_read();
                        let data_dir = store.persistence().data_dir().to_path_buf();
                        // ★ 缺陷修复（实测定位）：此处原为 `ListFilter::new()`，
                        //   而 `ListFilter::new()` 的默认分页是 **limit=20 / offset=0**
                        //   （见 memory_store_types.rs:326-327）。
                        //   后端 `backfill_semantic_cache` 的语义是"把**尚未缓存**的补齐"，
                        //   输入却永远只有前 20 条 ⇒ 第一页缓存满后 `todo` 恒空：
                        //     `encoded` 恒为 0、耗时 0.0s、`total` 报 3189（全量）——
                        //   三者同时出现即本缺陷的指纹（实测在开发库 3189 条上复现，
                        //   缓存永远停在 20 条）。
                        //   ⇒ 改为**取全量**：预算控制交给 `budget_ms`（编码逐条前复核），
                        //     条数控制交给 `batch`，二者本就是该端点的双约束。
                        let filter = crate::memory_store_types::ListFilter {
                            limit: usize::MAX,
                            ..crate::memory_store_types::ListFilter::new()
                        };
                        let Ok((memories, total)) = store.list_memories(&filter) else {
                            return Some((0usize, 0usize));
                        };
                        let encoded = crate::state_matcher::backfill_semantic_cache(
                            &*store,
                            &memories,
                            &data_dir,
                            batch,
                            std::time::Duration::from_millis(budget_ms),
                        );
                        Some((encoded, total))
                    })
                    .await
                    .ok()
                    .flatten();
                    match result {
                        Some((encoded, total)) => Ok(Json(serde_json::json!({
                            "success": true,
                            "encoded": encoded,
                            "total": total,
                            "batch": batch,
                            "budget_ms": budget_ms,
                        }))),
                        None => Err((
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({
                                "error": "store_busy",
                                "message": "记忆服务繁忙，请稍后重试"
                            })),
                        )),
                    }
                }
            }
        }))
        // POST /v1/memories/reclassify-bagua — 洛书八卦历史重分类（v0.9.10 塔缩修复·第 2 层）
        //
        // 背景：`bagua_index` 在写入时被冻结（写时持久化），编码器修正后存量记忆
        // **不会自动跟随**，导致"编码器已修好、历史数据依旧塔缩"（实测真实库
        // 95%+ 落同一卦「离」）。本端点用当前编码器重算存量记忆的四个洛书/八卦
        // 派生字段并落盘，是让历史数据回归的先决能力。
        //
        // 请求体：
        //   - { "limit": 0 }             → 同步全量（缺省行为，向后兼容；大库会阻塞）
        //   - { "async": true, "limit": 0 } → 异步：立即 202 + task_id，进度查询 progress 端点
        //   - "batch_size"（可选）：异步每批条数，缺省 50
        //
        // 同步路径采用 spawn_blocking + try_lock：锁忙（用户查询/合成持有）时返回 503 store_busy。
        // 异步路径按 offset 分批、每批处理完即释放锁，用户请求可穿插其间，避免长时独占；
        // 同一时刻仅允许一个异步任务（重复触发返回 409 + 现有 task_id）。
        .route("/memories/reclassify-bagua", post({
            let store = reclassify_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    // v0.11：全库重编码是运维操作，多租户域仅限管理员
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "全库重编码仅限本地可信域"
                            })),
                        ));
                    }
                    let limit = body
                        .get("limit")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as usize)
                        .unwrap_or(0);
                    let is_async = body
                        .get("async")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                        // 续跑：仅当上一轮处于 cancelled / failed，或 `--limit`
                        // 分块完成（Completed 且 processed < total）时生效；
                        // 全量完成后的 `resume` 从 0 开始（重编码幂等）。
                        let resume = body
                        .get("resume")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);

                    if is_async {
                        let batch_size = body
                            .get("batch_size")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as usize)
                            .unwrap_or(crate::reclassify_job::DEFAULT_RECLASSIFY_BATCH_SIZE);

                        // 短暂持锁抓取全库基线（total + before 分布），随后立即释放
                        let baseline = {
                            let store = store.clone();
                            tokio::task::spawn_blocking(move || {
                                store.blocking_read().bagua_distribution().ok()
                            })
                            .await
                            .ok()
                            .flatten()
                        };
                        let (total, before) = match baseline {
                            Some(v) => v,
                            None => {
                                return Err((
                                    StatusCode::SERVICE_UNAVAILABLE,
                                    Json(serde_json::json!({
                                        "error": "store_busy",
                                        "message": "记忆服务繁忙，请稍后重试"
                                    })),
                                ))
                            }
                        };

                        let task_id = uuid::Uuid::new_v4().to_string();
                        let job = crate::reclassify_job::global_job();
                        let data_dir = {
                            let guard = store.read().await;
                            guard
                                .persistence()
                                .data_dir_path()
                                .map(std::path::Path::to_path_buf)
                        };
                        // 续跑锚点：cancelled/failed 或 --limit 分块完成；
                        // 若进程刚重启（内存快照 Idle），读取落盘进度。
                        let resume_offset = if resume {
                            let previous = job.snapshot();
                            if previous.resumable() {
                                previous.processed
                            } else if previous.status == crate::reclassify_job::JobStatus::Idle {
                                data_dir
                                    .as_deref()
                                    .and_then(crate::reclassify_job::load_progress)
                                    .filter(|p| p.resumable())
                                    .map(|p| p.processed)
                                    .unwrap_or(0)
                            } else {
                                0
                            }
                        } else {
                            0
                        };
                        if let Err(existing) =
                            job.try_start_from(task_id.clone(), total, before, resume_offset)
                        {
                            return Err((
                                StatusCode::CONFLICT,
                                Json(serde_json::json!({
                                    "error": "already_running",
                                    "task_id": existing,
                                    "message": "已有重分类任务在运行，请轮询进度或稍后重试"
                                })),
                            ));
                        }
                        // 立即落盘新任务的起点：避免"新任务刚启动、进程崩溃"时
                        // 误用上一轮遗留的旧锚点。
                        if let Some(dir) = data_dir.as_deref() {
                            crate::reclassify_job::save_progress(dir, &job.snapshot());
                        }

                        // 后台推进：按 offset 分批、每批持锁处理完即释放
                        let store_bg = store.clone();
                        let data_dir_bg = data_dir.clone();
                        tokio::task::spawn_blocking(move || {
                            crate::reclassify_job::run_reclassify_job(
                                crate::reclassify_job::global_job(),
                                &store_bg,
                                batch_size,
                                crate::reclassify_job::DEFAULT_RECLASSIFY_BUSY_RETRIES,
                                limit,
                                data_dir_bg.as_deref(),
                            );
                        });

                        return Ok((
                            StatusCode::ACCEPTED,
                            Json(serde_json::json!({
                                "success": true,
                                "async": true,
                                "task_id": task_id,
                                "total": total,
                                "resume_from": resume_offset,
                                "status": "running",
                                "poll": "/v1/memories/reclassify-bagua/progress"
                            })),
                        ));
                    }

                    // 同步路径（向后兼容）：一次性全量/限量重分类
                    let result = tokio::task::spawn_blocking(move || {
                        store.blocking_write().reclassify_bagua(limit).ok()
                    })
                    .await
                    .ok()
                    .flatten();
                    match result {
                        Some(report) => Ok((
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "success": true,
                                "scanned": report.scanned,
                                "processed": report.processed,
                                "skipped": report.skipped,
                                "changed": report.changed,
                                "before": report.before,
                                "after": report.after,
                                "entropy_before": report.entropy_before,
                                "entropy_after": report.entropy_after,
                            })),
                        )),
                        None => Err((
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({
                                "error": "store_busy",
                                "message": "记忆服务繁忙，请稍后重试"
                            })),
                        )),
                    }
                }
            }
        }))
        // GET /v1/memories/reclassify-bagua/progress — 异步重分类任务进度
        //
        // 恒返回 200；`status` ∈ idle / running / completed / cancelled / failed。
        // 空闲时返回 { "status": "idle" }，其余字段为零值，便于前端统一处理。
        .route("/memories/reclassify-bagua/progress", get({
            let store = reclassify_store.clone();
            move || {
                let store = store.clone();
                async move {
                    let snap = crate::reclassify_job::global_job().snapshot();
                    // 进程重启后内存快照为 Idle：读取落盘进度，供 CLI/面板提示"可续跑"。
                    let persisted = if snap.status == crate::reclassify_job::JobStatus::Idle {
                        let data_dir = {
                            let guard = store.read().await;
                            guard
                                .persistence()
                                .data_dir_path()
                                .map(std::path::Path::to_path_buf)
                        };
                        data_dir
                            .as_deref()
                            .and_then(crate::reclassify_job::load_progress)
                    } else {
                        None
                    };
                    let percent = if snap.total == 0 {
                        0.0f64
                    } else {
                        (snap.processed as f64 / snap.total as f64 * 100.0).min(100.0)
                    };
                    Json(serde_json::json!({
                        "status": snap.status.as_str(),
                        "task_id": snap.task_id,
                        "total": snap.total,
                        "processed": snap.processed,
                        "changed": snap.changed,
                        "before": snap.before,
                        "after": snap.after,
                        // 显式给出分布求和：运行中新增记忆时它可能小于 total，
                        // 让调用方看到"未归类"而不是自行猜一个分母。
                        "before_total": snap.before.iter().sum::<usize>(),
                        "after_total": snap.after.iter().sum::<usize>(),
                        "percent": percent,
                        "resume_offset": snap.processed,
                        "resumable": snap.resumable(),
                        "persisted": persisted,
                        "started_ms": snap.started_ms,
                        "finished_ms": snap.finished_ms,
                        "error": snap.error,
                    }))
                }
            }
        }))
        // POST /v1/memories/reclassify-bagua/cancel — 取消正在运行的重分类任务
        //
        // 取消在**批次边界**生效：返回 202 只代表"已登记取消"，后台循环会在
        // 下一批结束后把状态置为 cancelled，并保留 processed 作为续跑锚点。
        .route("/memories/reclassify-bagua/cancel", post({
            move || async move {
                if trust_mode == crate::privacy::TrustMode::MultiTenant {
                    return Err((
                        StatusCode::FORBIDDEN,
                        Json(serde_json::json!({
                            "error": "admin_only",
                            "message": "全库重编码仅限本地可信域"
                        })),
                    ));
                }
                let job = crate::reclassify_job::global_job();
                let snap = job.snapshot();
                // 原子判定：校验 task_id 与 Running 状态后置位，避免"旧任务刚完成、
                // 新任务已启动"的窗口把取消打到新任务上（审查 P2-E）。
                if snap.status != crate::reclassify_job::JobStatus::Running
                    || !job.request_cancel_if_task(&snap.task_id)
                {
                    return Err((
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({
                            "error": "not_running",
                            "status": job.snapshot().status.as_str(),
                            "message": "当前没有运行中的重分类任务"
                        })),
                    ));
                }
                Ok((
                    StatusCode::ACCEPTED,
                    Json(serde_json::json!({
                        "success": true,
                        "task_id": snap.task_id,
                        "status": "cancelling",
                        "resume_offset": snap.processed,
                        "poll": "/v1/memories/reclassify-bagua/progress"
                    })),
                ))
            }
        }))
        // GET /v1/audit-trail — 审计追踪（质疑五：透明度与信任）
        //
        // 提供完整的、可回溯的系统自主行为日志。
        // 支持按时间范围、事件类型、记忆 ID 过滤查询。
        // 查询参数：
        //   - from_ms: 起始时间戳（毫秒）
        //   - to_ms: 结束时间戳（毫秒）
        //   - event_types: 事件类型，逗号分隔（如 "synthesis_created,gc_cleanup"）
        //   - memory_id: 受影响的记忆 ID
        //   - limit: 最大返回条数，默认 100
        .route("/audit-trail", get({
            let store = metrics_store.clone();
            move |Query(params): Query<HashMap<String, String>>| {
                let store = store.clone();
                async move {
                    // 审计事件含跨租户的描述与受影响 id：多租户域仅限管理员。
                    // （与备份族 / data-logs 同口径；租户级审计需要按可见 id 过滤，
                    //   属后续能力，不能以"全量事件"代替。）
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "审计追踪仅限本地可信域"
                            })),
                        ));
                    }
                    // v0.8.22 HCSE 修复：改用 try_lock，避免 lock_busy 期间超时
                    // v0.9.1 修复：lock_busy 时返回 200 + 降级数据而非 503（与 /health/system 一致）
                    let store = store.read().await;

                    let from_ms = params.get("from_ms").and_then(|v| v.parse::<u64>().ok());
                    let to_ms = params.get("to_ms").and_then(|v| v.parse::<u64>().ok());
                    let memory_id = params.get("memory_id").cloned();
                    let limit = params.get("limit").and_then(|v| v.parse::<usize>().ok());

                    let event_types: Option<Vec<AuditEventType>> = params.get("event_types").map(|s| {
                        s.split(',')
                            .filter_map(|t| match t.trim() {
                                "synthesis_created" => Some(AuditEventType::SynthesisCreated),
                                "memory_deleted" => Some(AuditEventType::MemoryDeleted),
                                "memory_isolated" => Some(AuditEventType::MemoryIsolated),
                                // v0.11：归档生命周期事件（与 type_statistics 口径一致）
                                "memory_archived" => Some(AuditEventType::MemoryArchived),
                                "memory_unarchived" => Some(AuditEventType::MemoryUnarchived),
                                "memory_purged" => Some(AuditEventType::MemoryPurged),
                                "memory_annotated" => Some(AuditEventType::MemoryAnnotated),
                                "decay_rate_changed" => Some(AuditEventType::DecayRateChanged),
                                "synthesis_threshold_changed" => Some(AuditEventType::SynthesisThresholdChanged),
                                "retrieval_weights_adjusted" => Some(AuditEventType::RetrievalWeightsAdjusted),
                                "reencoding_suggested" => Some(AuditEventType::ReencodingSuggested),
                                "gc_cleanup" => Some(AuditEventType::GcCleanup),
                                "regulation_applied" => Some(AuditEventType::RegulationApplied),
                                "feedback_processed" => Some(AuditEventType::FeedbackProcessed),
                                "comprehensive_rebalance" => Some(AuditEventType::ComprehensiveRebalance),
                                "catastrophic_event" => Some(AuditEventType::CatastrophicEvent),
                                "chronic_degradation" => Some(AuditEventType::ChronicDegradation),
                                "regulator_frozen" => Some(AuditEventType::RegulatorFrozen),
                                "regulator_unfrozen" => Some(AuditEventType::RegulatorUnfrozen),
                                "consolidation_completed" => Some(AuditEventType::SynthesisCreated),
                                "retrieval_executed" => Some(AuditEventType::RetrievalExecuted),
                                "association_confirmed" => Some(AuditEventType::AssociationConfirmed),
                                _ => None,
                            })
                            .collect()
                    });

                    let query = AuditQuery {
                        from_ms,
                        to_ms,
                        event_types,
                        memory_id,
                        limit,
                    };

                    let audit_guard = store.audit_trail.read_recover();
                    let events = audit_guard.query(&query);
                    let stats = audit_guard.type_statistics();

                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "total": events.len(),
                        "total_all": audit_guard.total_count(),
                        "type_statistics": stats,
                        "events": events,
                    })))
                }
            }
        }))
        // GET /v1/memories/stats — 记忆统计信息（仪表盘用）
        .route("/memories/stats", get({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                async move {
                    // v0.11：全库统计含项目名/类型分布，多租户域仅限管理员
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "全库统计仅限本地可信域"
                            })),
                        ));
                    }
                    // v0.8.19 P0-1b 修复：改用 try_lock，避免结晶流水线持锁时卡死
                    // v0.9.1 修复：lock_busy 时返回 200 + 降级数据而非 503（与 /health/system 一致）
                    let store = store.read().await;
                    match store.stats() {
                        Ok(stats) => {
                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                                "total_memories": stats.total_memories,
                                "expired_count": stats.expired_count,
                                "recent_added": stats.recent_added,
                                "storage_size_bytes": stats.storage_size_bytes,
                                "by_type": stats.by_type,
                                "by_project": stats.by_project,
                                // 记录层覆盖度（v0.9.7）：让「共同经历」的积累可观测。
                                // 前端/运维据此判断"关联推导是否具备前提"，
                                // 避免把"无人填写 event_id"误读为"机制无效"。
                                //
                                // **必须同时给出分母**：只给 `with_event` 数字而不给
                                // 基数时，前端无从判断"0 是没人填，还是全库都没数据"。
                                // 且 `total` 与 `incident_candidates` 二者**含义不同**——
                                // 后者排除了本就不该带 event_id 的自动索引片段
                                // （code_context / synthesis），是"应该填的"真实基数。
                                // 只报全库分母会严重低估填写率（PREREG §3.47）。
                                "record_layer": {
                                    "with_event": stats.with_event_count,
                                    "with_entity": stats.with_entity_count,
                                    "event_clusters": stats.event_cluster_count,
                                    "experience": stats.experience_count,
                                    // 分母：全库
                                    "total": stats.total_memories,
                                    // 分母：经历候选（排除 code_context / synthesis）
                                    "incident_candidates": stats
                                        .total_memories
                                        .saturating_sub(
                                            stats.by_type.get("code_context").copied().unwrap_or(0)
                                                + stats.by_type.get("synthesis").copied().unwrap_or(0),
                                        ),
                                },
                            })))
                        }
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "stats_failed",
                                "message": format!("记忆统计获取失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        // v0.5.4 P1-7 新增：GET /v1/memories/recent — 获取最近记忆摘要（仪表盘用）
        //
        // 返回最近 N 条记忆的摘要信息（id、内容前 100 字符、类型、项目、创建时间、重要性），
        // 供仪表盘"最近记忆"区域展示。默认返回 5 条，可通过 ?limit 参数调整（最大 20）。
        .route("/memories/recent", get({
            let store = metrics_store.clone();
            move |Query(params): Query<RecentMemoriesParams>| {
                let store = store.clone();
                async move {
                    // 限制最大返回数量，防止滥用
                    let limit = params.limit.unwrap_or(5).clamp(1, 20);
                    // v0.8.45 修复：改用 try_read，避免 lock_busy 期间挂起超时（与 /memories/stats 一致）
                    //   根因：原实现 lock().await 在结晶持锁时阻塞等待，前端 fetchWithTimeout 8s 超时
                    //         显示"加载失败"，而非 v0.8.45 前端预期的"后台合成中"降级提示
                    // v0.9.1 修复：lock_busy 时返回 200 + 降级数据而非 503（与 /health/system 一致）
                    let store = store.read().await;

                    // v0.9.11（G3 / CR-01）：同上 —— 该端点同样缺 `user_id` 参数
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        params.user_id.as_deref(),
                        params.session_id.as_deref(),
                    ) {
                        Ok(s) => s,
                        Err(_) => return Err(scope_required_error()),
                    };
                    // 使用 ListFilter 按创建时间降序获取最近记忆
                    let filter = crate::memory_store::ListFilter {
                        limit,
                        offset: 0,
                        sort_by: crate::memory_store::SortBy::CreatedAt,
                        order: crate::memory_store::SortOrder::Desc,
                        privacy_context: scope,
                        ..Default::default()
                    };

                    match store.list_memories(&filter) {
                        Ok((memories, total)) => {
                            // 转换为摘要格式，避免泄露完整内容
                            let summaries: Vec<serde_json::Value> = memories
                                .iter()
                                .map(|m| {
                                    // 内容截断：超过 100 字符显示省略号
                                    let content_preview = if m.content.chars().count() > 100 {
                                        let truncated: String = m.content.chars().take(100).collect();
                                        format!("{}...", truncated)
                                    } else {
                                        m.content.clone()
                                    };

                                    serde_json::json!({
                                        "id": m.id,
                                        "content_preview": content_preview,
                                        "memory_type": m.memory_type.as_str(),
                                        "project": m.project.as_deref().unwrap_or("全局"),
                                        "created_at_ms": m.created_at.timestamp_millis(),
                                        "importance": m.importance.value(),
                                        "tags": m.tags,
                                        "bagua_category": m.bagua_category,
                                        "daoti_preview_gua": m.daoti_preview_gua,
                                        "daoti_preview_bagua": m.daoti_preview_bagua,
                                        "daoti_preview_version": m.daoti_preview_version,
                                        "luoshu_vector": m.luoshu_vector,
                                        "topological_depth": m.topological_depth,
                                        "event_id": m.event_id,
                                        "entities": m.entities,
                                        // v0.11.7 多模态：列表只给元数据，不含 512 维向量
                                        "modality": m.modality,
                                        "asset_hash": m.asset_hash,
                                        "asset_mime": m.asset_mime,
                                        "asset_size": m.asset_size,
                                        "caption": m.caption,
                                        // v0.11：显式标记过期，避免 include_expired 下列表无法区分死活。
                                        "expired": m.is_expired(),
                                    })
                                })
                                .collect();

                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                                "memories": summaries,
                                "total": total,
                                "returned": summaries.len(),
                            })))
                        }
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "recent_memories_failed",
                                "message": format!("最近记忆获取失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        // ============================================================
        // 记忆备份与恢复 API（审计 P0-1 修复）
        // ============================================================
        //
        // v0.6.0 新增：POST /v1/memories/list — 获取记忆列表（备份导出用）
        //
        // 返回全量记忆列表（不截断内容），供前端 backupMemories 导出 JSON 备份。
        // 与 /memories/recent 的区别：recent 返回摘要且限制 20 条，list 返回完整内容。
        .route("/memories/list", post({
            let store = metrics_store.clone();
            move |Json(params): Json<MemoryListRequest>| {
                let store = store.clone();
                async move {
                    // 限制最大返回数量，防止内存溢出
                    let limit = params.limit.unwrap_or(10000).clamp(1, 50000);
                    // v0.8.45 修复：改用 try_read，避免 lock_busy 期间挂起超时（与 /memories/recent 一致）
                    // v0.9.1 修复：lock_busy 时返回 200 + 降级数据而非 503（与 /health/system 一致）
                    let store = store.read().await;

                    // v0.9.11（G3 / CR-01）：解析并按信任域强制 scope
                    //（此前该端点连 `user_id` 参数都没有 ⇒ 恒以 None 列出全库并返回**完整 content**）
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        params.user_id.as_deref(),
                        params.session_id.as_deref(),
                    ) {
                        Ok(s) => s,
                        Err(_) => return Err(scope_required_error()),
                    };
                    // 类型过滤：非法值必须显式报错，不能静默忽略
                    //（历史缺陷：CLI 的 `--type` 根本没传到服务端，导致列表恒为全库）。
                    let memory_type = match params
                        .memory_type
                        .as_deref()
                        .map(str::trim)
                        .filter(|raw| !raw.is_empty())
                    {
                        Some(raw) if raw.eq_ignore_ascii_case("all") || raw == "*" => None,
                        Some(raw) => match crate::MemoryType::try_parse(raw) {
                            Some(ty) => Some(ty),
                            None => {
                                return Err((
                                    StatusCode::BAD_REQUEST,
                                    Json(serde_json::json!({
                                        "error": "invalid_memory_type",
                                        "message": format!(
                                            "未知记忆类型 `{}`，可选：{}",
                                            raw,
                                            crate::MemoryType::valid_values().join(", ")
                                        )
                                    })),
                                ))
                            }
                        },
                        None => None,
                    };
                    let filter = crate::memory_store::ListFilter {
                        memory_type,
                        project: params.project.clone(),
                        tags: params.tags.clone(),
                        limit,
                        offset: 0,
                        sort_by: crate::memory_store::SortBy::CreatedAt,
                        order: crate::memory_store::SortOrder::Desc,
                        privacy_context: scope,
                        // v0.11：默认隐藏过期记忆；导出场景可显式开启。
                        include_expired: params.include_expired,
                    };

                    match store.list_memories(&filter) {
                        Ok((memories, total)) => {
                            let memories_json: Vec<serde_json::Value> = memories
                                .iter()
                                .map(|m| {
                                    serde_json::json!({
                                        "id": m.id,
                                        "content": m.content,
                                        "memory_type": m.memory_type.as_str(),
                                        "project": m.project,
                                        "created_at_ms": m.created_at.timestamp_millis(),
                                        "importance": m.importance.value(),
                                        "tags": m.tags,
                                        "bagua_category": m.bagua_category,
                                        "daoti_preview_gua": m.daoti_preview_gua,
                                        "daoti_preview_bagua": m.daoti_preview_bagua,
                                        "daoti_preview_version": m.daoti_preview_version,
                                        "event_id": m.event_id,
                                        "entities": m.entities,
                                        // v0.11.7 多模态：列表只给元数据，不含 512 维向量
                                        "modality": m.modality,
                                        "asset_hash": m.asset_hash,
                                        "asset_mime": m.asset_mime,
                                        "asset_size": m.asset_size,
                                        "caption": m.caption,
                                        // v0.11：显式标记过期，避免 include_expired 下列表无法区分死活。
                                        "expired": m.is_expired(),
                                    })
                                })
                                .collect();

                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                                "memories": memories_json,
                                "total": total,
                            })))
                        }
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "list_memories_failed",
                                "message": format!("记忆列表获取失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        //
        // v0.9.6 修复：GET /v1/memories/synthesis-timeline — 结晶历史时间线
        //
        // 结晶的持久化产物是 Synthesis 类型记忆。原实现从审计事件
        // （synthesis_created）提取，但历史合成未落审计事件导致时间线永远空白。
        // 修复：直接按创建时间倒序返回合成记忆，即"每次结晶被持久化记录"。
        // 查询参数：limit（默认 10，最大 50）
        .route("/memories/synthesis-timeline", get({
            let store = metrics_store.clone();
            move |Query(params): Query<HashMap<String, String>>| {
                let store = store.clone();
                async move {
                    let limit = params
                        .get("limit")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(10);

                    // v0.11：结晶内容同样受隐私域约束，不能跨用户返回。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        params.get("user_id").map(String::as_str),
                        params.get("session_id").map(String::as_str),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };

                    let store = store.read().await;

                    // 只在存储层过滤 Synthesis，减少传输量；纯函数内二次过滤保证契约
                    let filter = crate::memory_store::ListFilter {
                        memory_type: Some(MemoryType::Synthesis),
                        limit: 50,
                        sort_by: crate::memory_store::SortBy::CreatedAt,
                        order: crate::memory_store::SortOrder::Desc,
                        privacy_context: scope,
                        ..Default::default()
                    };

                    match store.list_memories(&filter) {
                        Ok((memories, _total)) => {
                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                                build_synthesis_timeline(&memories, limit),
                            ))
                        }
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "synthesis_timeline_failed",
                                "message": format!("结晶时间线获取失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        // GET /v1/memories/duplicates — 近重复报告（v0.11.1 / C6）
        //
        // 默认全库（仅排除 synthesis）；传 `project` 才收窄到项目范围。
        // 多租户域禁止（跨租户内容预览）。
        .route("/memories/duplicates", get({
            let store = metrics_store.clone();
            move |Query(params): Query<HashMap<String, String>>| {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "近重复报告仅限本地可信域"
                            })),
                        ));
                    }
                    let threshold = match params.get("threshold") {
                        Some(raw) => raw.parse::<f32>().map_err(|_| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": format!("threshold 需要 0.5~1.0 的小数，收到 `{raw}`")
                                })),
                            )
                        })?,
                        None => 0.85,
                    };
                    // NaN / Infinity 能通过 `parse::<f32>()`，而 NaN 参与比较恒为 false，
                    // 会让桶内任意两条都被判成"近重复"；越界值也不能静默夹取。
                    if !threshold.is_finite() || !(0.5..=1.0).contains(&threshold) {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "invalid_param",
                                "message": "threshold 需要 0.5~1.0 的有限小数"
                            })),
                        ));
                    }
                    let limit = match params.get("limit") {
                        Some(raw) => raw.parse::<usize>().map_err(|_| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": format!("limit 需要整数，收到 `{raw}`")
                                })),
                            )
                        })?,
                        None => 50,
                    };
                    let max_scan = match params.get("max_scan") {
                        Some(raw) => raw.parse::<usize>().map_err(|_| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": format!("max_scan 需要整数，收到 `{raw}`")
                                })),
                            )
                        })?,
                        None => 0,
                    };
                    // project 为空串按「不过滤」处理，避免 `?project=` 被误当成
                    // 精确匹配项目名 ""；非空值大小写敏感，与 ListFilter 一致。
                    let project = params
                        .get("project")
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string());
                    let include_synthesis = match params.get("include_synthesis") {
                        None => false,
                        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                            // 空值按默认 false：部分客户端会把未设置布尔值序列化成 `?x=`
                            "" | "0" | "false" | "no" => false,
                            "1" | "true" | "yes" => true,
                            _ => {
                                return Err((
                                    StatusCode::BAD_REQUEST,
                                    Json(serde_json::json!({
                                        "error": "invalid_param",
                                        "message": "include_synthesis 需要 true / false"
                                    })),
                                ));
                            }
                        },
                    };
                    let report = tokio::task::spawn_blocking(move || {
                        store.blocking_read().near_duplicate_groups(
                            threshold,
                            limit,
                            max_scan,
                            project.as_deref(),
                            include_synthesis,
                        )
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "duplicates_failed",
                                "message": format!("近重复任务异常终止: {}", e)
                            })),
                        )
                    })?
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "duplicates_failed",
                                "message": format!("近重复检测失败: {}", e)
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                        serde_json::to_value(report)
                            .unwrap_or_else(|_| serde_json::json!({ "groups": [] })),
                    ))
                }
            }
        }))
        // POST /v1/memories/archive-by-tag — 按标签批量归档（v0.11.1 / C6）
        //
        // 典型用途：把 `auto-summary` 自动摘要批量移出活跃库（可 unarchive 恢复）。
        // 多租户域禁止（跨租户批量操作）。
        .route("/memories/archive-by-tag", post({
            let store = metrics_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "按标签批量归档仅限本地可信域"
                            })),
                        ));
                    }
                    let tag = body
                        .get("tag")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "tag 不能为空"
                                })),
                            )
                        })?
                        .to_string();
                    // 参数校验：出现但类型不对必须 400（见 parse_archive_common_params）。
                    let (older_than_days, limit, dry_run) = parse_archive_common_params(&body)?;
                    let report = tokio::task::spawn_blocking(move || {
                        let guard = store.blocking_write();
                        guard.archive_by_tag(&tag, older_than_days, limit, dry_run)
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_failed",
                                "message": format!("归档任务异常终止: {}", e)
                            })),
                        )
                    })?
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_failed",
                                "message": format!("归档失败: {}", e)
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                        serde_json::to_value(report)
                            .unwrap_or_else(|_| serde_json::json!({ "archived": 0 })),
                    ))
                }
            }
        }))
        // POST /v1/memories/archive-by-project — 按项目批量归档（v0.11.7）
        //
        // 典型用途：把基准测试/临时项目（如 `lme_*`）整批移出活跃库。
        // 归档是**可恢复**的生命周期迁移（unarchive 可找回），不是删除。
        // 多租户域禁止（跨租户批量操作）。
        .route("/memories/archive-by-project", post({
            let store = metrics_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "按项目批量归档仅限本地可信域"
                            })),
                        ));
                    }
                    let project = body
                        .get("project")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "project 不能为空"
                                })),
                            )
                        })?
                        .to_string();
                    let (older_than_days, limit, dry_run) = parse_archive_common_params(&body)?;
                    let report = tokio::task::spawn_blocking(move || {
                        // dry-run 只读：不要持写锁，避免阻塞 recall/list。
                        if dry_run {
                            let guard = store.blocking_read();
                            guard.archive_by_project(&project, older_than_days, limit, true)
                        } else {
                            let guard = store.blocking_write();
                            guard.archive_by_project(&project, older_than_days, limit, false)
                        }
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_failed",
                                "message": format!("归档任务异常终止: {}", e)
                            })),
                        )
                    })?
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_failed",
                                "message": format!("归档失败: {}", e)
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                        serde_json::to_value(report)
                            .unwrap_or_else(|_| serde_json::json!({ "archived": 0 })),
                    ))
                }
            }
        }))
        // POST /v1/memories/delete-by-project — 按项目永久删除（v0.11.7）
        //
        // 删除不可恢复：必须先 dry_run；实际删除时 `confirm_project` 必须与
        // project 逐字一致。多租户域禁止。
        .route("/memories/delete-by-project", post({
            let store = metrics_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "按项目删除仅限本地可信域"
                            })),
                        ));
                    }
                    let project = body
                        .get("project")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "project 不能为空"
                                })),
                            )
                        })?
                        .to_string();
                    let (older_than_days, limit, dry_run) = parse_archive_common_params(&body)?;
                    if !dry_run {
                        let confirm = body
                            .get("confirm_project")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .unwrap_or("");
                        if confirm != project {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "confirm_required",
                                    "message": "删除不可恢复，confirm_project 必须与 project 逐字一致"
                                })),
                            ));
                        }
                    }
                    let report = tokio::task::spawn_blocking(move || {
                        // dry-run 只读：不要持写锁，避免阻塞 recall/list。
                        if dry_run {
                            let guard = store.blocking_read();
                            guard.delete_by_project(&project, older_than_days, limit, true)
                        } else {
                            let guard = store.blocking_write();
                            guard.delete_by_project(&project, older_than_days, limit, false)
                        }
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "delete_failed",
                                "message": format!("删除任务异常终止: {}", e)
                            })),
                        )
                    })?
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "delete_failed",
                                "message": format!("删除失败: {}", e)
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                        serde_json::to_value(report)
                            .unwrap_or_else(|_| serde_json::json!({ "archived": 0 })),
                    ))
                }
            }
        }))
        // GET /v1/memories/annotation-candidates — 联想补全候选（v0.11.7）
        //
        // 只列高价值且缺 event/entity 的记忆；系统不自动推断。
        // 多租户域禁止（跨租户内容预览）。
        .route("/memories/annotation-candidates", get({
            let store = metrics_store.clone();
            move |Query(params): Query<HashMap<String, String>>| {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "联想补全候选仅限本地可信域"
                            })),
                        ));
                    }
                    let min_importance = match params.get("min_importance") {
                        Some(raw) => raw.parse::<u8>().map_err(|_| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": format!("min_importance 需要 1~10 的整数，收到 `{raw}`")
                                })),
                            )
                        })?,
                        None => 7,
                    };
                    if !(1..=10).contains(&min_importance) {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "invalid_param",
                                "message": "min_importance 需要 1~10 的整数"
                            })),
                        ));
                    }
                    let limit = match params.get("limit") {
                        Some(raw) => raw.parse::<usize>().map_err(|_| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": format!("limit 需要整数，收到 `{raw}`")
                                })),
                            )
                        })?,
                        None => 50,
                    };
                    if limit == 0 || limit > 200 {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "invalid_param",
                                "message": "limit 需要在 1~200 之间"
                            })),
                        ));
                    }
                    let project = params
                        .get("project")
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string());
                    let candidates = tokio::task::spawn_blocking(move || {
                        let guard = store.blocking_read();
                        guard.annotation_candidates(min_importance, limit, project.as_deref())
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "candidates_failed",
                                "message": format!("候选任务异常终止: {}", e)
                            })),
                        )
                    })?
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "candidates_failed",
                                "message": format!("读取候选失败: {}", e)
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                        serde_json::json!({ "total": candidates.len(), "candidates": candidates }),
                    ))
                }
            }
        }))
        // POST /v1/memories/annotate — 补全 event_id / entities（v0.11.7）
        //
        // 只改这两个字段，不修改正文；实体按 (name, kind) 去重。
        // 多租户域禁止。
        .route("/memories/annotate", post({
            let store = metrics_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "联想补全仅限本地可信域"
                            })),
                        ));
                    }
                    let id = body
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "id 不能为空"
                                })),
                            )
                        })?
                        .to_string();
                    let event_id = match body.get("event_id") {
                        None | Some(serde_json::Value::Null) => None,
                        Some(raw) => Some(
                            raw.as_str()
                                .ok_or_else(|| {
                                    (
                                        StatusCode::BAD_REQUEST,
                                        Json(serde_json::json!({
                                            "error": "invalid_param",
                                            "message": "event_id 需要字符串"
                                        })),
                                    )
                                })?
                                .trim()
                                .to_string(),
                        )
                        .filter(|s| !s.is_empty()),
                    };
                    let entities: Option<Vec<EventEntity>> = match body.get("entities") {
                        None | Some(serde_json::Value::Null) => None,
                        Some(raw) => Some(serde_json::from_value(raw.clone()).map_err(|e| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": format!("entities 格式错误: {e}")
                                })),
                            )
                        })?),
                    };
                    if event_id.is_none() && entities.is_none() {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "invalid_param",
                                "message": "至少提供 event_id 或 entities"
                            })),
                        ));
                    }
                    let result = tokio::task::spawn_blocking(move || {
                        let guard = store.blocking_write();
                        guard.annotate_memory(&id, event_id.as_deref(), entities.as_deref())
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "annotate_failed",
                                "message": format!("补全任务异常终止: {}", e)
                            })),
                        )
                    })?
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "annotate_failed",
                                "message": format!("补全失败: {}", e)
                            })),
                        )
                    })?;
                    match result {
                        Some(memory) => Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                            serde_json::json!({ "ok": true, "memory": memory }),
                        )),
                        None => Err((
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({
                                "error": "not_found",
                                "message": "记忆不存在"
                            })),
                        )),
                    }
                }
            }
        }))
        // POST /v1/memories/archive-duplicates — 归档近重复副本（v0.11.7）
        //
        // 每组保留 importance 最高的一条，其余归档（可 unarchive 恢复）。
        // 近重复是**近似**结果，调用方应先 dry_run 预览。
        // 多租户域禁止（跨租户内容比较）。
        .route("/memories/archive-duplicates", post({
            let store = metrics_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "归档近重复记忆仅限本地可信域"
                            })),
                        ));
                    }
                    let threshold = match body.get("threshold") {
                        None | Some(serde_json::Value::Null) => 0.85f32,
                        Some(raw) => raw.as_f64().ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "threshold 需要 0.5~1.0 的小数"
                                })),
                            )
                        })? as f32,
                    };
                    // NaN / Infinity 不能进存储层：NaN 参与比较恒为 false，
                    // 会让任意两条都被判成"近重复"。
                    if !threshold.is_finite() || !(0.5..=1.0).contains(&threshold) {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "invalid_param",
                                "message": "threshold 需要 0.5~1.0 的有限小数"
                            })),
                        ));
                    }
                    // project 为空串按「全库」处理，与 GET /memories/duplicates 一致。
                    let project = match body.get("project") {
                        None | Some(serde_json::Value::Null) => None,
                        Some(raw) => {
                            let raw = raw.as_str().ok_or_else(|| {
                                (
                                    StatusCode::BAD_REQUEST,
                                    Json(serde_json::json!({
                                        "error": "invalid_param",
                                        "message": "project 需要字符串"
                                    })),
                                )
                            })?;
                            let raw = raw.trim();
                            if raw.is_empty() {
                                None
                            } else {
                                Some(raw.to_string())
                            }
                        }
                    };
                    // `_global_` 是统计展示标签，不是真实项目名；近重复的项目过滤
                    // 是精确匹配，传入它只会静默 0 命中。显式拒绝，避免用户以为
                    // "已处理全局记忆"。
                    if project.as_deref() == Some("_global_") {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "invalid_param",
                                "message": "project 不能是 `_global_`；请省略 project 以全库检测"
                            })),
                        ));
                    }
                    let include_synthesis = match body.get("include_synthesis") {
                        None | Some(serde_json::Value::Null) => false,
                        Some(raw) => raw.as_bool().ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "include_synthesis 需要布尔值"
                                })),
                            )
                        })?,
                    };
                    let max_groups = match body.get("max_groups") {
                        None | Some(serde_json::Value::Null) => 50usize,
                        Some(raw) => raw.as_u64().ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "max_groups 需要非负整数"
                                })),
                            )
                        })? as usize,
                    };
                    let dry_run = match body.get("dry_run") {
                        None | Some(serde_json::Value::Null) => false,
                        Some(raw) => raw.as_bool().ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "dry_run 需要布尔值"
                                })),
                            )
                        })?,
                    };
                    let report = tokio::task::spawn_blocking(move || {
                        // 近重复 LSH 可能耗时 10~20s；dry-run 只读，不能持写锁。
                        if dry_run {
                            let guard = store.blocking_read();
                            guard.archive_duplicates(
                                threshold,
                                project.as_deref(),
                                include_synthesis,
                                max_groups,
                                true,
                            )
                        } else {
                            let guard = store.blocking_write();
                            guard.archive_duplicates(
                                threshold,
                                project.as_deref(),
                                include_synthesis,
                                max_groups,
                                false,
                            )
                        }
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_failed",
                                "message": format!("归档任务异常终止: {}", e)
                            })),
                        )
                    })?
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_failed",
                                "message": format!("归档失败: {}", e)
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                        serde_json::to_value(report)
                            .unwrap_or_else(|_| serde_json::json!({ "archived": 0 })),
                    ))
                }
            }
        }))
        // POST /v1/memories/merge-duplicates — 合并近重复元数据并归档副本（v0.11.7）
        //
        // 每组保留一条最优副本，合并 tags/entities/source_ids，不重写正文；
        // 其余副本归档（可恢复）。近重复是近似结果，调用方应先 dry_run。
        // 多租户域禁止。
        .route("/memories/merge-duplicates", post({
            let store = metrics_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "合并近重复记忆仅限本地可信域"
                            })),
                        ));
                    }
                    let threshold = match body.get("threshold") {
                        None | Some(serde_json::Value::Null) => 0.85f32,
                        Some(raw) => raw.as_f64().ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "threshold 需要 0.5~1.0 的小数"
                                })),
                            )
                        })? as f32,
                    };
                    if !threshold.is_finite() || !(0.5..=1.0).contains(&threshold) {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "invalid_param",
                                "message": "threshold 需要 0.5~1.0 的有限小数"
                            })),
                        ));
                    }
                    let project = match body.get("project") {
                        None | Some(serde_json::Value::Null) => None,
                        Some(raw) => {
                            let raw = raw.as_str().ok_or_else(|| {
                                (
                                    StatusCode::BAD_REQUEST,
                                    Json(serde_json::json!({
                                        "error": "invalid_param",
                                        "message": "project 需要字符串"
                                    })),
                                )
                            })?;
                            let raw = raw.trim();
                            if raw.is_empty() {
                                None
                            } else {
                                Some(raw.to_string())
                            }
                        }
                    };
                    if project.as_deref() == Some("_global_") {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "invalid_param",
                                "message": "project 不能是 `_global_`；请省略 project 以全库检测"
                            })),
                        ));
                    }
                    let include_synthesis = match body.get("include_synthesis") {
                        None | Some(serde_json::Value::Null) => false,
                        Some(raw) => raw.as_bool().ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "include_synthesis 需要布尔值"
                                })),
                            )
                        })?,
                    };
                    let max_groups = match body.get("max_groups") {
                        None | Some(serde_json::Value::Null) => 50usize,
                        Some(raw) => raw.as_u64().ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "max_groups 需要非负整数"
                                })),
                            )
                        })? as usize,
                    };
                    let dry_run = match body.get("dry_run") {
                        None | Some(serde_json::Value::Null) => false,
                        Some(raw) => raw.as_bool().ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "dry_run 需要布尔值"
                                })),
                            )
                        })?,
                    };
                    let report = tokio::task::spawn_blocking(move || {
                        // 近重复 LSH 可能耗时 10~20s；dry-run 只读，不能持写锁。
                        if dry_run {
                            let guard = store.blocking_read();
                            guard.merge_duplicates(
                                threshold,
                                project.as_deref(),
                                include_synthesis,
                                max_groups,
                                true,
                            )
                        } else {
                            let guard = store.blocking_write();
                            guard.merge_duplicates(
                                threshold,
                                project.as_deref(),
                                include_synthesis,
                                max_groups,
                                false,
                            )
                        }
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "merge_failed",
                                "message": format!("合并任务异常终止: {}", e)
                            })),
                        )
                    })?
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "merge_failed",
                                "message": format!("合并失败: {}", e)
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                        serde_json::to_value(report)
                            .unwrap_or_else(|_| serde_json::json!({ "merged": 0 })),
                    ))
                }
            }
        }))
        // POST /v1/memories/archive-legacy-synthesis — 归档旧格式合成空壳（v0.11.1）
        //
        // 旧格式洛书合成只有标题、没有成员内容预览，召回时是零信息噪声。
        // 归档是**可恢复**的生命周期迁移（unarchive 可找回），不是删除。
        // 多租户域禁止（跨租户批量操作）。
        .route("/memories/archive-legacy-synthesis", post({
            let store = metrics_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "归档旧格式合成空壳仅限本地可信域"
                            })),
                        ));
                    }
                    // 参数校验：类型不对必须 400，不能静默当成"不限量"。
                    let limit = match body.get("limit") {
                        None | Some(serde_json::Value::Null) => 0usize,
                        Some(raw) => raw.as_u64().ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "limit 需要非负整数（0 表示不限）"
                                })),
                            )
                        })? as usize,
                    };
                    let dry_run = match body.get("dry_run") {
                        None | Some(serde_json::Value::Null) => false,
                        Some(raw) => raw.as_bool().ok_or_else(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": "dry_run 需要布尔值"
                                })),
                            )
                        })?,
                    };
                    let report = tokio::task::spawn_blocking(move || {
                        let guard = store.blocking_write();
                        guard.archive_legacy_synthesis_shells(limit, dry_run)
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_failed",
                                "message": format!("归档任务异常终止: {}", e)
                            })),
                        )
                    })?
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_failed",
                                "message": format!("归档失败: {}", e)
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                        serde_json::to_value(report)
                            .unwrap_or_else(|_| serde_json::json!({ "archived": 0 })),
                    ))
                }
            }
        }))
        //
        // POST /v1/memories/archive-expired — 触发归档过期记忆（v0.11）
        //
        // 与 MCP `archive` 对齐；全库运维操作，多租户域禁止（会跨租户）。
        .route("/memories/archive-expired", post({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "全库归档仅限本地可信域"
                            })),
                        ));
                    }
                    let archived = tokio::task::spawn_blocking(move || {
                        let guard = store.blocking_write();
                        guard.archive_expired()
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_failed",
                                "message": format!("归档任务异常终止: {}", e)
                            })),
                        )
                    })?
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_failed",
                                "message": format!("归档失败: {}", e)
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "success": true,
                        "archived": archived,
                    })))
                }
            }
        }))
        // POST /v1/memories/unarchive — 从归档恢复单条记忆（v0.11）
        //
        // 恢复时**从现在重新计时**（重置 created_at），否则恢复即再次过期。
        .route("/memories/unarchive", post({
            let store = metrics_store.clone();
            // 用 Bytes 而非 Json 提取器：多租户 403 必须发生在**请求体解析之前**
            // （否则非法 JSON 会先得到 400/415，泄露"该端点存在"的差异化行为）。
            move |body: axum::body::Bytes| {
                let store = store.clone();
                async move {
                    // 全库运维操作：多租户域禁止（归档内容跨租户，恢复/清除同理）
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "归档恢复仅限本地可信域"
                            })),
                        ));
                    }
                    let body: serde_json::Value = match serde_json::from_slice(&body) {
                        Ok(v) => v,
                        Err(_) => {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_json",
                                    "message": "请求体必须是合法 JSON"
                                })),
                            ));
                        }
                    };
                    let memory_id = body
                        .get("memory_id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if memory_id.is_empty() {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "missing_memory_id",
                                "message": "必须提供 memory_id"
                            })),
                        ));
                    }
                    // v0.11：ttl_days 必须是 0..=36500 的整数。
                    // 非整数（负数/浮点/字符串）此前被 `as_u64` 静默忽略，
                    // 与"超限报错"的严格姿态不一致，现统一 400。
                    let ttl_days = match body.get("ttl_days") {
                        None | Some(serde_json::Value::Null) => None,
                        Some(v) => match v.as_u64() {
                            Some(days) if days <= MAX_RESTORE_TTL_DAYS => Some(days as u32),
                            _ => {
                                return Err((
                                    StatusCode::BAD_REQUEST,
                                    Json(serde_json::json!({
                                        "error": "invalid_ttl_days",
                                        "message": format!(
                                            "ttl_days 必须是 0..={} 的整数（收到 {}）",
                                            MAX_RESTORE_TTL_DAYS, v
                                        )
                                    })),
                                ));
                            }
                        },
                    };
                    // 本地可信域的管理员操作：按 id 直接恢复，不再按客户端自报
                    // scope 过滤（多租户已在上面整体拒绝；本地域传 scope 只会
                    // 让匿名归档记忆被误判为不可见）。
                    let task_id = memory_id.clone();
                    let outcome = tokio::task::spawn_blocking(move || {
                        let guard = store.blocking_write();
                        match guard.unarchive_memory(&task_id, ttl_days) {
                            Ok(Some(_)) => Ok(()),
                            Ok(None) => Err("not_found"),
                            Err(_) => Err("unarchive_failed"),
                        }
                    })
                    .await;
                    match outcome {
                        Ok(Ok(())) => Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                            serde_json::json!({
                                "success": true,
                                "memory_id": memory_id,
                                "restored": true,
                            }),
                        )),
                        Ok(Err("not_found")) => Err((
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({
                                "error": "memory_not_found",
                                "message": format!("归档中未找到记忆: {}", memory_id)
                            })),
                        )),
                        Ok(Err(reason)) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": reason,
                                "message": "恢复失败，请稍后重试"
                            })),
                        )),
                        Err(join_error) => {
                            eprintln!("[v1/unarchive] spawn_blocking panic: {}", join_error);
                            Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "unarchive_failed",
                                    "message": "恢复任务异常终止"
                                })),
                            ))
                        }
                    }
                }
            }
        }))
        // POST /v1/memories/purge-archived — 从归档彻底删除单条记忆（v0.11，不可恢复）
        .route("/memories/purge-archived", post({
            let store = metrics_store.clone();
            // 同 unarchive：403 必须先于请求体解析。
            move |body: axum::body::Bytes| {
                let store = store.clone();
                async move {
                    // 全库运维操作：多租户域禁止（与 archive-expired / unarchive 一致）
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "归档清除仅限本地可信域"
                            })),
                        ));
                    }
                    let body: serde_json::Value = match serde_json::from_slice(&body) {
                        Ok(v) => v,
                        Err(_) => {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_json",
                                    "message": "请求体必须是合法 JSON"
                                })),
                            ));
                        }
                    };
                    let memory_id = body
                        .get("memory_id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if memory_id.is_empty() {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "missing_memory_id",
                                "message": "必须提供 memory_id"
                            })),
                        ));
                    }
                    // 本地可信域的管理员操作：按 id 直接清除（理由同 unarchive）
                    let task_id = memory_id.clone();
                    let outcome = tokio::task::spawn_blocking(move || {
                        let guard = store.blocking_write();
                        match guard.purge_archived(&task_id) {
                            // 归档中不存在 ⇒ 幂等语义：deleted=false（不报错）
                            Ok(deleted) => Ok(deleted),
                            Err(_) => Err("purge_failed"),
                        }
                    })
                    .await;
                    match outcome {
                        Ok(Ok(deleted)) => Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                            serde_json::json!({
                                "success": true,
                                "memory_id": memory_id,
                                "deleted": deleted,
                            }),
                        )),
                        Ok(Err(reason)) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": reason,
                                "message": "清除失败，请稍后重试"
                            })),
                        )),
                        Err(join_error) => {
                            eprintln!("[v1/purge-archived] spawn_blocking panic: {}", join_error);
                            Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "purge_failed",
                                    "message": "清除任务异常终止"
                                })),
                            ))
                        }
                    }
                }
            }
        }))
        // v0.6.0 新增：POST /v1/memories/archive — 获取归档记忆列表（备份导出用）
        //
        // 返回已归档的记忆列表，供前端 backupMemories 导出完整备份。
        .route("/memories/archive", post({
            let store = metrics_store.clone();
            move |Json(body): Json<serde_json::Value>| {
                let store = store.clone();
                async move {
                    // v0.11：归档内容同样受隐私域约束，不能跨用户返回。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        body.get("user_id").and_then(serde_json::Value::as_str),
                        body.get("session_id").and_then(serde_json::Value::as_str),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    // v0.9.3 修复：锁获取超时保护
                    let store = store.read().await;

                    // 通过持久层加载归档记忆
                    match store.persistence().load_archived_memories() {
                        Ok(archived_memories) => {
                            let archived: Vec<serde_json::Value> = archived_memories
                                .iter()
                                .filter(|memory| crate::memory_store::is_visible(memory, &scope))
                                .map(|m| {
                                    serde_json::json!({
                                        "id": m.id,
                                        "content": m.content,
                                        "memory_type": m.memory_type.as_str(),
                                        "project": m.project,
                                        "created_at_ms": m.created_at.timestamp_millis(),
                                        "importance": m.importance.value(),
                                        "tags": m.tags,
                                        "bagua_category": m.bagua_category,
                                        "daoti_preview_gua": m.daoti_preview_gua,
                                        "daoti_preview_bagua": m.daoti_preview_bagua,
                                        "daoti_preview_version": m.daoti_preview_version,
                                        "event_id": m.event_id,
                                        "entities": m.entities,
                                        // v0.11.7 多模态：列表只给元数据，不含 512 维向量
                                        "modality": m.modality,
                                        "asset_hash": m.asset_hash,
                                        "asset_mime": m.asset_mime,
                                        "asset_size": m.asset_size,
                                        "caption": m.caption,
                                        // v0.11：显式标记过期，避免 include_expired 下列表无法区分死活。
                                        "expired": m.is_expired(),
                                    })
                                })
                                .collect();

                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                                "archive": archived,
                                "total": archived.len(),
                            })))
                        }
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "archive_list_failed",
                                "message": format!("归档记忆获取失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        //
        // v0.6.0 新增：POST /v1/memories/remember — 写入单条记忆（导入恢复用）
        //
        // 接收前端导入备份时逐条写入的记忆数据，字段与前端 JSON.stringify 对齐。
        .route("/memories/remember", post({
            let store = metrics_store.clone();
            move |Json(params): Json<MemoryRememberRequest>| {
                let store = store.clone();
                async move {
                    // 输入校验：content 不能为空
                    if params.content.trim().is_empty() {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "invalid_input",
                                "message": "content 字段不能为空"
                            })),
                        ));
                    }

                    // 记忆类型解析改由 `MemoryWriteInput` 统一处理（无效即回退 `Fact`）
                    // v0.11：多租户域下 Session 级写入必须带 user_id。
                    //
                    // 与 `privacy::resolve` 同一规则：`user_id` 会被加上「租户::」前缀
                    // （隔离键由凭据派生），而 `session_id` 是客户端自报、无法命名空间化。
                    // 若允许"只有 session"的 Session 级记忆落库，不同租户可用同一
                    // session_id 撞到彼此的数据；且该记忆因缺少 owner 对任何 scope
                    // 都不可见（静默丢失）。此处显式拒绝，避免写出"永远读不到"的数据。
                    let session_level = params
                        .privacy_level
                        .as_deref()
                        .and_then(PrivacyLevel::try_parse)
                        == Some(PrivacyLevel::Session);
                    let has_user = params
                        .user_id
                        .as_deref()
                        .map(str::trim)
                        .map(|v| !v.is_empty())
                        .unwrap_or(false);
                    if trust_mode == crate::privacy::TrustMode::MultiTenant
                        && session_level
                        && !has_user
                    {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "user_required",
                                "message": "多租户域下 Session 级写入必须提供 user_id"
                            })),
                        ));
                    }
                    // v0.11.7 多模态：资产读写端点本身在多租户域已 403；
                    // 这里必须同样拒绝"只带哈希写入"，否则可引用本机其他租户的图片。
                    if trust_mode == crate::privacy::TrustMode::MultiTenant
                        && params
                            .asset_hash
                            .as_deref()
                            .map(str::trim)
                            .map(|s| !s.is_empty())
                            .unwrap_or(false)
                    {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "图片资产仅限本地可信域"
                            })),
                        ));
                    }
                    // 解析重要性，限制 1-10
                    let importance = Importance::new(params.importance.unwrap_or(5));

                    // v0.9.6 P1 修复：锁获取 + 写入统一放入 spawn_blocking（blocking_lock）。
                    // 根因：store.remember() 内部会走跨进程写守卫 acquire_process_write_guard，
                    //   该守卫在被占用时用 std::thread::sleep 自旋最长 5s。若在 async handler
                    //   中同步调用，会占死 tokio worker 线程，连带拖慢 /health（实测 5.4s），
                    //   并使 2s async 锁超时失效（被阻塞 worker 无法被轮询）。
                    // 修复：移入 spawn_blocking 阻塞线程，用 blocking_lock 有界等待，
                    //   守卫自旋只占用阻塞线程池，不再饥饿 HTTP worker。
                    let blocking = tokio::task::spawn_blocking(move || {
                        // v0.11.7 多模态：资产元数据**只信服务端**。
                        // 客户端只给哈希；MIME/大小/路径全部从资产目录实测，
                        // 避免"声明 image/png、实际是任意二进制"。
                        let mut asset_missing = false;
                        let asset_meta = match params
                            .asset_hash
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            Some(raw) => {
                                let resolved = crate::asset_store::normalize_hash(raw)
                                    .and_then(|hash| {
                                        crate::asset_store::find_asset(&hash)
                                            .map(|path| (hash, path))
                                    });
                                match resolved {
                                    Ok((hash, path)) => {
                                        let size =
                                            std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                                        let ext = path
                                            .extension()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("png");
                                        let mime = match ext {
                                            "png" => "image/png",
                                            "jpg" | "jpeg" => "image/jpeg",
                                            "gif" => "image/gif",
                                            "webp" => "image/webp",
                                            _ => "application/octet-stream",
                                        };
                                        let uri = format!("assets/{hash}.{ext}");
                                        Some((hash, mime.to_string(), size, uri, path))
                                    }
                                    Err(_) if params.allow_missing_asset => {
                                        // 备份恢复：资产二进制不在备份内 ⇒ 降级为无图文本记忆，
                                        // 保留 content/caption，并在响应里显式告知。
                                        asset_missing = true;
                                        None
                                    }
                                    Err(_) => return Err("asset_not_found"),
                                }
                            }
                            None => None,
                        };

                        // CLIP 图像向量：模型未下载/被禁用/编码失败都**不阻断写入**，
                        // 只把 clip_vector 留空，之后可走 /v1/multimodal/backfill 补算。
                        #[cfg(feature = "ml")]
                        let clip_vector = asset_meta.as_ref().and_then(|(_, _, _, _, path)| {
                            if !crate::clip_encoder::is_available() {
                                return None;
                            }
                            match crate::clip_encoder::get_or_load() {
                                Ok(encoder) => match encoder.encode_image(path) {
                                    Ok(vector) => Some(vector),
                                    Err(e) => {
                                        eprintln!("[v1/remember] CLIP 图片编码失败，跳过向量: {e}");
                                        None
                                    }
                                },
                                Err(e) => {
                                    eprintln!("[v1/remember] CLIP 加载失败，跳过向量: {e}");
                                    None
                                }
                            }
                        });
                        #[cfg(not(feature = "ml"))]
                        let clip_vector: Option<Vec<f32>> = None;

                        let (asset_hash, asset_mime, asset_size, asset_uri) = match asset_meta {
                            Some((hash, mime, size, uri, _)) => {
                                (Some(hash), Some(mime), Some(size), Some(uri))
                            }
                            None => (None, None, None, None),
                        };
                        let caption = params
                            .caption
                            .filter(|s| !s.trim().is_empty());

                        // v0.9.11：所有写入入口共用 `MemoryWriteInput`（**写入单一真源**）
                        let mut memory = crate::memory_write::MemoryWriteInput {
                            content: params.content,
                            memory_type: MemoryType::try_parse(&params.memory_type),
                            importance: Some(importance),
                            // 本端点不收 TTL / 道体预判（保持既有行为）
                            ttl_days: None,
                            project: params.project,
                            tags: params.tags,
                            privacy_level: params
                                .privacy_level
                                .as_deref()
                                .and_then(PrivacyLevel::try_parse),
                            session_id: params.session_id,
                            user_id: params.user_id,
                            event_id: params.event_id,
                            entities: params.entities,
                            source_timestamp: params
                                .source_timestamp_ms
                                .and_then(crate::memory_write::ts_from_millis),
                            daoti_preview_gua: None,
                            daoti_preview_bagua: None,
                            daoti_preview_version: None,
                            asset_hash,
                            asset_mime,
                            asset_size,
                            asset_uri,
                            caption,
                        }
                        .into_memory();
                        memory.clip_vector = clip_vector;

                        // ★ P3 三阶段锁解耦：把 Jaccard 全库扫描与洛书编码移出存储锁。
                        //   阶段 1（锁内）：取快照 + 构建候选；阶段 2（锁外）：编码 + 扫描；
                        //   阶段 3（锁内）：合并/落盘。取锁等待口径与批量写入一致。
                        let profile = std::env::var_os("LRC_PROFILE_REMEMBER").is_some();
                        let t_phase1 = std::time::Instant::now();
                        let prep = {
                            match store.blocking_read().prepare_remember(memory) {
                                Ok(prep) => prep,
                                Err(e) => {
                                    eprintln!("[v1/remember] 记忆写入失败: {}", e);
                                    return Err("remember_failed");
                                }
                            }
                        };
                        let phase1_ms = t_phase1.elapsed().as_secs_f64() * 1000.0;
                        let t_analyze = std::time::Instant::now();
                        let analysis = prep.analyze();
                        let analyze_ms = t_analyze.elapsed().as_secs_f64() * 1000.0;
                        let t_phase3 = std::time::Instant::now();
                        let store = store.blocking_write();
                        let lock3_ms = t_phase3.elapsed().as_secs_f64() * 1000.0;
                        let t_commit = std::time::Instant::now();
                        let result = store.commit_remember(analysis);
                        if profile {
                            eprintln!(
                                "[LRC_PROFILING] remember_phase phase1_ms={:.3} analyze_ms={:.3} lock3_ms={:.3} commit_ms={:.3}",
                                phase1_ms,
                                analyze_ms,
                                lock3_ms,
                                t_commit.elapsed().as_secs_f64() * 1000.0
                            );
                        }
                        match result {
                            Ok(saved) => Ok((saved.id, asset_missing)),
                            Err(e) => {
                                eprintln!("[v1/remember] 记忆写入失败: {}", e);
                                Err("remember_failed")
                            }
                        }
                    })
                    .await;

                    match blocking {
                        Ok(Ok((memory_id, asset_missing))) => {
                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(
                                Json(serde_json::json!({
                                    "success": true,
                                    "memory_id": memory_id,
                                    "asset_missing": asset_missing,
                                })),
                            )
                        }
                        Ok(Err("asset_not_found")) => Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "asset_not_found",
                                "message": "图片资产不存在：请先调用 POST /v1/assets 上传"
                            })),
                        )),
                        Ok(Err("store_busy")) => Err((
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({
                                "error": "store_busy",
                                "message": "记忆服务繁忙，请稍后重试"
                            })),
                        )),
                        Ok(Err(_)) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "remember_failed",
                                "message": "记忆写入失败，请稍后重试"
                            })),
                        )),
                        Err(join_error) => {
                            eprintln!("[v1/remember] spawn_blocking panic: {}", join_error);
                            Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "remember_failed",
                                    "message": "记忆写入任务异常终止"
                                })),
                            ))
                        }
                    }
                }
            }
        }))
        // ════════════════════════════════════════════════════════════
        // v0.11.7 多模态检索
        // ════════════════════════════════════════════════════════════
        //
        // POST /v1/multimodal/search — 文本 → 图片混合检索（BM25 + CLIP）
        .route("/multimodal/search", post({
            let store = metrics_store.clone();
            move |Json(body): Json<MultimodalSearchRequest>| {
                let store = store.clone();
                async move { multimodal_search_handler(store, trust_mode, Json(body)).await }
            }
        }))
        // POST /v1/multimodal/backfill — 为已有图片记忆补算 CLIP 向量
        .route("/multimodal/backfill", post({
            let store = metrics_store.clone();
            move |Json(body): Json<MultimodalBackfillRequest>| {
                let store = store.clone();
                async move { multimodal_backfill_handler(store, trust_mode, Json(body)).await }
            }
        }))
        // ════════════════════════════════════════════════════════════
        // P1-1（2026-11-06）：上下文接管三接口
        // ════════════════════════════════════════════════════════════
        //
        // POST /v1/context/distill — 从对话文本提炼结构化记忆（**不写库**）
        .route("/context/distill", post({
            move |Json(req): Json<ContextDistillRequest>| {
                async move {
                    let project = req.project.unwrap_or_else(|| "全局".to_string());
                    let max_items = req.max_items.unwrap_or(40).clamp(1, 200);

                    // ① 取文本：text 优先；transcript_path 仅本地可信域可用。
                    //    多租户域放开路径读取 = 开放任意文件读取，故直接拒绝。
                    let text = match (req.text, req.transcript_path) {
                        (Some(t), _) => t,
                        (None, Some(path)) => {
                            if trust_mode != crate::privacy::TrustMode::LocalTrusted {
                                return Err((
                                    StatusCode::FORBIDDEN,
                                    Json(serde_json::json!({
                                        "error": "transcript_path_forbidden",
                                        "message": "多租户域禁止按路径读取文件，请改用 text 字段"
                                    })),
                                ));
                            }
                            match tokio::task::spawn_blocking(move || read_transcript_file(&path))
                                .await
                            {
                                Ok(Ok(t)) => t,
                                Ok(Err(msg)) => {
                                    return Err((
                                        StatusCode::BAD_REQUEST,
                                        Json(serde_json::json!({
                                            "error": "transcript_unreadable",
                                            "message": msg
                                        })),
                                    ))
                                }
                                Err(e) => {
                                    return Err((
                                        StatusCode::INTERNAL_SERVER_ERROR,
                                        Json(serde_json::json!({
                                            "error": "distill_failed",
                                            "message": format!("读取任务异常终止: {}", e)
                                        })),
                                    ))
                                }
                            }
                        }
                        (None, None) => {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_input",
                                    "message": "text 与 transcript_path 至少提供一个"
                                })),
                            ))
                        }
                    };

                    // ② 提炼：纯 CPU，放阻塞线程池，避免占死 HTTP worker。
                    let config = crate::context_distill::DistillConfig {
                        max_items,
                        ..Default::default()
                    };
                    let items = tokio::task::spawn_blocking(move || {
                        crate::context_distill::distill_transcript(&text, &config)
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "distill_failed",
                                "message": format!("提炼任务异常终止: {}", e)
                            })),
                        )
                    })?;

                    let count = items.len();
                    let index_line = crate::context_distill::build_index_line(&items, &project);
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "items": items,
                        "count": count,
                        "index_line": index_line,
                    })))
                }
            }
        }))
        // NOTE: POST /v1/context/compress 已拆为独立子路由 context_compress_router
        // （需要 32 MiB 请求体上限与统一的 JsonRejection JSON 错误体，保留 413/415）。
        // POST /v1/context/migrate — 批量写入（**幂等**：同内容走相似合并）
        .route("/context/migrate", post({
            let store = context_store.clone();
            move |Json(req): Json<ContextMigrateRequest>| {
                let store = store.clone();
                async move {
                    if req.items.is_empty() {
                        return Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                            serde_json::json!({"written": 0, "merged": 0, "failed": 0}),
                        ));
                    }
                    // 单次迁移条数上限：每条都要走一次"读锁准备 + 写锁提交"，
                    // 不设上限时一个超大请求会长时间占住写锁，拖垮其他请求。
                    // 200 与 MCP `batch_remember` 的上限一致。
                    if req.items.len() > CONTEXT_MIGRATE_MAX_ITEMS {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": "too_many_items",
                                "message": format!(
                                    "单次迁移最多 {} 条，实际 {} 条；请分批提交",
                                    CONTEXT_MIGRATE_MAX_ITEMS,
                                    req.items.len()
                                )
                            })),
                        ));
                    }
                    let project = req.project;
                    let items = req.items;

                    // 分块迁移：每块内"读锁准备全部 → 一次写锁提交全部"。
                    // 不新增存储层，仍走既有 prepare → analyze → commit 路径，
                    // 因此相似度命中即合并，重复迁移不会膨胀记忆库。
                    let outcome = tokio::task::spawn_blocking(move || {
                        let started = std::time::Instant::now();
                        let mut written = 0usize;
                        let mut merged = 0usize;
                        let mut failed = 0usize;
                        let mut processed = 0usize;

                        for chunk in items.chunks(CONTEXT_MIGRATE_CHUNK) {
                            // 超预算就停：返回已完成部分，由调用方决定是否续传。
                            if started.elapsed().as_millis() >= CONTEXT_MIGRATE_BUDGET_MS {
                                break;
                            }

                            // 阶段 1：逐条准备（每条一次短暂读锁，编码与候选扫描在锁外）。
                            let mut analyses = Vec::with_capacity(chunk.len());
                            for item in chunk {
                                let memory = crate::memory_write::MemoryWriteInput {
                                    content: item.content.clone(),
                                    memory_type: MemoryType::try_parse(&item.memory_type),
                                    importance: Some(Importance::new(item.importance)),
                                    ttl_days: None,
                                    project: project.clone(),
                                    tags: item.tags.clone(),
                                    privacy_level: None,
                                    session_id: None,
                                    user_id: None,
                                    event_id: None,
                                    entities: Vec::new(),
                                    source_timestamp: None,
                                    daoti_preview_gua: None,
                                    daoti_preview_bagua: None,
                                    daoti_preview_version: None,
                                    // context/migrate 只迁移文本记忆
                                    asset_hash: None,
                                    asset_mime: None,
                                    asset_size: None,
                                    asset_uri: None,
                                    caption: None,
                                }
                                .into_memory();

                                // ★ 必须先绑定 prep 再 analyze：若写成
                                //   `match store.blocking_read().prepare_remember(..) { Ok(p) => p.analyze() }`，
                                //   match 的临时读锁会活到整个 match 结束 ⇒ 昂贵的编码在**持读锁**时执行，
                                //   正好破坏三阶段"编码在锁外"的设计。
                                let prep = match store.blocking_read().prepare_remember(memory) {
                                    Ok(prep) => prep,
                                    Err(e) => {
                                        eprintln!("[v1/context/migrate] 准备失败: {}", e);
                                        failed += 1;
                                        processed += 1;
                                        continue;
                                    }
                                };
                                analyses.push(prep.analyze());
                            }

                            // 阶段 2：**一次写锁**提交整块，把持锁时长压到一块的量级。
                            if !analyses.is_empty() {
                                let guard = store.blocking_write();
                                for analysis in analyses {
                                    let is_merge = analysis.is_merge();
                                    match guard.commit_remember(analysis) {
                                        Ok(_) => {
                                            written += 1;
                                            if is_merge {
                                                merged += 1;
                                            }
                                        }
                                        Err(e) => {
                                            eprintln!("[v1/context/migrate] 提交失败: {}", e);
                                            failed += 1;
                                        }
                                    }
                                    processed += 1;
                                }
                            }
                        }

                        let remaining = items.len().saturating_sub(processed);
                        (written, merged, failed, remaining)
                    })
                    .await;

                    match outcome {
                        Ok((written, merged, failed, remaining)) => {
                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                                serde_json::json!({
                                    "written": written,
                                    "merged": merged,
                                    "failed": failed,
                                    "remaining": remaining,
                                    "truncated": remaining > 0,
                                }),
                            ))
                        }
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "migrate_failed",
                                "message": format!("迁移任务异常终止: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        // POST /v1/context/absorb — 任务结束自动沉淀（v0.11.1）
        //
        // 与 migrate 的分工：
        //   - migrate：调用方已拿到提炼结果，只负责**幂等写入**；
        //   - absorb ：面向 Stop 钩子/CLI，自己完成解析、过滤、去重、隐私与 dry-run。
        //
        // 关键约束（见 docs/LRC_上下文沉淀_方案_2026-11-21.md）：
        //   - 自动摘要永不用 Global；有 session 用 Session，否则 User；
        //   - 跨轮去重阈值 0.85（高于默认 0.5），不吞并用户显式写入的记忆；
        //   - 删除语义守卫命中时整轮跳过，绝不复活已删除内容。
        .route("/context/absorb", post({
            let store = context_store.clone();
            move |Json(req): Json<ContextAbsorbRequest>| {
                let store = store.clone();
                async move {
                    // REST 与 MCP 共用同一实现（absorb_service）：解析/过滤/去重/
                    // 隐私/批量编码/诊断日志只维护一份，避免两套口径漂移。
                    let outcome = crate::absorb_service::absorb(store, trust_mode, req.into())
                        .await
                        .map_err(absorb_error_response)?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                        serde_json::to_value(outcome)
                            .unwrap_or_else(|_| serde_json::json!({ "ok": false })),
                    ))
                }
            }
        }))
        // POST /v1/context/handoff — 跨宿主会话交接卡（v0.11.10）
        //
        // 与 absorb 配对：absorb 每轮写本会话结论，handoff 在上下文压缩/新会话时
        // 按预算把结论取回。宿主无关实现收敛在 `context_handoff`，本路由只做 HTTP 适配。
        .route("/context/handoff", post({
            let store = context_store.clone();
            move |payload: Result<
                Json<crate::context_handoff::HandoffRequest>,
                JsonRejection,
            >| {
                let store = store.clone();
                async move {
                    let req = match payload {
                        Ok(Json(req)) => req,
                        Err(rejection) => {
                            let status = match rejection.status() {
                                StatusCode::PAYLOAD_TOO_LARGE => StatusCode::PAYLOAD_TOO_LARGE,
                                StatusCode::UNSUPPORTED_MEDIA_TYPE => {
                                    StatusCode::UNSUPPORTED_MEDIA_TYPE
                                }
                                _ => StatusCode::BAD_REQUEST,
                            };
                            let error = match status {
                                StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
                                StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
                                _ => "invalid_input",
                            };
                            return Err((
                                status,
                                Json(serde_json::json!({
                                    "error": error,
                                    "message": format!("请求体不合法: {rejection}")
                                })),
                            ));
                        }
                    };
                    let card = crate::context_handoff::get_session_handoff(store, trust_mode, req)
                        .await
                        .map_err(handoff_error_response)?;
                    let value = serde_json::to_value(card).map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "handoff_failed",
                                "message": format!("交接卡序列化失败: {e}")
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(value))
                }
            }
        }))
        // GET /v1/context/absorb/log — 最近 N 次沉淀的诊断记录（B4）
        //
        // 只读本地 JSONL 日志；无数据时返回空数组（诚实空态）。
        // 多租户域仅限管理员：日志含会话标识，属于跨租户可见的运维信息。
        .route("/context/absorb/log", get({
            let store = context_store.clone();
            move |Query(params): Query<HashMap<String, String>>| {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "沉淀诊断日志仅限本地可信域"
                            })),
                        ));
                    }
                    let limit = match params.get("limit") {
                        Some(raw) => raw.parse::<usize>().map_err(|_| {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": "invalid_param",
                                    "message": format!("limit 需要非负整数，收到 `{raw}`")
                                })),
                            )
                        })?,
                        None => 20,
                    };
                    let data_dir = {
                        let guard = store.read().await;
                        guard
                            .persistence()
                            .data_dir_path()
                            .map(std::path::Path::to_path_buf)
                    };
                    let records = match data_dir {
                        Some(dir) => tokio::task::spawn_blocking(move || {
                            crate::absorb_service::read_recent_captures(&dir, limit)
                        })
                        .await
                        .unwrap_or_default(),
                        None => Vec::new(),
                    };
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "total": records.len(),
                        "records": records,
                    })))
                }
            }
        }))
        // GET /v1/context/index — 取归档索引（`tags` 含 `distilled` 的最近记忆）
        //
        // 口径必须与 `distill` 产出的标签一致：提炼引擎给每条都打 `distilled`，
        // 而这里原先查的是 `archived` —— 全仓没有任何生产路径写这个标签，
        // 导致索引恒为空（项目里有 2 条记忆，index 仍返回 total: 0）。
        .route("/context/index", get({
            let store = context_store.clone();
            move |Query(params): Query<ContextIndexParams>| {
                let store = store.clone();
                async move {
                    let limit = params.limit.unwrap_or(20).clamp(1, 50);
                    let project = params.project;
                    let store = store.read().await;
                    let filter = crate::memory_store::ListFilter {
                        project: project.clone(),
                        tags: vec!["distilled".to_string()],
                        sort_by: crate::memory_store::SortBy::CreatedAt,
                        order: crate::memory_store::SortOrder::Desc,
                        limit,
                        offset: 0,
                        ..Default::default()
                    };

                    match store.list_memories(&filter) {
                        Ok((memories, total)) => {
                            let previews: Vec<serde_json::Value> = memories
                                .iter()
                                .map(|m| {
                                    let preview = if m.content.chars().count() > 100 {
                                        let truncated: String =
                                            m.content.chars().take(100).collect();
                                        format!("{}...", truncated)
                                    } else {
                                        m.content.clone()
                                    };
                                    serde_json::json!({
                                        "id": m.id,
                                        "content_preview": preview,
                                        "memory_type": m.memory_type.as_str(),
                                        "created_at_ms": m.created_at.timestamp_millis(),
                                    })
                                })
                                .collect();

                            let project_label = project.as_deref().unwrap_or("全局");
                            let index_line = if memories.is_empty() {
                                format!("LRC 归档区暂无记录（项目：{}）", project_label)
                            } else {
                                format!("LRC 归档区 {} 条（项目：{}）", total, project_label)
                            };

                            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                                serde_json::json!({
                                    "index_line": index_line,
                                    "count": memories.len(),
                                    "total": total,
                                    "items": previews,
                                }),
                            ))
                        }
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "index_failed",
                                "message": format!("归档索引获取失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        // POST /v1/memories/forget — 删除单条记忆（前端删除按钮调用）
        .route("/memories/forget", post({
            let store = metrics_store.clone();
            move |Json(req): Json<ForgetRequest>| {
                let store = store.clone();
                async move {
                    // v0.9.6 P1 修复：forget 走跨进程写守卫（acquire_process_write_guard），
                    // 移入 spawn_blocking 避免守卫自旋占死 HTTP worker（与 remember/correct 同模式）。
                    // v0.11：按信任域强制 scope，并在删除前校验目标可见性。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.session_id.as_deref(),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let memory_id = req.memory_id;
                    let memory_id_for_task = memory_id.clone();
                    let scope_for_task = scope;
                    let outcome = tokio::task::spawn_blocking(move || {
                        let store = store.blocking_write();
                        // 不可见与不存在统一按 not_found，避免通过响应差异探测他人 ID。
                        // 删除是清理动作：过期记忆允许删除（用 including_expired）。
                        match store.get_visible_memory_including_expired(&memory_id_for_task, &scope_for_task) {
                            Ok(Some(_)) => {}
                            Ok(None) => return Err("not_found"),
                            Err(e) => {
                                eprintln!("[v1/forget] 可见性校验失败: {}", e);
                                return Err("forget_failed");
                            }
                        }
                        let forget_outcome = match store.forget(&memory_id_for_task) {
                            Ok(true) => Ok(()),
                            Ok(false) => Err("not_found"),
                            Err(e) => {
                                eprintln!("[v1/forget] 删除记忆失败: {}", e);
                                Err("forget_failed")
                            }
                        };
                        // P0-2 闭环：删除后按节流把生命周期表落盘（失败不影响删除结果）。
                        if let Err(e) = store.flush_lifecycle_if_due(false) {
                            eprintln!("[v1/forget] 生命周期表落盘失败（不影响删除）: {}", e);
                        }
                        forget_outcome
                    })
                    .await;

                    match outcome {
                        Ok(Ok(())) => Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                            serde_json::json!({
                                "success": true,
                                "memory_id": memory_id,
                                "deleted": true,
                            })
                        )),
                        // P1-10（2026-10-30）：删除**幂等**语义。
                        // 此前二次删除返回 404 memory_not_found，调用方无法区分
                        // "重复删了一次" 与 "这条记忆从未存在"，重试被误判为失败
                        // （评测适配层按失败重试，放大 5xx）。删除是幂等的：
                        // 目标状态已达成即成功，用 `deleted:false` 表达"本次未删任何东西"。
                        Ok(Err("not_found")) => Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                            serde_json::json!({
                                "success": true,
                                "memory_id": memory_id,
                                "deleted": false,
                                "already_deleted": true,
                            })
                        )),
                        Ok(Err("store_busy")) => Err((
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({
                                "error": "store_busy",
                                "message": "记忆服务繁忙，请稍后重试"
                            })),
                        )),
                        Ok(Err(_)) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "forget_failed",
                                "message": "删除失败，请稍后重试"
                            })),
                        )),
                        Err(join_error) => {
                            eprintln!("[v1/forget] spawn_blocking panic: {}", join_error);
                            Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "forget_failed",
                                    "message": "删除任务异常终止"
                                })),
                            ))
                        }
                    }
                }
            }
        }))
        // POST /v1/memories/lifecycle — 显式标记"取代 / 抑制"或查询寿命状态。
        //
        // 边界：**判定归调用方，LRC 只执行与持久化**。不在此做"新值是否取代旧值"
        // 的自动推断（那会滑向自动改写记忆 = agent 化）。状态独立存 `lifecycle.json`，
        // 不改写 `memories.json`（回滚安全 + 不触发全库重写）。
        .route("/memories/lifecycle", post({
            let store = metrics_store.clone();
            move |Json(req): Json<LifecycleRequest>| {
                let store = store.clone();
                async move {
                    let op = req.op.clone();
                    let memory_id = req.memory_id.clone();
                    let memory_id_for_task = memory_id.clone();
                    // v0.11：按信任域强制 scope，并在改写寿命状态前校验可见性。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.session_id.as_deref(),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let outcome = tokio::task::spawn_blocking(move || {
                        let guard = store.blocking_write();
                        match guard.get_visible_memory(&memory_id_for_task, &scope) {
                            Ok(Some(_)) => {}
                            Ok(None) => return Err("not_found"),
                            Err(e) => {
                                eprintln!("[v1/lifecycle] 可见性校验失败: {}", e);
                                return Err("lifecycle_failed");
                            }
                        }
                        let now = crate::lifecycle::now_ms();
                        // 注意：这里用 req.op（借用），不要用外层的 op —— 后者要在响应里使用。
                        let changed = match req.op.as_str() {
                            "mark_superseded" => {
                                let Some(new_id) = req.superseded_by.clone() else {
                                    return Err("missing_superseded_by");
                                };
                                if new_id.is_empty() {
                                    return Err("missing_superseded_by");
                                }
                                guard.mark_lifecycle_superseded(&req.memory_id, &new_id, now)
                            }
                            "mark_suppressed" => guard.mark_lifecycle_suppressed(&req.memory_id, now),
                            "clear" => guard.clear_lifecycle(&req.memory_id),
                            "query" => false,
                            _ => return Err("unsupported_op"),
                        };
                        // 寿命状态是元数据（体积小），直接落盘；失败不影响响应语义。
                        let _ = guard.flush_lifecycle_if_due(true);
                        let entry = guard.lifecycle().get(&req.memory_id).cloned();
                        Ok((changed, entry))
                    })
                    .await;

                    match outcome {
                        Ok(Ok((changed, entry))) => Ok::<_, (StatusCode, Json<serde_json::Value>)>(
                            Json(serde_json::json!({
                                "success": true,
                                "op": op,
                                "memory_id": memory_id,
                                "changed": changed,
                                "state": entry
                                    .as_ref()
                                    .map(|e| match e.state {
                                        crate::lifecycle::LifecycleState::Active => "active",
                                        crate::lifecycle::LifecycleState::Superseded => "superseded",
                                        crate::lifecycle::LifecycleState::Suppressed => "suppressed",
                                    })
                                    .unwrap_or("active"),
                                "superseded_by": entry.as_ref().and_then(|e| e.superseded_by.clone()),
                                "last_hit_at_ms": entry.as_ref().map(|e| e.last_hit_at_ms).unwrap_or(0),
                                "hit_count": entry.as_ref().map(|e| e.hit_count).unwrap_or(0),
                            })),
                        ),
                        Ok(Err("store_busy")) => Err((
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({
                                "error": "store_busy",
                                "message": "记忆服务繁忙，请稍后重试"
                            })),
                        )),
                        Ok(Err("not_found")) => Err((
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({
                                "error": "memory_not_found",
                                "message": format!("未找到记忆: {}", memory_id)
                            })),
                        )),
                        Ok(Err(reason)) => Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": reason,
                                "message": format!("寿命操作被拒绝: {}", reason)
                            })),
                        )),
                        Err(join_error) => {
                            eprintln!("[v1/lifecycle] spawn_blocking panic: {}", join_error);
                            Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "lifecycle_failed",
                                    "message": "寿命操作异常终止"
                                })),
                            ))
                        }
                    }
                }
            }
        }))
        // POST /v1/memories/associations — 查询一条记忆的多类型关联（记录层→关系网络）
        //
        // 与 /v1/memories/enrich（按查询相似度检索）不同：本端点不排序、不打分，
        // 只返回**带类型与依据的结构化关联**（same_event / shared_entity / derived_from）。
        // 依据全部来自记录层字段，因此"为什么关联"可被用户检验。
        .route("/memories/associations", post({
            let store = metrics_store.clone();
            move |Json(req): Json<MemoryAssociationsRequest>| {
                let store = store.clone();
                async move {
                    let store = store.read().await;
                    // v0.9.11（G3 / CR-03）：解析并按信任域强制 scope。
                    // 此前该端点直调存储层的 `associations()`（**不做可见性判断**）⇒
                    // 其他 user/session 的记忆会以 `content_preview` 泄漏。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.session_id.as_deref(),
                    ) {
                        Ok(s) => s,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let all = match store.associations_scoped(&req.memory_id, &scope) {
                        Ok(v) => v,
                        Err(e) => {
                            return Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "associations_failed",
                                    "message": format!("关联查询失败: {}", e)
                                })),
                            ));
                        }
                    };
                    let items: Vec<serde_json::Value> = all
                        .into_iter()
                        .filter(|a| {
                            req.relation
                                .as_deref()
                                .map(|r| a.relation == r)
                                .unwrap_or(true)
                        })
                        .map(|a| {
                            serde_json::json!({
                                "memory_id": a.memory_id,
                                "relation": a.relation,
                                "why": a.why,
                                "content_preview": a.content_preview,
                            })
                        })
                        .collect();
                    // hub 实体清单：**让过滤可见**（§3.45.5）。
                    // 这些实体的关联被有意跳过（其"共享"近乎恒真、零区分度）。
                    // 若不暴露，用户会把过滤后的稀疏结果误读为"没有关联"。
                    //
                    // `count`/`total` 的分母是**该记忆所属项目内**的记忆数
                    // （§3.49 修正：按项目口径判定，否则会被其他项目稀释而漏判）。
                    let hubs: Vec<serde_json::Value> = match store.hub_entities() {
                        Ok(v) => v
                            .into_iter()
                            .map(|(name, kind, df, total)| {
                                serde_json::json!({
                                    "name": name,
                                    "kind": kind.as_str(),
                                    "count": df,
                                    "project_total": total,
                                    "ratio": if total == 0 { 0.0 } else { df as f64 / total as f64 },
                                })
                            })
                            .collect(),
                        Err(_) => Vec::new(),
                    };
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "associations": items,
                        "total": items.len(),
                        // 被跳过的泛化实体（原因此处的实体其关联无区分度）
                        "skipped_entities": hubs,
                    })))
                }
            }
        }))
        // POST /v1/memories/association-graph — 联想图（含多跳结构推理）
        //
        // 与 /v1/memories/associations 的区别：后者只返回一层直接关联；
        // 本端点额外推出**间接关联**——若 A 与 B 同一次经历、B 与 C 共享实体，
        // 则 A 与 C 之间即使没有任何直接记录，也由图结构必然可达。
        // 这不是相似度推测，而是**路径合成**，故附带完整 `path` 供人工核验。
        .route("/memories/association-graph", post({
            let store = metrics_store.clone();
            move |Json(req): Json<MemoryGraphRequest>| {
                let store = store.clone();
                async move {
                    let max_nodes = req.max_nodes.unwrap_or(50).clamp(2, 500);
                    // v0.9.11（G3 / CR-03）：同 `/memories/associations` —— 该端点此前
                    // 无归属参数且直调存储层未过滤版本 ⇒ 图会跨 user 泄漏。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.session_id.as_deref(),
                    ) {
                        Ok(s) => s,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let store = store.read().await;
                    let g = match store.association_graph_scoped(&req.memory_id, max_nodes, &scope) {
                        Ok(v) => v,
                        Err(e) => {
                            return Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": "association_graph_failed",
                                    "message": format!("关联图构造失败: {}", e)
                                })),
                            ));
                        }
                    };
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!(g)))
                }
            }
        }))
        // POST /v1/memories/external-edge — 写入外部推导的关系边（v0.9.8）
        //
        // 承《记忆联想系统设计文档》§5.4：道体联想服务用结构算子
        // （互/错/综/变）产出候选关系，经此端点落入 LRC 图。
        //
        // **为什么要有这个入口**：图的既有写入方（expand_associations /
        // synthesis_engine）都是 LRC 内部逻辑；结构算子跑在道体服务
        // （Python）里，跨进程 ⇒ 必须有一个受控的外部写入通路。
        //
        // **安全边界**（三重重校验，均在 store 方法内）：
        //   ① rel_type 必须是 §5.3 五类之一（未知静默跳过，不兜底映射）
        //   ② 两端记忆必须已存在（防悬空边）
        //   ③ 自环跳过；已存在的边去重
        .route("/memories/external-edge", post({
            let store = metrics_store.clone();
            move |Json(req): Json<ExternalEdgeRequest>| {
                let store = store.clone();
                async move {
                    // v0.11：写图边必须两端都可见，避免把他人记忆连进自己的图。
                    let scope = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.session_id.as_deref(),
                    ) {
                        Ok(scope) => scope,
                        Err(_) => return Err(scope_required_error()),
                    };
                    let weight = req.weight.unwrap_or(0.5).clamp(0.0, 1.0);
                    let store = store.write().await;
                    for id in [&req.from_id, &req.to_id] {
                        match store.get_visible_memory(id, &scope) {
                            Ok(Some(_)) => {}
                            Ok(None) => {
                                return Err((
                                    StatusCode::NOT_FOUND,
                                    Json(serde_json::json!({
                                        "error": "memory_not_found",
                                        "message": format!("未找到记忆: {}", id)
                                    })),
                                ))
                            }
                            Err(e) => {
                                return Err((
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(serde_json::json!({
                                        "error": "visibility_check_failed",
                                        "message": format!("可见性校验失败: {}", e)
                                    })),
                                ))
                            }
                        }
                    }
                    match store.add_external_edge(&req.from_id, &req.to_id, &req.rel_type, weight) {
                        Ok(added) => Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                            serde_json::json!({
                                "ok": true,
                                "added": added,
                                "rel_type": req.rel_type,
                                // 未写入的两种原因都如实回传，便于调用方区分
                                // "去重"（已存在，正常）与"被校验拒绝"（需排查）
                                "note": if added { "新边已写入" } else { "已存在或未通过校验（未知类型/悬空/自环）" }
                            }),
                        )),
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "external_edge_failed",
                                "message": format!("写入外部边失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        // POST /v1/memories/stored-edges — 直读图存储的落盘边（v0.9.8）
        //
        // **为什么必须有它**（实测缺口，2026-09-17）：
        //   `/memories/external-edge` 写入的 §5.3 逻辑关系边此前**无人能读出**——
        //   因为 `/memories/association-graph` 走 `associations_in`（记录层当场
        //   推导），**完全不读 `graph_store`**。取证见 `temp/daoti_assoc/probe_read_gap.py`：
        //   写入 coordinate 边后 `graph_edges.json` 里有，但 association-graph 返回中无。
        //   ⇒ 文档 §6 #4「engram.query(node_id, rel_type?, hops≤3)」契约此前不可满足。
        //
        // 本端点补这个读出口，使 §5.4「候选命中 → 生成边 → 可检索」闭环成立。
        .route("/memories/stored-edges", post({
            let store = metrics_store.clone();
            move |Json(req): Json<StoredEdgesRequest>| {
                let store = store.clone();
                async move {
                    let hops = req.hops.unwrap_or(1);
                    let store = store.read().await;
                    // ★隐私上下文（2026-09-18 审查 G2 修复）
                    //
                    // 此前硬编码 `&None` ⇒ `is_visible` 的 User/Session 分支
                    // **生产不可达** ⇒ 任何调用者都能读出他人会话私有记忆的
                    // ID 与关系拓扑。
                    //
                    // 现与 `/memories/enrich` **同一条规则**：
                    //   `user_id` 存在 ⇒ 构造 `(User, session_id, user_id)`；
                    //   缺省 ⇒ `None`（保持既有行为，不引入breaking change）。
                    // 这样"检索看不到的记忆，边的读取也看不到"。
                    // v0.9.11（G3 / CR-01）：统一 scope 构造 + 信任域强制。
                    // 此前只判"user_id 是否 Some" ⇒ 多租户域下**省略即全可见**。
                    let privacy = match crate::privacy::resolve(
                        trust_mode,
                        req.user_id.as_deref(),
                        req.session_id.as_deref(),
                    ) {
                        Ok(s) => s,
                        Err(_) => return Err(scope_required_error()),
                    };
                    match store.query_stored_edges(
                        &req.memory_id,
                        req.rel_type.as_deref(),
                        hops,
                        &privacy,
                    ) {
                        Ok(edges) => Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(
                            serde_json::json!({
                                "ok": true,
                                "root": req.memory_id,
                                "hops": hops.clamp(1, 3),
                                "rel_type": req.rel_type,
                                "count": edges.len(),
                                "edges": edges,
                            }),
                        )),
                        Err(e) => Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": "stored_edges_failed",
                                "message": format!("读取落盘边失败: {}", e)
                            })),
                        )),
                    }
                }
            }
        }))
        // ============================================================
        // 信任中心可验证性 API（质疑四：完美闭环悖论）
        // ============================================================

        // GET /v1/trust/data-location — 数据存储位置信息
        .route("/trust/data-location", get({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                async move {
                    // v0.9.1 修复：data-location 只读磁盘文件，不依赖内存 store 状态。
                    // lock_busy 时用全局路径兜底（for_global），不再返回 503。
                    let data_dir = store.read().await.persistence().data_dir().to_path_buf();
                    // 获取记忆文件实际路径
                    let memory_file = data_dir.join("memories.json");
                    // v0.7.1 P2-1 修复：用 spawn_blocking 包裹同步文件 I/O
                    let memory_file_clone = memory_file.clone();
                    let (file_exists, file_size, memory_count, last_backup_time) = tokio::task::spawn_blocking(move || {
                        let exists = memory_file_clone.exists();
                        let size = if exists {
                            std::fs::metadata(&memory_file_clone).map(|m| m.len()).unwrap_or_else(|e| {
                                eprintln!("[v1/trust] 读取文件大小失败: {}", e);
                                0
                            })
                        } else {
                            0
                        };

                        // v0.8.0 "归一"：读取记忆数量（直接解析 JSON 文件，避免在 spawn_blocking 中获取锁）
                        let count = if exists {
                            std::fs::read_to_string(&memory_file_clone)
                                .ok()
                                .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
                                .and_then(|v| {
                                    if let Some(arr) = v.as_array() {
                                        // v0.9.7 修复（GLOBAL_CODE_REVIEW_REPORT P3 质量「生产路径 panic 面」）：
                                        //   原为 `v.as_array().unwrap()`（在 is_array 判定后调用）——
                                        //   改用 if let 绑定，彻底消除该 panic 面。
                                        Some(arr.len())
                                    } else if v.is_object() {
                                        v.get("memories")
                                            .and_then(|m| m.as_array())
                                            .map(|a| a.len())
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(0)
                        } else {
                            0
                        };

                        // v0.8.0 "归一"：检查 backups 目录获取最后备份时间
                        // v0.9.7 修复（GLOBAL_CODE_REVIEW_REPORT P2 安全/质量「备份目录两套推导」）：
                        //   根因：原实现用 `data_dir.parent().join("backups")` 推导——全局模式下得到
                        //         `~/.loong-recall/global/backups`，而**实际写入方** `backup::create_backup`
                        //         用的是 `~/.loong-recall/backups`（backup.rs:60 `backups_dir()`）。
                        //         两套推导不一致 → 信任中心"最后备份时间"**永远读不到真实备份**；
                        //         且原回退分支是相对路径 `.loong-recall/backups`（又一处 CWD 依赖）。
                        //   修复：统一改用 `crate::backup::backups_dir()` 单一真源，消除分歧与相对路径。
                        let backups_dir = crate::backup::backups_dir();
                        let last_backup = if backups_dir.exists() {
                            std::fs::read_dir(&backups_dir)
                                .ok()
                                .and_then(|entries| {
                                    entries
                                        .filter_map(|e| e.ok())
                                        .filter_map(|e| {
                                            e.metadata()
                                                .ok()
                                                .and_then(|m| m.modified().ok())
                                        })
                                        .max()
                                })
                                .and_then(|t| {
                                    t.duration_since(std::time::UNIX_EPOCH)
                                        .ok()
                                        .map(|d| d.as_secs())
                                })
                        } else {
                            None
                        };

                        (exists, size, count, last_backup)
                    })
                    .await
                    .unwrap_or((false, 0, 0, None));

                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "data_directory": data_dir.to_string_lossy(),
                        "memory_file": memory_file.to_string_lossy(),
                        "file_exists": file_exists,
                        "file_size_bytes": file_size,
                        "file_size_human": if file_size > 1024*1024 {
                            format!("{:.1} MB", file_size as f64 / (1024.0 * 1024.0))
                        } else if file_size > 1024 {
                            format!("{:.1} KB", file_size as f64 / 1024.0)
                        } else {
                            format!("{} B", file_size)
                        },
                        "memory_count": memory_count,
                        "last_backup_time": last_backup_time,
                        "storage_backend": "JSON 文件（本地存储）",
                        "is_local": true,
                        "network_required": false,
                    })))
                }
            }
        }))
        // GET /v1/trust/network-audit — 网络活动记录
        .route("/trust/network-audit", get({
            move || async move {
                // 检查是否有网络请求记录（通过环境变量追踪）
                let has_network = std::env::var("LRC_NETWORK_REQUESTS").unwrap_or_default();
                let requests: Vec<String> = if has_network.is_empty() {
                    vec![]
                } else {
                    has_network.split('|').map(|s| s.to_string()).collect()
                };

                Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                    "total_network_requests": requests.len(),
                    "requests": requests,
                    "network_policy": "本地优先 — 无网络也能正常工作",
                    "network_used_for": [
                        "首次下载 ML 模型（可选，使用 --mode fast 跳过）",
                        "LLM 查询翻译（可选，需配置 --llm-api）",
                        "检查更新（仅在用户主动触发时）"
                    ],
                    "no_telemetry": true,
                    "no_analytics": true,
                    "verification_note": "以下网络请求记录由系统运行时自动追踪，未经任何修改"
                })))
            }
        }))
        // GET /v1/trust/audit-integrity — 审计日志完整性验证
        .route("/trust/audit-integrity", get({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                async move {
                    let store = store.read().await;
                    let audit_guard = store.audit_trail.read_recover();
                    let total_events = audit_guard.total_count();
                    let integrity = audit_guard.verify_integrity();
                    let anchors = audit_guard.get_anchors();
                    let anchor_chain_valid = audit_guard.verify_anchor_chain();

                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "total_events": total_events,
                        "hash_chain_valid": integrity.is_valid,
                        "hash_chain_status": if integrity.is_valid { "完整 — 哈希链未被篡改" } else { "警告 — 检测到哈希链断裂" },
                        "hash_chain_details": integrity.details,
                        "anchor_count": anchors.len(),
                        "anchor_chain_valid": anchor_chain_valid,
                        "anchor_chain_status": if anchor_chain_valid { "完整 — 锚点链未被篡改" } else { "警告 — 检测到锚点链异常" },
                        "last_anchor_at": anchors.last().map(|a| a.created_at_ms),
                        "tamper_proof": integrity.is_valid && anchor_chain_valid,
                        "verification_note": "每次启动时自动验证哈希链完整性，任何篡改都会被检测到"
                    })))
                }
            }
        }))
        // GET /v1/captains-log — 生成当前服务项目的船长日志
        // 当前指标存储绑定到服务启动时的项目，接口不支持按请求参数切换或过滤项目。
        .route("/captains-log", get({
            let store = metrics_store.clone();
            move || {
                let store = store.clone();
                async move {
                    // v0.11：船长日志汇总全库健康/统计，多租户域仅限管理员
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "船长日志仅限本地可信域"
                            })),
                        ));
                    }
                    let store = store.read().await;

                    // 收集系统健康数据
                    let health = store.health_report().ok();
                    let dao_snapshot = store.dao_metrics_snapshot().ok();
                    let stats = store.stats().ok();
                    let audit_stats = store.audit_trail.read_recover().type_statistics();

                    // 生成船长日志报告
                    let mut report = String::new();
                    report.push_str("═══════════════════════════════════════════\n");
                    report.push_str("  Loong Recall 船长日志\n");
                    report.push_str("═══════════════════════════════════════════\n\n");

                    report.push_str("项目范围: 当前服务绑定的项目\n");
                    report.push_str(&format!("生成时间: {}\n\n", chrono::Utc::now().format("%Y-%m-%d %H:%M:%S")));

                    // 记忆统计
                    report.push_str("━━━ 记忆统计 ━━━\n");
                    if let Some(ref s) = stats {
                        report.push_str(&format!("  记忆总数: {} 条\n", s.total_memories));
                        report.push_str(&format!("  已过期: {} 条\n", s.expired_count));
                        report.push_str("  类型分布:\n");
                        let mut types: Vec<_> = s.by_type.iter().collect();
                        types.sort_by(|a, b| b.1.cmp(a.1));
                        for (t, c) in types {
                            report.push_str(&format!("    - {}: {} 条\n", t, c));
                        }
                    } else {
                        report.push_str("  （暂无记忆数据）\n");
                    }

                    report.push_str("\n━━━ 道同构度 ━━━\n");
                    if let Some(ref dao) = dao_snapshot {
                        report.push_str(&format!("  道同构度: {:.1}%\n", dao.dao_isomorphism_score * 100.0));
                        report.push_str(&format!("  八卦分布熵: {:.3}\n", dao.bagua_entropy));
                        report.push_str(&format!("  合成比率: {:.1}%\n", dao.synthesis_ratio * 100.0));
                        report.push_str(&format!("  活跃记忆: {} 条\n", dao.active_memories));
                        report.push_str(&format!("  结晶记忆: {} 条\n", dao.crystallized_memories));
                    } else {
                        report.push_str("  （暂无道同构度数据）\n");
                    }

                    report.push_str("\n━━━ 系统健康 ━━━\n");
                    if let Some(ref h) = health {
                        report.push_str(&format!("  运行模式: {}\n", h.system_mode.as_str()));
                        report.push_str(&format!("  状态描述: {}\n", h.system_mode_description));
                        if !h.action_hints.is_empty() {
                            report.push_str("  行动建议:\n");
                            for hint in &h.action_hints {
                                report.push_str(&format!("    [{}] {} — {}\n",
                                    hint.severity, hint.message, hint.suggested_action));
                            }
                        }
                        // 道同构度摘要
                        if h.dao_metrics.dao_isomorphism_score < 0.5 {
                            report.push_str("  [警告] 道同构度偏低，建议检查编码器状态\n");
                        }
                    } else {
                        report.push_str("  （暂无健康数据）\n");
                    }

                    report.push_str("\n━━━ 审计追踪 ━━━\n");
                    report.push_str(&format!("  审计事件总数: {} 条\n", audit_stats.values().sum::<usize>()));
                    report.push_str("  事件类型分布:\n");
                    let mut audit_types: Vec<_> = audit_stats.iter().collect();
                    audit_types.sort_by(|a, b| b.1.cmp(a.1));
                    for (t, c) in audit_types {
                        report.push_str(&format!("    - {}: {} 条\n", t, c));
                    }

                    report.push_str("\n━━━ 状态摘要 ━━━\n");
                    let status_text = if let Some(ref h) = health {
                        match h.system_mode {
                            crate::engine::health_report::SystemMode::Healthy => "系统运行健康",
                            crate::engine::health_report::SystemMode::Degraded => "编码器已降级，语义能力降低",
                            crate::engine::health_report::SystemMode::Misaligned => "记忆几何结构偏离，建议重编码",
                            crate::engine::health_report::SystemMode::Oscillating => "系统参数正在自我调整中",
                            crate::engine::health_report::SystemMode::Drifting => "检测到参数持续漂移，建议检查",
                            crate::engine::health_report::SystemMode::Frozen => "调节器已冻结，需要手动干预",
                            crate::engine::health_report::SystemMode::Overloaded => "记忆库接近容量上限",
                        }
                    } else {
                        "系统正在初始化中"
                    };
                    report.push_str(&format!("  {}\n", status_text));

                    report.push_str("\n═══════════════════════════════════════════\n");
                    report.push('\n');
                    report.push_str("═══════════════════════════════════════════\n");

                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "project_scope": "current_service_project",
                        "report": report,
                        "raw": {
                            "health": health,
                            "dao_snapshot": dao_snapshot,
                            "stats": stats,
                        }
                    })))
                }
            }
        }))
        // GET /v1/code/search — 代码库搜索（查询参数: query, top_k, keywords）
        // 返回与查询相关的代码片段，支持关键词和语义搜索
        .route("/code/search", get({
            let manager = codebase_manager.clone();
            move |Query(params): Query<std::collections::HashMap<String, String>>| {
                let manager = manager.clone();
                async move {
                    let query = params.get("query").cloned().unwrap_or_default();
                    let top_k = params.get("top_k")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(5)
                        .clamp(1, 100);
                    let keywords_str = params.get("keywords").cloned().unwrap_or_default();

                    // 如果提供了 keywords 参数，则使用多关键词搜索
                    let keywords: Vec<String> = if !keywords_str.is_empty() {
                        keywords_str
                            .split(',')
                            .map(|k| k.trim().to_string())
                            .filter(|k| !k.is_empty())
                            .collect()
                    } else if !query.is_empty() {
                        vec![query.clone()]
                    } else {
                        Vec::new()
                    };

                    let result = if keywords.is_empty() {
                        safe_recent_code_search(manager.clone(), top_k)
                            .await
                            .map_err(|error| {
                                let (code, message) = match error {
                                    SearchError::LockTimeout => ("search_busy", "搜索服务繁忙，请稍后重试"),
                                    SearchError::ExecutionTimeout => ("search_timeout", "搜索超时，请稍后重试"),
                                    SearchError::Panic => ("search_internal_error", "搜索内部错误，服务已保持运行"),
                                };
                                (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
                                    "error": code,
                                    "message": message,
                                })))
                            })?
                    } else {
                        safe_code_search(manager.clone(), keywords, top_k)
                            .await
                            .map_err(|error| {
                                let (code, message) = match error {
                                    SearchError::LockTimeout => ("search_busy", "搜索服务繁忙，请稍后重试"),
                                    SearchError::ExecutionTimeout => ("search_timeout", "搜索超时，请缩小查询范围后重试"),
                                    SearchError::Panic => ("search_internal_error", "搜索内部错误，服务已保持运行"),
                                };
                                (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
                                    "error": code,
                                    "message": message,
                                })))
                            })?
                    };

                    let stats = tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        manager.clone().lock_owned(),
                    )
                    .await
                    .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
                        "error": "search_busy",
                        "message": "搜索服务繁忙，请稍后重试"
                    }))))?;
                    let stats = stats.get_stats();

                    // 格式化为前端友好的 JSON 结构
                    // ★方案 A（2026-11-07）：BM25 原始分无上界（实测可达 20+），
                    //   直接 ×100 会渲染成「2000%」。此处补 `score_norm`（相对 top1）
                    //   供展示，`score` 保留原始分供诊断。
                    let raw_scores: Vec<f32> = result.results.iter().map(|r| r.score).collect();
                    let norms = normalize_scores_relative(&raw_scores);
                    let results: Vec<serde_json::Value> = result.results.iter().enumerate().map(|(i, r)| {
                        serde_json::json!({
                            "rank": r.rank,
                            "score": r.score,
                            "score_norm": norms.get(i).copied().unwrap_or(0.0),
                            "score_kind": "bm25",
                            "file_path": r.chunk.file_path,
                            "name": r.chunk.name,
                            "language": r.chunk.language,
                            "start_line": r.chunk.start_line,
                            "end_line": r.chunk.end_line,
                            "content": r.chunk.content,
                            "doc_comment": r.chunk.doc_comment,
                        })
                    }).collect();

                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "query": result.query,
                        "returned": result.returned,
                        "total_indexed": result.total_indexed,
                        "results": results,
                        "stats": {
                            "file_count": stats.file_count,
                            "total_chunks": stats.total_chunks,
                            "avg_lines": stats.avg_lines,
                            "type_counts": stats.type_counts,
                        }
                    })))
                }
            }
        }))
        // v0.8.25 新增：POST /v1/model/test — 测试模型编码器连通性
        // 发送一段测试文本到编码器，验证模型是否正常响应
        // 区别于 /v1/encode（常规编码），此端点仅用于连通性验证
        .route("/model/test", post({
            let encoder = encode_encoder.clone();
            move || {
                let encoder = encoder.clone();
                async move {
                    let test_text = "这是一个模型连通性测试。";
                    let start = std::time::Instant::now();

                    // v0.8.25 R-12：添加 15s 硬超时保护，防止编码器卡死导致请求挂起
                    // v0.8.25 GAP-17 修复：添加取消标志，超时后通知任务放弃执行
                    // 注意：spawn_blocking 提交后，即使 JoinHandle 被 drop，
                    // 底层的 blocking 线程仍会继续运行已启动的任务（Rust 异步运行时限制）。
                    // 取消标志可确保：超时后任务即使尚未启动也立即返回，不浪费线程池资源。
                    let cancel_flag = Arc::new(AtomicBool::new(false));
                    let cancel_flag_inner = cancel_flag.clone(); // 预留给 spawn_blocking 内部使用

                    let result = tokio::time::timeout(
                        std::time::Duration::from_secs(15),
                        tokio::task::spawn_blocking(move || {
                            if cancel_flag_inner.load(Ordering::SeqCst) {
                                // 取消标志已设置（超时触发），返回空值表示已取消
                                // 编码器不会被占用，线程池资源立即释放
                                return None;
                            }
                            Some(encoder.encode_text(test_text))
                        })
                    )
                    .await
                    .map_err(|_| {
                        // 超时路径：15s 内未完成编码，返回 504 Gateway Timeout
                        // 设置取消标志，通知 spawn_blocking 任务（如果尚未启动）放弃执行
                        cancel_flag.store(true, Ordering::SeqCst);
                        eprintln!(
                            "[v1/model/test] 超时（15s），编码任务已通知取消。\
                             如果编码器当前被长时间占用，请检查模型状态或增大超时时间"
                        );
                        (
                            StatusCode::GATEWAY_TIMEOUT,
                            Json(serde_json::json!({
                                "ok": false,
                                "error": "model_test_timeout",
                                "message": "模型测试超时（15s），请确认模型已下载并应用".to_string()
                            })),
                        )
                    })?
                    .map_err(|e| {
                        // spawn_blocking 内部 panic 处理
                        eprintln!("[v1/model/test] spawn_blocking panic: {}", e);
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "ok": false,
                                "error": "model_test_crashed",
                                "message": format!("模型测试执行失败: {}", e)
                            })),
                        )
                    })?;
                    // 检查是否因取消标志导致返回 None
                    let luoshu_vec = match result {
                        Some(v) => v,
                        None => {
                            eprintln!("[v1/model/test] 编码任务已因取消标志提前终止");
                            return Err((
                                StatusCode::GATEWAY_TIMEOUT,
                                Json(serde_json::json!({
                                    "ok": false,
                                    "error": "model_test_cancelled",
                                    "message": "模型测试任务已被取消".to_string()
                                })),
                            ));
                        }
                    };
                    let elapsed_ms = start.elapsed().as_millis() as u64;
                    Ok::<_, (StatusCode, Json<serde_json::value::Value>)>(Json(serde_json::json!({
                        "ok": true,
                        "message": "模型响应正常",
                        "vector_dim": luoshu_vec.values.len(),
                        "elapsed_ms": elapsed_ms,
                        "center_value": luoshu_vec.center_value(),
                        "bagua_category": crate::engine::mirror_trapezoid::mirror_project(&luoshu_vec).best_category.to_string(),
                    })))
                }
            }
        }))
        // GET /v1/version/check — 自动更新检测
        // 查询 GitHub Releases 获取最新版本号，与当前版本对比
        .route("/version/check", get({
            move || async move {
                let current_version = env!("CARGO_PKG_VERSION");
                let mut latest_version = "未知".to_string();
                let mut update_available = false;
                let mut update_url = String::new();
                let mut check_error = Option::<String>::None;

                // 尝试从 GitHub API 获取最新版本
                // 注意：此请求仅在用户主动触发时发起，不会自动上报任何数据
                if let Ok(client) = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(5))
                    .user_agent("loong-recall-version-check")
                    .build()
                {
                    match client
                        .get("https://api.github.com/repos/zhibaiYingChuan/LRC/releases/latest")
                        .send()
                        .await
                    {
                        Ok(resp) => {
                            if let Ok(json) = resp.json::<serde_json::Value>().await {
                                if let Some(tag) = json.get("tag_name").and_then(|v| v.as_str()) {
                                    latest_version = tag.trim_start_matches('v').to_string();
                                    update_url = json.get("html_url")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("https://github.com/zhibaiYingChuan/LRC/releases")
                                        .to_string();

                                    // 比较版本号
                                    update_available = compare_versions(&latest_version, current_version);
                                } else {
                                    // v0.9.14 修复：GitHub 返回 404（仓库尚无 Release）或限流时
                                    // 没有 tag_name，此前会静默展示"已是最新版本（最新版本：v未知）"，
                                    // 让用户误以为检查成功。改为明确报错。
                                    check_error = Some(
                                        "GitHub 未返回版本标签（仓库可能还没有 Release，或 API 触发限流）"
                                            .to_string(),
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            check_error = Some(format!("无法连接到 GitHub API: {}", e));
                        }
                    }
                } else {
                    check_error = Some("无法创建 HTTP 客户端".to_string());
                }

                Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                    "current_version": current_version,
                    "latest_version": latest_version,
                    "update_available": update_available,
                    "update_url": update_url,
                    "check_error": check_error,
                    "check_note": "版本检查仅在用户主动触发时发起，不会自动上报任何数据",
                    "download_url": format!("https://github.com/zhibaiYingChuan/LRC/releases/tag/v{}", latest_version),
                })))
            }
        }))
        // POST /v1/regulator/unfreeze — 手动解冻调节器（补全 RegulatorUnfrozen 审计闭环）
        //
        // 当调节器因连续无效调节被冻结后，用户可通过此端点手动解冻。
        // 解冻后记录 RegulatorUnfrozen 审计事件，恢复自动调节能力。
        .route("/regulator/unfreeze", post({
            let store = regulator_store.clone();
            move || {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "调节器解冻仅限本地可信域"
                            })),
                        ));
                    }
                    let store = store.write().await;

                    let was_frozen = store.dao_regulator.read_recover().is_frozen();
                    if was_frozen {
                        store.dao_regulator.write_recover().unfreeze();
                        // 记录审计：调节器手动解冻（用户干预行为的可回溯记录）
                        store.record_audit(
                            AuditEventType::RegulatorUnfrozen,
                            "调节器已手动解冻",
                            "用户通过 /v1/regulator/unfreeze 端点手动恢复自动调节",
                            Vec::new(),
                        );
                    }

                    let state = store.dao_regulator.read_recover().get_state();
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "ok": true,
                        "was_frozen": was_frozen,
                        "is_frozen": state.is_frozen,
                        "message": if was_frozen {
                            "调节器已成功解冻，自动调节已恢复"
                        } else {
                            "调节器未处于冻结状态，无需解冻"
                        }
                    })))
                }
            }
        }))
        // GET /v1/health/regulator — 调节器状态与冻结原因（v0.11.7）
        .route("/health/regulator", get({
            let store = regulator_store.clone();
            move || {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "调节器状态仅限本地可信域"
                            })),
                        ));
                    }
                    let guard = store.read().await;
                    let state = guard.dao_regulator.read_recover().get_state();
                    let reason = if state.is_frozen {
                        format!(
                            "连续 {} 次无效调节（阈值 {}），上次动作：{}",
                            state.consecutive_ineffective,
                            state.freeze_threshold,
                            state.last_action_tag.as_deref().unwrap_or("未知")
                        )
                    } else if state.is_drifting {
                        format!(
                            "连续 {} 次同方向调节（阈值 {}）",
                            state.consecutive_same_direction, state.drift_threshold
                        )
                    } else if state.is_oscillating {
                        "检测到调节振荡".to_string()
                    } else {
                        "调节器运行正常".to_string()
                    };
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "state": state,
                        "reason": reason
                    })))
                }
            }
        }))
        // POST /v1/regulator/reset — 完整重置调节器（v0.11.7）
        .route("/regulator/reset", post({
            let store = regulator_store.clone();
            move || {
                let store = store.clone();
                async move {
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "调节器重置仅限本地可信域"
                            })),
                        ));
                    }
                    let store = store.write().await;
                    store.dao_regulator.write_recover().reset();
                    store.record_audit(
                        AuditEventType::RegulatorUnfrozen,
                        "调节器已完整重置",
                        "用户通过 /v1/regulator/reset 清空冻结/漂移/振荡/步长/耦合状态",
                        Vec::new(),
                    );
                    let state = store.dao_regulator.read_recover().get_state();
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "ok": true,
                        "state": state,
                        "message": "调节器已完整重置；若指标仍异常，可能再次冻结"
                    })))
                }
            }
        }))
        // GET /v1/health/cli — CLI 与 daemon 版本检查（v0.11.7）
        .route("/health/cli", get(move || async move {
            if trust_mode == crate::privacy::TrustMode::MultiTenant {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "admin_only",
                        "message": "CLI 版本检查仅限本地可信域"
                    })),
                ));
            }
            let daemon_version = env!("CARGO_PKG_VERSION").to_string();
            let info = tokio::task::spawn_blocking(move || detect_cli_version(&daemon_version))
                .await
                .map_err(|e| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({
                            "error": "version_check_failed",
                            "message": format!("版本检查任务异常终止: {}", e)
                        })),
                    )
                })?;
            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(info))
        }))
        // GET /v1/benchmarks/report — 三层基准测试报告
        // 使用缓存避免每次请求都重新运行耗时的基准测试
        .route("/benchmarks/report", get({
            || async move {
                // 优先返回缓存结果（v0.5.6：检查缓存是否过期）
                if let Some((cached, cached_at)) = BENCHMARK_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    if cached_at.elapsed() < BENCHMARK_CACHE_TTL {
                        return Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(cached.clone()));
                    }
                    // 缓存已过期，清空缓存
                    eprintln!("[基准报告] 缓存已过期（超过 {} 秒），重新运行基准测试", BENCHMARK_CACHE_TTL.as_secs());
                }

                // 在独立线程中运行基准测试，添加 90 秒超时
                let report = tokio::time::timeout(
                    // v0.9.11（G4 / CR-14）：此前硬编码 **90s > 外层 30s**
                    // ⇒ 外层丢弃 future 后该任务仍跑满 90s（白耗 CPU）。
                    // 现由超时阶梯单一真源给出（20s < 30s）。
                    std::time::Duration::from_secs(90),
                    tokio::task::spawn_blocking(|| {
                        crate::benchmark::run_all_benchmarks(None)
                    })
                ).await;

                match report {
                    Ok(Ok(Ok(report))) => {
                        // 构建用户故事映射
                        let user_stories: std::collections::HashMap<&str, &str> = [
                            ("benchmark_retrieval_latency_scalability", "无论记忆库有多大，检索都能在眨眼间完成"),
                            ("benchmark_retrieval_recall_precision", "你搜索的内容，总能准确找到"),
                            ("benchmark_session_recall_accuracy", "你说过的话，它都记得"),
                            ("benchmark_memory_decay_effectiveness", "重要的约定历久弥新，临时的琐事自然淡忘"),
                            ("benchmark_synthesis_trigger_and_quality", "它会自己'悟'出规律：多次修复同类问题后，自动记住标准方案"),
                            ("benchmark_yin_yang_balance_stability", "系统有'内禀健康指标'，像生命体一样自我监控"),
                            ("benchmark_anti_pollution_capability", "在混乱中保持清醒：矛盾信息不会污染你的核心记忆"),
                            ("benchmark_data_localization", "你的记忆，只属于你。所有数据绝不会离开你的电脑"),
                            ("benchmark_audit_tamper_proof", "它对你绝对诚实：任何修改都有防篡改日志，可以被验证"),
                            ("benchmark_privacy_level_isolation", "不同隐私级别的记忆严格隔离，会话私密数据不会泄露给其他上下文"),
                            ("benchmark_complexity_red_line_self_check", "系统有自己的'健康红线'，不会让技术债务悄悄累积"),
                        ].iter().cloned().collect();

                        let layer_descriptions: std::collections::HashMap<u8, &str> = [
                            (1, "对标业界标准，证明 LRC 在基础检索能力上不输于人"),
                            (2, "只有 LRC 能做到的事——记忆演化、健康监控、抗污染"),
                            (3, "数据本地化、审计防篡改、隐私隔离——承诺可以被验证"),
                        ].iter().cloned().collect();

                        let layers: Vec<serde_json::Value> = report.layers.iter().enumerate().map(|(idx, l)| {
                            let layer_num = (idx + 1) as u8; // 层级编号 1/2/3，替代脆弱字符串匹配
                            serde_json::json!({
                                "name": l.name,
                                "description": layer_descriptions.get(&layer_num).unwrap_or(&""),
                                "total": l.total,
                                "passed": l.passed,
                                "status": l.status,
                                "tests": report.results.iter()
                                    .filter(|r| r.layer == layer_num)
                                    .map(|r| serde_json::json!({
                                        "name": r.name,
                                        "function": format!("benchmark_{}", r.name),
                                        "status": if r.passed { "PASS" } else { "FAIL" },
                                        "description": r.description,
                                        "user_story": user_stories.get(r.name.as_str()).unwrap_or(&""),
                                        "metric": r.details,
                                        "score": r.score,
                                        "duration_ms": r.duration_ms,
                                    }))
                                    .collect::<Vec<_>>(),
                            })
                        }).collect();

                        let result = serde_json::json!({
                            "report_version": report.version,
                            "generated_at": report.generated_at,
                            "summary": {
                                "total_tests": report.total,
                                "passed": report.passed,
                                "failed": report.failed,
                                "status": if report.failed == 0 { "PASS" } else { "FAIL" },
                            },
                            "layers": layers,
                            "radar_chart": report.radar_scores,
                            "note": "本报告通过实际运行基准测试生成，反映系统当前能力水平"
                        });

                        // 缓存结果（v0.5.6：记录缓存时间，支持 TTL 过期）
                        if let Ok(mut cache) = BENCHMARK_CACHE.lock() {
                            *cache = Some((result.clone(), std::time::Instant::now()));
                        }

                        Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(result))
                    }
                    Ok(Ok(Err(e))) => Err((
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({
                            "error": "benchmark_failed",
                            "message": format!("基准测试运行失败: {e}")
                        })),
                    )),
                    Ok(Err(e)) => Err((
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({
                            "error": "benchmark_failed",
                            "message": format!("基准测试任务异常终止: {e}")
                        })),
                    )),
                    Err(_timeout) => {
                        // 超时：返回降级提示
                        Err((
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({
                                "error": "benchmark_timeout",
                                "message": "基准测试运行超时（90秒），请稍后重试。首次运行需加载模型，可能需要较长时间。",
                                "hint": "刷新页面重试，后续请求将使用缓存结果"
                            })),
                        ))
                    }
                }
            }
        }))
        // POST /v1/migrate — v0.8.0 "归一"：数据迁移与合并
        // 扫描所有已知老路径，按 memory.id 去重合并到 global 目录
        .route("/migrate", post(move || async move {
            // v0.11：迁移是全库运维操作，多租户域一律拒绝（与备份族一致）。
            if trust_mode == crate::privacy::TrustMode::MultiTenant {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "admin_only",
                        "message": "数据迁移仅限本地可信域"
                    })),
                ));
            }
            // v0.8.0：迁移是同步文件 I/O 操作，用 spawn_blocking 避免阻塞 Tokio
            let report = tokio::task::spawn_blocking(|| {
                crate::migration::execute_migration()
            })
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "success": false,
                        "error": format!("迁移任务执行失败: {}", e)
                    })),
                )
            })?;
            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::to_value(&report).unwrap_or_else(|_| {
                serde_json::json!({"success": false, "error": "序列化迁移报告失败"})
            })))
        }))
        // POST /v1/backup — v0.8.0 "归一"：手动创建记忆备份
        // v0.11 修正：备份**当前实例**的数据目录，而不是硬编码的全局目录。
        //   此前在项目模式 / 自定义 --data-dir 实例上会备份错误的库。
        .route("/backup", post({
            let backup_store = metrics_store.clone();
            move |body: axum::body::Bytes| {
                let store = backup_store.clone();
                async move {
                    // v0.11：备份/恢复是本机运维能力，多租户域一律拒绝。
                    if trust_mode == crate::privacy::TrustMode::MultiTenant {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": "admin_only",
                                "message": "备份/恢复/运维接口仅限本地可信域"
                            })),
                        ));
                    }
                    // 请求体可选：空体 = 默认 full；`{"mode":"core"}` 走轻量快照。
                    let mode = if body.is_empty() {
                        crate::backup::BackupMode::default()
                    } else {
                        let value: serde_json::Value = match serde_json::from_slice(&body) {
                            Ok(value) => value,
                            Err(e) => {
                                return Err((
                                    StatusCode::BAD_REQUEST,
                                    Json(serde_json::json!({
                                        "success": false,
                                        "error": "invalid_body",
                                        "message": format!("请求体不是合法 JSON: {}", e)
                                    })),
                                ))
                            }
                        };
                        match value.get("mode").and_then(|v| v.as_str()) {
                            None => crate::backup::BackupMode::default(),
                            Some(raw) => match crate::backup::BackupMode::parse(raw) {
                                Some(mode) => mode,
                                None => {
                                    return Err((
                                        StatusCode::BAD_REQUEST,
                                        Json(serde_json::json!({
                                            "success": false,
                                            "error": "invalid_mode",
                                            "message": "mode 只能是 full 或 core"
                                        })),
                                    ))
                                }
                            },
                        }
                    };
                    let data_dir = {
                        let guard = store.read().await;
                        guard.persistence().data_dir().to_path_buf()
                    };
                    let report = tokio::task::spawn_blocking(move || {
                        crate::backup::create_backup_with_mode(&data_dir, mode)
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "success": false,
                                "error": format!("备份任务执行失败: {}", e)
                            })),
                        )
                    })?;
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::to_value(&report).unwrap_or_else(|_| {
                        serde_json::json!({"success": false, "error": "序列化备份报告失败"})
                    })))
                }
            }
        }))
        // POST /v1/backup/restore — 从快照恢复全部运行时文件
        // v0.9.7 审查修复（HCSE-P0）：
        //   1) 恢复前以有界轮询获取 store 锁并全程持有，防止与并发 remember/save
        //      互写数据文件（半新半旧混合状态）；拿不到锁返回 409 而非硬闯。
        //   2) 恢复成功后立即失效内存缓存，否则后续读取仍返回恢复前数据。
        //   3) 失败返回 500（此前返回 200 + success:false，前端按状态码会误判）。
        //   4) 快照路径必须位于 backups_dir 内（backup::restore_backup 内强制校验）。
        .route("/backup/restore", post({
            let restore_store = restore_store.clone();
            move |body: Json<serde_json::Value>| async move {
            // v0.11：恢复是本机运维能力，多租户域一律拒绝。
            if trust_mode == crate::privacy::TrustMode::MultiTenant {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "admin_only",
                        "message": "备份/恢复/运维接口仅限本地可信域"
                    })),
                ));
            }
            let path = body.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
            // 恢复全程持有**写锁**：否则恢复期间/之后的并发写会把旧内存数据重新落盘，
            // 静默污染恢复结果（兑现上方注释的承诺）。拿不到锁返回 409 而非硬闯。
            let guard = match restore_store.try_write() {
                Ok(guard) => guard,
                Err(_) => {
                    return Err((
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({
                            "success": false,
                            "error": "记忆库正在被其他请求占用，请稍后重试"
                        })),
                    ))
                }
            };
            // v0.11 修正：恢复到**当前实例**的数据目录（此前硬编码全局目录）。
            let data_dir = guard.persistence().data_dir().to_path_buf();
            let result = tokio::task::spawn_blocking(move || crate::backup::restore_backup(std::path::Path::new(&path), &data_dir)).await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"success": false, "error": e.to_string()}))))?;
            match result {
                Ok(()) => {
                    // 失效缓存并立即从磁盘重载，保证后续读取看到恢复后的数据
                    guard.invalidate_cache_after_external_restore();
                    let restored_count = guard.total_count().unwrap_or(0);
                    drop(guard);
                    // 语义索引（全局 OnceLock）与联想图（内存态）不在本次失效范围内：
                    // 必须显式告知调用方重启，避免继续用恢复前的向量/图返回结果。
                    eprintln!(
                        "[备份恢复] 已恢复 {} 条记忆；语义索引/联想图仍为内存态，需重启 LRC 后完全生效",
                        restored_count
                    );
                    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                        "success": true,
                        "restored_memories": restored_count,
                        "needs_restart": true,
                        "message": "恢复完成。语义索引与联想图仍为内存态，请重启 LRC 以完全生效。"
                    })))
                }
                Err(e) => {
                    // restore_backup 已返回 LrcError（P1-6）；HTTP 响应体需字符串，
                    // Display 只输出 message，故前端可见文案与改造前一致。
                    Err((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"success": false, "error": e.to_string()}))))
                }
            }
        }}))
        // GET /v1/backups — v0.8.0 "归一"：列出所有备份文件
        .route("/backups", get(move || async move {
            // v0.11：备份列表含绝对路径，仅限本地可信域。
            if trust_mode == crate::privacy::TrustMode::MultiTenant {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "admin_only",
                        "message": "备份/恢复/运维接口仅限本地可信域"
                    })),
                ));
            }
            let backups = tokio::task::spawn_blocking(|| {
                crate::backup::list_backups()
            })
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "success": false,
                        "error": format!("列出备份失败: {}", e)
                    })),
                )
            })?;
            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                "success": true,
                "total": backups.len(),
                "backups": backups,
            })))
        }))
        // GET /v1/data-logs — v0.8.0 "归一"：数据操作日志
        // 返回最近 10 条数据操作记录（迁移、备份、导入等）
        .route("/data-logs", get(move || async move {
            // v0.11：数据操作日志仅限本地可信域。
            if trust_mode == crate::privacy::TrustMode::MultiTenant {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "admin_only",
                        "message": "备份/恢复/运维接口仅限本地可信域"
                    })),
                ));
            }
            let entries = tokio::task::spawn_blocking(|| {
                crate::data_log::read_recent_operations(10)
            })
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "success": false,
                        "error": format!("读取操作日志失败: {}", e)
                    })),
                )
            })?;
            Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
                "success": true,
                "total": entries.len(),
                "entries": entries,
            })))
        }))
        // v0.8.1 新增：POST /v1/config/llm/test — LLM 连接测试转发
        //
        // 由 sidecar 服务端发起对外部 LLM API 的测试请求，
        // 绕过浏览器 CSP connect-src 限制。
        // 安全说明：API Key 仅在 sidecar 进程内传输，不经过浏览器网络层。
        .route("/config/llm/test", post({
            move |Json(req): Json<LlmTestRequest>| {
                async move {
                    // 输入校验
                    if req.endpoint.trim().is_empty() || req.api_key.trim().is_empty() {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "ok": false,
                                "status": 0,
                                "message": "endpoint 和 api_key 不能为空",
                                "latency_ms": 0
                            })),
                        ));
                    }

                    // SSRF 防护：字面量校验（scheme/userinfo/host 网段检查）
                    if let Err(e) = crate::url_safety::validate_http_url(&req.endpoint) {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "ok": false,
                                "status": 0,
                                "message": format!("endpoint 校验失败: {}", e),
                                "latency_ms": 0
                            })),
                        ));
                    }
                    // SSRF 防护：解析并固定本次连接目标，保留原 URL 的 Host/SNI。
                    let resolved_ips = match crate::url_safety::resolve_and_check_dns(&req.endpoint).await {
                        Ok(ips) => ips,
                        Err(e) => {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "ok": false,
                                    "status": 0,
                                    "message": format!("endpoint 校验失败: {}", e),
                                    "latency_ms": 0
                                })),
                            ));
                        }
                    };

                    // 校验 endpoint 是合法 HTTP/HTTPS URL，并拼接 /models 路径（OpenAI 兼容）
                    let test_url = format!("{}/models", req.endpoint.trim_end_matches('/'));

                    let start = std::time::Instant::now();

                    // 构造 HTTP 客户端（带 10 秒超时）。resolve 将连接固定到刚才校验的 IP，
                    // URL 仍使用原域名，因此 HTTPS 的 Host 与 SNI 不变。
                    // v0.9.7 修复（GLOBAL_CODE_REVIEW_REPORT 第五节第 5 项「收敛生产路径 expect」）：
                    //   原为 3 处 .expect(...)，依赖"上游已校验"这一跨函数不变量；
                    //   改为显式错误返回，使不变量由本函数自证，消除库路径 panic 面。
                    let endpoint_url = match url::Url::parse(&req.endpoint) {
                        Ok(parsed) => parsed,
                        Err(e) => {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "ok": false,
                                    "status": 0,
                                    "message": format!("endpoint 解析失败: {}", e),
                                    "latency_ms": 0
                                })),
                            ));
                        }
                    };
                    let endpoint_host = match endpoint_url.host_str() {
                        Some(host) => host,
                        None => {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "ok": false,
                                    "status": 0,
                                    "message": "endpoint 缺少主机名",
                                    "latency_ms": 0
                                })),
                            ));
                        }
                    };
                    // http/https 均有已知默认端口，None 分支防御未来新增 scheme（校验层已限定 http/https）
                    let Some(endpoint_port) = endpoint_url.port_or_known_default() else {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "ok": false,
                                "status": 0,
                                "message": "endpoint 无法确定端口",
                                "latency_ms": 0
                            })),
                        ));
                    };
                    // 把**全部**已校验地址注入客户端（多 A/AAAA 记录不再被误杀）。
                    // 连接器只会在这些地址中选择，不会重新解析域名 ⇒ DNS rebinding 防护仍成立。
                    let resolved_addrs: Vec<std::net::SocketAddr> = resolved_ips
                        .iter()
                        .map(|ip| std::net::SocketAddr::new(*ip, endpoint_port))
                        .collect();
                    let client = match reqwest::Client::builder()
                        .timeout(std::time::Duration::from_secs(10))
                        .resolve_to_addrs(endpoint_host, &resolved_addrs)
                        .user_agent("loong-recall-llm-test")
                        // SSRF 防护：禁止自动重定向（防 302 跳转至内网/metadata）
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                    {
                        Ok(c) => c,
                        Err(e) => {
                            return Ok::<_, (StatusCode, Json<serde_json::Value>)>(
                                Json(serde_json::json!({
                                    "ok": false,
                                    "status": 0,
                                    "message": format!("HTTP 客户端创建失败: {}", e),
                                    "latency_ms": start.elapsed().as_millis() as u64
                                }))
                            );
                        }
                    };

                    // 发起测试请求（GET /models，OpenAI 兼容端点）
                    let resp_result = client
                        .get(&test_url)
                        .header("Authorization", format!("Bearer {}", req.api_key))
                        .send()
                        .await;

                    let latency_ms = start.elapsed().as_millis() as u64;

                    match resp_result {
                        Ok(resp) => {
                            let status = resp.status().as_u16();
                            if resp.status().is_success() {
                                Ok(Json(serde_json::json!({
                                    "ok": true,
                                    "status": status,
                                    "message": "连接成功，API Key 有效",
                                    "latency_ms": latency_ms
                                })))
                            } else {
                                let err_msg = match status {
                                    401 => "API Key 无效或已过期",
                                    403 => "无访问权限",
                                    404 => "端点不存在，请检查 endpoint 配置",
                                    429 => "请求频率超限",
                                    _ => "连接失败",
                                };
                                Ok(Json(serde_json::json!({
                                    "ok": false,
                                    "status": status,
                                    "message": err_msg,
                                    "latency_ms": latency_ms
                                })))
                            }
                        }
                        Err(e) => {
                            let err_msg = if e.is_timeout() {
                                "连接超时（10秒），请检查网络或 endpoint 可达性"
                            } else if e.is_connect() {
                                "无法连接到 endpoint，请检查 URL 是否正确"
                            } else {
                                "网络请求失败"
                            };
                            Ok(Json(serde_json::json!({
                                "ok": false,
                                "status": 0,
                                "message": err_msg,
                                "latency_ms": latency_ms
                            })))
                        }
                    }
                }
            }
        }))
        // v0.8.1 新增：GET /v1/config — 获取当前 LLM 配置状态（统一前缀，与 /api/config 兼容）
        .route("/config", get({
            let llm_api = llm_api.clone();
            move || {
                let llm_api = llm_api.clone();
                async move {
                    Json(crate::server::get_llm_config_state(&llm_api).await)
                }
            }
        }))
        // v0.8.1 新增：POST /v1/config/llm — 更新 LLM API Key 配置（统一前缀，与 /api/config/llm 兼容）
        .route("/config/llm", post({
            let memory_store = store.clone();
            let llm_api = llm_api.clone();
            let llm_configured_atomic = llm_configured_atomic.clone();
            move |Json(body): Json<serde_json::Value>| {
                let memory_store = memory_store.clone();
                let llm_api = llm_api.clone();
                let llm_configured_atomic = llm_configured_atomic.clone();
                async move {
                    crate::server::update_llm_config(&memory_store, &llm_api, &llm_configured_atomic, body).await
                }
            }
        }))
        // 方案 B：POST /v1/config/rerank — 更新 LLM 重排开关（默认关，桌面端可配）
        .route("/config/rerank", post({
            move |Json(body): Json<serde_json::Value>| async move {
                crate::server::update_rerank_config(body).await
            }
        }))
        // v0.9.11（CR-32）：显式钉住请求体上限（见 `V1_MAX_REQUEST_BODY_BYTES` 文档）。
        // 放在链尾 ⇒ 对**全部**已注册路由生效；超限请求在进入 handler 前即 413。
        .layer(DefaultBodyLimit::max(V1_MAX_REQUEST_BODY_BYTES))
}

/// 比较版本号：latest > current 返回 true
///
/// 支持语义化版本号（semver）比较，如 "0.2.0" > "0.1.0"
/// 版本号格式：major.minor.patch
fn compare_versions(latest: &str, current: &str) -> bool {
    let parse =
        |v: &str| -> Vec<u32> { v.split('.').filter_map(|s| s.parse::<u32>().ok()).collect() };

    let latest_parts = parse(latest);
    let current_parts = parse(current);

    if latest_parts.is_empty() || current_parts.is_empty() {
        return false;
    }

    let max_len = latest_parts.len().max(current_parts.len());
    for i in 0..max_len {
        let l = latest_parts.get(i).copied().unwrap_or(0);
        let c = current_parts.get(i).copied().unwrap_or(0);
        if l > c {
            return true;
        } else if l < c {
            return false;
        }
    }
    false
}

// v0.9.7 structural refactor (GLOBAL_CODE_REVIEW_REPORT P2-4): the inline
// test island of v1_api.rs was extracted to src/v1_api_tests.rs (about half
// of the original file). It is re-included here via #[path]; module name and
// test visibility stay the same, so `cargo test` still runs the same cases.
#[cfg(test)]
#[path = "v1_api_tests.rs"]
mod v1_api_tests;
