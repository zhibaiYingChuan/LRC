//! ============================================================
//! 许可证: Apache 2.0
//! 本文件实现记忆存储管理层，属于公开层 (Layer 1)。
//! ============================================================
//!
//! 记忆存储管理器 (MemoryStore) — 架构概览
//!
//! MemoryStore 是记忆领域的 Aggregate Root，协调以下子系统：
//!
//! ┌─────────────────────────────────────────────────────────┐
//! │                    MemoryStore                         │
//! │  (协调层 — 薄封装，委托给专业引擎)                      │
//! ├─────────────────────────────────────────────────────────┤
//! │  • 写入/更新/删除 (remember, forget, update_memory)     │
//! │  • 检索 (recall, trapezoid_focus_recall)               │
//! │  • 列表/统计 (list_memories, stats)                    │
//! │  • 归档 (archive_expired)                             │
//! │  • 修正 (correct_memory, unfold_memory)               │
//! ├─────────────────────────────────────────────────────────┤
//! │  委托子系统:                                           │
//! │  ┌──────────────────┐  ┌──────────────────────────────┐ │
//! │  │ SynthesisEngine  │  │ DaoRegulator                 │ │
//! │  │ (合成引擎)        │  │ (道同构度调节器)              │ │
//! │  │ • 簇发现          │  │ • 健康检测                   │ │
//! │  │ • 摘要生成        │  │ • 自适应调节                 │ │
//! │  │ • 洛书合成        │  │ • 振荡防护                   │ │
//! │  └──────────────────┘  └──────────────────────────────┘ │
//! │  ┌──────────────────┐  ┌──────────────────────────────┐ │
//! │  │ SynthesisJournal │  │ DaoMetrics                   │ │
//! │  │ (合成日志)        │  │ (道同构度指标)                │ │
//! │  │ • 事件记录        │  │ • 幻和偏离度                 │ │
//! │  │ • 质量反馈        │  │ • 八卦熵                     │ │
//! │  │ • 命中追踪        │  │ • 合成比率                   │ │
//! │  └──────────────────┘  └──────────────────────────────┘ │
//! └─────────────────────────────────────────────────────────┘
//!
//! 调试入口：
//!   - 合成行为异常 → 查看 SynthesisJournal 日志 + SynthesisEngine 配置
//!   - 检索结果异常 → 查看 trapezoid_focus_recall 的 ROI 参数
//!   - 系统健康异常 → 查看 DaoRegulator 的调节历史 + DaoMetrics 快照
//!
//! ============================================================

use crate::lock_ext::{LockExt, MutexExt};
use std::collections::HashMap;
use std::sync::Arc;

use crate::engine::audit_trail::{AuditEventType, AuditTrail};
use crate::engine::complexity_budget::ComplexityBudget;
use crate::engine::dao_metrics::DaoMetrics;
use crate::engine::dao_regulator::{DaoRegulator, RegulationAction};
use crate::engine::health_report::HintEscalationTracker;
use crate::engine::health_report::{generate_health_report, SystemHealthReport};
#[cfg(not(feature = "ml"))]
use crate::engine::luoshu_encoder::LuoShuEncoder as HybridLuoShuEncoder;
use crate::engine::luoshu_encoder::LuoShuVector;
#[cfg(feature = "ml")]
use crate::engine::luoshu_encoder_ml::HybridLuoShuEncoder;
use crate::engine::memory_gc::{GcStats, MemoryGarbageCollector, MemoryInfoQuery, MemorySnapshot};
use crate::engine::memory_state_machine::MemoryStateMachine;
use crate::engine::mirror_trapezoid::{
    bagua_name_to_index, bagua_ring_distance, mirror_project, recursive_unfold, TrapezoidROI,
};
use crate::engine::synthesis_engine::{
    jaccard_with_terms, JaccardTerms, SynthesisConfig, SynthesisEngine, SynthesisPlan,
};
use crate::engine::synthesis_journal::SynthesisJournal;
use crate::engine::user_feedback::{
    AffectedMemoryInfo, ImplicitSignal, MemoryGraphQuery, UserFeedback,
};
use crate::graph_store::{EdgeType, GraphMemoryStore, MemoryEdge};
use crate::memory_types::{
    DecayConfig, EntityKind, EventEntity, Importance, Memory, MemoryType, PrivacyLevel,
};
use crate::persistence::{AssocFrequency, Persistence, PersistenceError};

/// 多模态检索命中项（v0.11.7）。
///
/// 字段刻意分开保留 `text_score` / `clip_score`：用户需要知道"为什么这张图
/// 被排前面"——是说明文字命中（可复核），还是跨模态相似（模型判断）。
#[derive(Debug, Clone)]
pub struct MultimodalHit {
    /// 命中的图片记忆（含 `asset_hash` / `caption`）
    pub memory: Memory,
    /// CLIP 余弦（模型未加载或该条无向量时为 `None`）
    pub clip_score: Option<f32>,
    /// BM25 文本分（已按候选内最大值归一化到 0~1）
    pub text_score: f32,
    /// 融合后的最终分（0~1 量级，仅用于候选内排序）
    pub final_score: f32,
}

/// 记忆写入性能剖析输出
///
/// v0.9.7 修复（GLOBAL_CODE_REVIEW_REPORT P2-1「use 语句被函数截断」）：
///   该函数原被插在 `use` 块中间（`complexity_budget` 与 `dao_metrics` 两行 use 之间），
///   把连续的导入声明切成两段，损害可读性。现移至全部 `use` 声明之后。
pub(crate) fn emit_remember_profile(line: String) {
    eprintln!("{line}");
    if let Some(path) = std::env::var_os("LRC_PROFILE_REMEMBER_FILE") {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes());
        }
    }
}

/// BM25 检索评分参数（v0.8.50 检索质量修复）：
/// 替代朴素 TF-IDF 的线性文档长度归一，抑制长文档（如大段源码/文档节选种子记忆）
/// 被过度稀释的问题。k1 控制词频饱和、b 控制长度归一强度，取 Lucene/ES 常用默认值。
const BM25_K1: f32 = 1.2;
const BM25_B: f32 = 0.75;

/// 标准 BM25 IDF：`ln(1 + (N - df + 0.5) / (df + 0.5))`。
///
/// v0.11.6 修复：旧式 `ln((N+1)/(df+1)) + 1` 给常见词设了 1.0 的权重下限，
/// 在 LongMemEval 232 上被同协议 BM25 基线反超（Session 92.24% vs 94.83%）。
/// 根因是 "what/did/with" 这类高频词仍能贡献接近 1 的分数，稀释了
/// "degree/graduate" 等实义词的区分度。标准 BM25 IDF 让 df→N 的常见词
/// 权重趋近 0，稀有词权重更高。
pub(crate) fn bm25_idf(n_docs: f32, df: usize) -> f32 {
    debug_assert!(
        df as f32 <= n_docs,
        "BM25 IDF: df({df}) 不能超过 n_docs({n_docs})"
    );
    (1.0 + (n_docs - df as f32 + 0.5) / (df as f32 + 0.5)).ln()
}

/// 语义向量域过滤权重（v0.8.52）：
/// deep 路洛书向量是纯字符位置统计特征（density/entropy/position_weight），不含词义，
/// 短 query 与无关长记忆的余弦区分度低，实测 dev 库 32 组 query 中 deep top1 与 query
/// 零词面重合 23/32。在余弦之外叠加词面域重合分（候选池内平滑 IDF 加权），
/// final = 余弦 + LEX_DOMAIN_WEIGHT * (词面域分 / 域内最大值)，
/// 域外高余弦记忆无词面加分自然沉底。词面域是内容锚，不涉及八卦元数据，遵循方案 §3.5。
/// 权重可通过环境变量 LRC_DEEP_LEX_DOMAIN_WEIGHT 覆盖（阶段 B scale 消融用），默认 0.25。
const LEX_DOMAIN_WEIGHT: f32 = 0.25;

/// deep 路候选池的**绝对下限**（防御退化，不是上限）。
///
/// ## v0.9.12 语义变更：门④（ROI 几何聚焦）由「限定成员」改为「只影响优先级」
///
/// 实测（LongMemEval oracle 带标注探针；库=115 / top_k=100；**同一份库**、
/// 只切换检索开关，逐字节可比；R_lib=0.9914 ⇒ 写入侧几乎无损失，
/// 全部差距在检索侧）：
///
/// | 开关 | R_sim | R_union | P_noise |
/// |---|---|---|---|
/// | 三门全开（旧默认） | 0.8879 | 0.8966 | 0.8283 |
/// | 单独关③（八卦剪除） | 0.8879 | 0.9052 | 0.8283 |
/// | **单独关④（ROI 聚焦）** | **0.9397** | **0.9569** | **0.8183** |
/// | 关③④⑤ | 0.9397 | 0.9483 | 0.8183 |
///
/// **结论：召回代价几乎全部来自 ④；③ 的效应为 0.0pp。** 且关④后纯净率
/// `P_noise` 不升反降 ⇒ ④ 的成员限制**只丢召回、不买纯净**。
/// 机理：出口 `top_k` 截断**本身就限定了噪声上限**；在截断之前按几何块
/// 删除候选，被删者连参与竞争的资格都没有，而它腾出的名额由更差的候选填补。
///
/// ⇒ 故只改 ④：ROI 仍按几何密度**优先**占据候选预算前排，但**不再排除**
/// 未被它选中的合格候选——它们按（环形距离就近、其次洛书余弦）补足预算。
///
/// ## 2026-11-05 追加：门③（八卦硬剪除）也已移除
///
/// 用户裁定 + 实验依据：**洛书的定位是标签/组织/可视化/存储路由，不是检索剪枝**。
/// 上表已显示 ③ 的召回效应为 0.0pp；文档 §1.24/§1.25 进一步证明 64 卦硬剪枝
/// 只保留 8.3% 目标、软加权把 top1 从 0.633 打到 0.183 ⇒ 结构编码在检索路径上
/// 两种用法都不可行。现环形距离只作**排序优先级**，不再排除任何候选。
///
/// （该判定由 CSCD 四阶推理给出：删除语义 → 非破坏性降权；并以 top-1 命中率
/// 作为回归门禁，防止 v0.8.50「跨卦记忆顶掉 top1」的污染事故重演。
/// 本次变更保留词面域/活性偏置/道体再校验，故 top1 风险面未扩大。）
///
/// **本常量现在的含义**：候选池绝对下限（防 `top_k=0` 等退化输入导致空池）；
/// 真实预算 = `filter.top_k`，由调用方决定（deep 路传 `top_k × 2`）。
const MIN_DEEP_CANDIDATES: usize = 2;

/// 对照模式（`LRC_DEEP_BAGUA_PRUNE=1`）下，预算回填允许的最大环形距离。
///
/// 默认路径**不使用**本常量（门③ 已移除，回填不排除任何候选）。
/// 仅在显式开启旧硬剪除做 A/B 对照时，回填才沿用旧语义（≤2），
/// 以免把 ③ 明确拒绝的远端跨卦候选经回填重新拉回、使对照失真。
const DEEP_BACKFILL_MAX_RING: u8 = 2;

/// hub 实体判定·文档频率占比阈值（v0.9.7，PREREG §3.45.5）
///
/// **问题**：过于泛化的实体会产生海量零区分度的假关联。
/// 实测（§3.45.5）一个真实样例库中，`shared_entity` 关联的 **95.7%** 来自
/// 两个项目名型实体（`玄盾` 出现于 70% 记忆、`LRC` 出现于 30%），
/// 它们"共享"近乎恒真 ⇒ 不是关联，是噪声。**假关联比无关联更糟**——污染用户信任。
///
/// **阈值取值依据（实测定标，非拍脑袋）**：在 53 条真实记忆上实测实体 df 分布，
/// 存在**极宽的断层**：
///
/// | 实体类型 | df / 总数 | 占比 |
/// |---|---|---|
/// | 项目名型（hub） | 37 / 16 | **69.8% / 30.2%** |
/// | 具体产物型（有效） | 1 ~ 7 | **1.9% ~ 13.2%** |
///
/// ⇒ 断层位于 13.2% 与 30.2% 之间，取 **0.20** 居中，
/// 两侧各留 ≥6.8pp 余量 ⇒ **对样本波动鲁棒**（详见 `temp/hub-calib.py` 输出）。
///
/// **为什么不需要语义判断**（承 §3.45.8 方法论 99）：
/// 该判定只用频次统计，**不涉及"两个实体是否同一对象"的语义问题**，
/// 因此可以自动执行——这与"判断两条记忆是否真的同一次经历"（需知情者）
/// 是完全不同的两类问题。
///
/// **⚠ 分母必须按项目内计算，不能用全库（§3.49 修正）**：
/// 初版用**全库占比**判定，在多项目混合库中会**系统性漏判**——
/// 实测：`app.js` 在 LRC 项目内占 **43.8%**（典型前端主文件，应判为 hub），
/// 但全库占比仅 **13.2%**（因分母混入 37 条玄盾记忆而被**稀释**）⇒ 未被拦下，
/// 结果它单独贡献了 **43.2% 的间接边**（95/220 条），成为最大的假关联源。
/// ⇒ 现改为**按记忆所属 project 分组统计 df**（见 [`MemoryStore::hub_entities`]），
/// 无 project 的记忆归入 `_global_` 组。同一实体在**任一**项目内达阈值即判为 hub。
const HUB_ENTITY_DF_RATIO: f32 = 0.20;

/// hub 实体判定·文档频率绝对下限
///
/// **用途**：小库（记忆数很少）时占比法会误伤——例如全库仅 5 条记忆时，
/// 出现 2 次的实体占比 40% 会被误判为 hub，但它显然是具体产物。
/// 要求 df **同时** 达到此绝对下限才可能是 hub。
///
/// 取值 5：低于 5 条记忆共享的实体，其关联对最多 C(4,2)=6 对，
/// 规模上不构成"噪声淹没信号"的问题，无需过滤。
const HUB_ENTITY_MIN_DF: usize = 5;

/// 候选索引的 **hub term** 判定·文档频率占比阈值（2026-11-05）
///
/// **问题**：候选索引按 term 取并集，只要查询里有一个"几乎每条记忆都有"的
/// 高频词（如模板词、项目名），候选集就等于全库 ⇒ 索引完全失去剪枝能力。
/// 实测（7048 条合成库）：查询含共享短语时，索引路径 66ms vs 全库扫描 54ms，
/// 索引反而更慢（多付了索引查询与 id→position 映射）。
///
/// **做法**：把 posting 规模超过 `占比阈值 × 库规模` 的 term 判为 hub，
/// **不参与候选生成**。这不是启发式——有可证明的无损条件（见
/// [`MemoryStore::hub_filter_is_lossless`]）：若查询中 hub term 的数量
/// `< 阈值 × 查询的 Jaccard token 数`，则任何 Jaccard ≥ 阈值的记忆
/// 必然共享至少一个非 hub term ⇒ 排除 hub term 不会漏召回。
///
/// 取值 0.20 与 [`HUB_ENTITY_DF_RATIO`] 一致（同一"泛化词"直觉，便于解释）。
const HUB_TERM_DF_RATIO: f32 = 0.20;

/// hub term 判定·文档频率绝对下限（小库保护，理由同 [`HUB_ENTITY_MIN_DF`]）
const HUB_TERM_MIN_DF: usize = 5;

/// 间接关联（2 跳）的**中间节点数上限**
///
/// **用途**：`expand_associations` 的第二层从"已补入的 1 跳结果"里挑中间节点
/// 再走一步。若不限制中间节点数，每个 1 跳结果都要做一次
/// `associations_in`（每次含全库遍历 + 查表），会被放大成
/// `max_out × O(全库)`。
///
/// **取值 3**：与 `max_out` 的默认量级（server 侧 `ASSOCIATION_EXPAND_MAX = 3`）
/// 对齐 —— 中间节点数不超过"起点数"，避免第二层的成本超过第一层。
/// 这是**成本约束**而非质量阈值：中间节点再多也只是产出更多候选，
/// 而配额（`max_out`）决定了最终留下几条。
const INDIRECT_MID_MAX: usize = 3;

/// 判定某实体是否为 hub（过于泛化、关联无区分度）
///
/// 判据 = **占比高（≥[`HUB_ENTITY_DF_RATIO`]）且绝对频次足够（≥[`HUB_ENTITY_MIN_DF`]）**。
/// 双条件设计的原因见两常量各自的文档。
fn is_hub_entity(df: usize, total: usize) -> bool {
    if total == 0 {
        return false;
    }
    df >= HUB_ENTITY_MIN_DF && (df as f32) / (total as f32) >= HUB_ENTITY_DF_RATIO
}

/// 自动事件推断·时间窗口（秒）= 1 小时（v0.9.8，PREREG §3.54）
///
/// **为什么需要自动事件**：`event_id` 是"共同经历"的唯一载体，但实测
/// 真实库填写率 **0.00%**（§3.51）——记录层联想因此**产出恒为 0**。
/// 而"同项目 + 同一小时写入"是**客观事实**（不需要任何用户判断），
/// 实测覆盖 **70.7%（global）/ 90.4%（dev）**，且抽样证实桶内确实是
/// **同一次连续工作**（如 CSCD 08:01→08:59 的重构→Phase2→Phase4→审查）。
///
/// **窗口取值依据（实测定标，非拍脑袋）**：
///
/// | 窗口 | 覆盖率(global) | 关联对 | 大桶纯度 |
/// |---|---|---|---|
/// | **1h** | **70.7%** | **627** | 0.0474（稳定） |
/// | 2h | 79.1% | 945 | 0.0486 |
/// | 4h | 84.9% | 1305 | 0.0438 |
/// | 8h | 89.6% | **1908** | **0.0365**（明显下降） |
///
/// ⇒ 1h 用 3 倍少的关联对换取足够覆盖，且纯度不随窗口放大而退化。
const AUTO_EVENT_WINDOW_SECS: i64 = 3600;

/// 自动事件推断·**批量写入排斥**阈值（秒/条）（v0.9.8，实测定标）
///
/// **为什么必须排斥**：实测发现"同一小时内"存在两类**截然不同**的桶：
///
/// | 类别 | 时间戳特征 | 实例 |
/// |---|---|---|
/// | **一次经历**（应关联） | 跨度/条数 **≥ 106.6 秒** | CSCD 08:01→08:59 共 14 条 |
/// | **批量写入**（应排斥） | 跨度/条数 **≤ 17.3 秒** | XuanDun 11 条**全在同一秒** |
///
/// 后者是脚本批量导入/测试语料注入（dev 库 32 条在 **3 秒内**写完），
/// 桶内内容互相无关（纯度 0.0027 ≈ 随机）——把它们当作"同一次经历"
/// 会产出**海量假关联**（比不做更糟，污染用户信任）。
///
/// **判据 = 时间跨度 / 条数 < 60 秒**（平均每条不足 1 分钟 ⇒ 非人工可产出）。
/// **断层实测**：坏桶最大 17.3s ↔ 好桶最小 106.6s，**89 秒空白带**，
/// 取 60 居中，两侧各留 >40s 余量 ⇒ 对样本波动鲁棒。
/// **为什么用"跨度/条数"而非"固定条数上限"**：实测两库坏桶规模分布
/// （global 最坏 11 条而好桶有 14 条）⇒ **规模无法区分**，但时间密度可以。
const AUTO_EVENT_MIN_SECS_PER_MEMORY: i64 = 60;

/// 产物标识符（artifact）的**项目内占比** hub 阈值（v0.9.8，实测定标）
///
/// # 为什么需要这一维度（承 PREREG_MEMORY_ASSOCIATION.md §三）
///
/// 实测：`entities` 填写率 **0.00%** ⇒ `shared_entity` 在真实库上**产出恒为 0**；
/// 且各维度覆盖的**记忆子集几乎不重叠**（`same_event_auto` 覆盖日常写入，
/// 谱系维度只覆盖 `synthesis` 类型）⇒ 实测**多维并存率仅 1.02%**
/// （从单条记忆出发能看到 ≥2 种关系类型的比例）。
///
/// §3.54.8 方法论 110 已确立规范：**依赖人工填写的通路，必须同时提供
/// 一条零填写负担的客观替代路径**，判据是覆盖率 <5% 即视为**未激活**。
/// 本维度即 `shared_entity` 的那条替代路径——输入从「人工填 entities」
/// 换成「从正文**形态**检出具体产物标识符」。
///
/// # 为什么这是"形态检出"而非"语义推断"（承 §3.44.5 方法론 97 的边界）
///
/// §3.44.5 禁止"自动推断"，其判据是：**该判断是否需要「对世界做一次判断」**。
/// 本维度只做前一件事、不做后一件：
/// - ✅ **可自动**：「`app.js` 是文件名」——只由这 6 个字符决定，不引用其他记忆、
///   不引用外部世界（属 §3.44.5 明文允许的「格式化/校验」类）
/// - ❌ **留知情者**：「这两条是不是同一次经历」——需理解语义
///
/// 且**不回写 `entities` 字段**、**独立命名 `shared_artifact`**、
/// `why` 显式标注检出方式——与 `same_event_auto` 对 `same_event` 的关系同构
/// （§3.54 已确立的"不越界的自动推断"三约束）。
///
/// # 阈值取值依据（实测定标，非拍脑袋）
///
/// 在 **1283 条真实记忆**（注入语料已实测覆盖率仅 1.0%，不参与标定）上
/// 统计 artifact 的**项目内占比**（承 §3.49：分母必须按项目分层，
/// 用全库分母会稀释而系统性漏判）：
///
/// | 层 | 占比区间 | 实例 | 性质 |
/// |---|---|---|---|
/// | **恒真层（应拦）** | **42.86% ~ 100%** | `Cargo.toml`(100%) / `README.md`(75%) / `app.py`(66.7%) | 出现于多数记忆 ⇒ "共享"近乎恒真 ⇒ 零区分度 |
/// | 断层 | **42.86% → 28.57%（14.29pp）** | — | 最大有效断层 |
/// | 具体产物层（保留） | ≤28.57% | `app.js`(18.2%) / `v1_api.rs`(14.5%) / `commands.rs`(14.3%) | 具体产物 ⇒ 关联有信息量 |
///
/// ⇒ 取 **0.35**：位于断层中点（35.71%）且**两侧各留 ≥6.4pp 余量**。
///
/// # ⚠ 已知未决项（必须如实保留，不得静默）
///
/// **`app.js`（占比 18.24%）会逃过本阈值**，而它单独贡献 **16.04%** 的全部关联对
/// （df=69 ⇒ C(69,2)=2346 对），是全库**最大的单点来源**。
/// 两个选项各有代价，当前**择优保留现状并标注**：
/// - 若降到 0.18 以拦下它，则该阈值**落在连续分布内部**（18.24% / 14.47% /
///   14.29% / …相邻差仅 3~4pp）⇒ 属"拍脑袋"，违反 §3.49.5「无断层则不设阈值」；
/// - 保留 0.35 ⇒ 如实承认 `app.js` 未被拦下。
///
/// **为什么不删除该维度**：即使含 `app.js` 噪声，它仍把多维并存率从 1.02%
/// 提升到 17.35%（**合并口径**，见下），且样例经人工核验为
/// "同一具体函数在不同时间被碰过"的**有效跨会话关联**（`fetchWithTimeout`
/// ↔ v0.8.2 修复 / v0.8.4 审计）——这是 BGE 给不出的类型。
const HUB_ARTIFACT_DF_RATIO: f32 = 0.35;

/// hub artifact 判定·文档频率绝对下限
///
/// 与 [`HUB_ENTITY_MIN_DF`] 同理由：小库时占比法会误伤具体产物
/// （全库 3 条时出现 2 次的占比 66% 但显然是具体文件）。
/// 低于 5 条记忆共享的 artifact 最多 C(4,2)=6 对，不构成噪声淹没。
const HUB_ARTIFACT_MIN_DF: usize = 5;

/// 产物标识符（artifact）词法抽取：后缀长度上限
///
/// **为什么用"形态类"而非后缀白名单**：用户要求「不能是死的映射」——
/// 白名单（50 个后缀的静态表）会让新语言后缀（`.zig`/`.proto`）**静默漏检**。
/// 实测对比（1283 条真实记忆）：
///
/// | 方案 | 覆盖率 | 问题 |
/// |---|---|---|
/// | 固定白名单（50 后缀） | 75.60% | 漏检 48 条（含 `tauri.conf`/`daoti.onnx`/`hello_libc.elf`） |
/// | **形态类（本方案）** | **79.35%** | 多抓 48 条，且正确排除 `v0.9`/`127.0`/`2.35`（版本号/IP，共 2268 次） |
///
/// 形态类判据：**后缀以 ASCII 字母开头、长度 1~8、其余为字母数字**——
/// 该约束天然排除「纯数字后缀」（版本号 `v0.9.8`、浮点 `2.35`、IP `127.0`）。
const ARTIFACT_MAX_SUFFIX_LEN: usize = 8;

/// 产物标识符最小长度（过短的多为短语缩写，非具体产物）
const ARTIFACT_MIN_TOKEN_LEN: usize = 4;

/// 判定某 artifact 是否为 hub（过于泛化、关联无区分度）
///
/// 判据 = **占比高（≥[`HUB_ARTIFACT_DF_RATIO`]）且绝对频次足够（≥[`HUB_ARTIFACT_MIN_DF`]）**。
/// 与 [`is_hub_entity`] 同构——复用同一条纪律（占比型判定的分母必须按项目分层，§3.49）。
fn is_hub_artifact(df: usize, total: usize) -> bool {
    if total == 0 {
        return false;
    }
    df >= HUB_ARTIFACT_MIN_DF && (df as f32) / (total as f32) >= HUB_ARTIFACT_DF_RATIO
}

/// 从正文抽取**形态可识别的产物标识符**（纯形态，无语义判断）
///
/// 扫描规则：把正文按"是否属于标识符字符集"（ASCII 字母/数字/`_`/`-`/`.`）
/// 切成候选 token，再对每个候选套一道形态判据：
///
/// 1. 含至少一个 `.`（点号是"文件名/限定名"的形态特征）；
/// 2. 长度 ≥ [`ARTIFACT_MIN_TOKEN_LEN`]；
/// 3. 以**最后一个点号**为界取后缀，后缀长度 1~[`ARTIFACT_MAX_SUFFIX_LEN`]
///    且**首字符为 ASCII 字母**、其余为字母数字
///    （该条排除版本号 `v0.9.8` / 浮点 `2.35` / IP `127.0.0.1` 的尾段）；
/// 4. 前缀部分至少含一个 ASCII 字母（排除 `1.5` 这类纯数字）；
/// 5. 只取 ASCII（CJK 文本中不会出现"文件名"形态，且避免 CJK 被误切）。
///
/// **为什么不用正则库**：本项目未引入 `regex` 依赖，且本抽取是**手写状态机**
/// 即可完成的线性扫描；引入依赖会为单一用途增加编译期与二进制体积成本。
/// 手写实现的行为已由单元测试逐案锁定（含负向对照）。
///
/// **为什么取"最后一个点号"**：`tauri.conf.json` 的后缀应是 `json` 而非 `conf`；
/// `delivery_audit_v1.3.2.md` 的后缀应是 `md`。取最后一个点号同时让
/// 版本号形态（`v1.3.2.md` 中 `v1.3.2` 被跳过、整串作为前缀）自然成立。
///
/// 返回**去重后**的列表（同一条记忆内同一产物只计一次），保持首次出现顺序。
fn extract_artifacts(text: &str) -> Vec<String> {
    /// 标识符允许的字符：ASCII 字母/数字/下划线/连字符/点号。
    #[inline]
    fn is_ident_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'
    }

    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();

    // 收尾逻辑抽成闭包，供"遇到非标识符字符"与"文本结束"两处复用
    // （避免两处实现漂移——历史上这类收尾漏写导致的静默丢 token 很难察觉）
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            if let Some(tok) = normalize_artifact(cur) {
                if !out.contains(&tok) {
                    out.push(tok);
                }
            }
            cur.clear();
        }
    };

    for ch in text.chars() {
        if is_ident_char(ch) {
            cur.push(ch);
        } else {
            flush(&mut cur, &mut out);
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// 对单个候选 token 套形态判据，通过则归一化为小写返回
///
/// 归一化为小写的原因：`App.js` 与 `app.js` 指同一产物，
/// 大小写差异不应产生两条互不相连的关联。
fn normalize_artifact(tok: &str) -> Option<String> {
    let lower = tok.to_lowercase();
    if lower.chars().count() < ARTIFACT_MIN_TOKEN_LEN {
        return None;
    }
    // 必须以最后一个点号分隔，且两侧都非空
    let idx = lower.rfind('.')?;
    if idx == 0 || idx + 1 >= lower.len() {
        return None;
    }
    let (prefix, suffix) = (&lower[..idx], &lower[idx + 1..]);
    if suffix.chars().count() > ARTIFACT_MAX_SUFFIX_LEN {
        return None;
    }
    // 后缀：首字符必须是 ASCII 字母（排除纯数字后缀 ⇒ 版本号/浮点/IP）
    let mut sfx = suffix.chars();
    let first = sfx.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !suffix.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    // 前缀至少含一个 ASCII 字母（排除 `1.5`、`2026.09` 这类纯数字）
    if !prefix.chars().any(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some(lower)
}

/// artifact 抽取缓存项：内容指纹 + 该正文的 artifact 列表（Arc 便于零拷贝复用）
type ArtifactExtractCache = std::collections::HashMap<String, (u64, std::sync::Arc<Vec<String>>)>;

/// 正文指纹（FNV-1a 64 位）：只用于判断"同一条记忆的正文是否变过"
///
/// 为什么用指纹而不是"写入时主动失效"：正文可能被 merge/合成/重分类等多条路径修改，
/// 逐路径挂钩必然漏（漏一处即产生"用旧正文算出的 artifact 关联"这种静默错误）。
/// 指纹校验把正确性收敛到"内容相同 ⇒ 复用"，与哪条路径改的无关。
fn artifact_content_hash(text: &str) -> u64 {
    fnv1a(0, text.as_bytes())
}

/// 单次遍历构建 artifact 两张表（并复用 `cache` 中"正文未变"的抽取结果）
///
/// # 为什么必须是**单次**遍历
///
/// 修前两张表各扫一遍全库（`artifact_project_ratio` + `artifact_members`），
/// 每次都要对全部正文跑 `extract_artifacts`（逐字符状态机 + 字符串分配）。
/// 线上实测（449,431 条 / 632MB）：一次建表 **17.0 秒**，其中大部分是这**两遍**
/// 抽取。合并为一遍后抽取只做一次，且正文未变的记忆直接命中缓存。
///
/// # 为什么结果与拆分版逐字节一致
///
/// 两张表的插入顺序仍严格是"按 `all` 顺序、按每条记忆内 artifact 出现顺序"，
/// 与拆分版完全相同 ⇒ 后续对 `per_proj` 的 HashMap 迭代顺序、
/// `members` 的 ID 顺序、以及占比并列时的"先到先得"规则都不变。
///
/// 返回 `(两张表, 缓存命中数)`；缓存命中数仅用于计时日志。
fn build_artifact_tables(
    all: &[Arc<Memory>],
    cache: &mut ArtifactExtractCache,
) -> (ArtifactTables, usize) {
    use std::collections::{HashMap, HashSet};

    // 各项目的记忆总数（分母）
    let mut proj_total: HashMap<String, usize> = HashMap::new();
    // (项目, artifact) -> 该 artifact 在该项目内出现的记忆 id 集合
    let mut per_proj: HashMap<(String, String), HashSet<String>> = HashMap::new();
    // artifact -> 出现过它的记忆 ID 列表
    let mut members: HashMap<String, Vec<String>> = HashMap::new();
    // 下一版缓存：只保留当前库中仍存在的记忆（删除的记忆自然被淘汰）
    let mut next: ArtifactExtractCache = HashMap::with_capacity(all.len());
    let mut hits = 0usize;

    for m in all {
        let proj = m.project.as_deref().unwrap_or("_global_").to_string();
        *proj_total.entry(proj.clone()).or_insert(0) += 1;

        let fingerprint = artifact_content_hash(&m.content);
        let arts = match cache.get(&m.id) {
            Some((cached_fp, list)) if *cached_fp == fingerprint => {
                hits += 1;
                std::sync::Arc::clone(list)
            }
            _ => std::sync::Arc::new(extract_artifacts(&m.content)),
        };

        for a in arts.iter() {
            per_proj
                .entry((proj.clone(), a.clone()))
                .or_default()
                .insert(m.id.clone());
            members.entry(a.clone()).or_default().push(m.id.clone());
        }
        next.insert(m.id.clone(), (fingerprint, arts));
    }
    *cache = next;

    // 取"任一项目内占比最大"的那次（与 hub_entity_set 同口径）
    let mut ratio: HashMap<String, (usize, usize)> = HashMap::new();
    for ((proj, a), ids) in per_proj {
        let total = proj_total.get(&proj).copied().unwrap_or(0);
        let df = ids.len();
        let ratio_value = if total == 0 {
            0.0
        } else {
            df as f32 / total as f32
        };
        let entry = ratio.entry(a).or_insert((df, total));
        let cur_ratio = if entry.1 == 0 {
            0.0
        } else {
            entry.0 as f32 / entry.1 as f32
        };
        if ratio_value > cur_ratio {
            *entry = (df, total);
        }
    }

    (ArtifactTables { ratio, members }, hits)
}

/// artifact 维度的两张全库统计表（一次构建，多次复用）
///
/// **为什么把两张表打包**：它们必须**同源构建**（都来自同一次
/// `extract_artifacts` 遍历）——若分别构建，两处抽取实现漂移时
/// 「被 hub 判定的名字」与「实际连接的成员」会不一致，
/// 产生"拦了 A 却仍由 A 连出边"这类静默错误。
/// 打包后**结构上不可能**出现该不一致。
struct ArtifactTables {
    /// artifact → (df, 该项目内记忆数)：用于 hub 判定（占比按项目分层，§3.49）
    ratio: std::collections::HashMap<String, (usize, usize)>,
    /// artifact → 出现过它的记忆 ID 列表：用于展开关联
    members: std::collections::HashMap<String, Vec<String>>,
}

impl ArtifactTables {
    /// 该 artifact 是否应被跳过（过泛化、或成员不足 2 条而无关联可言）
    fn is_skipped(&self, artifact: &str) -> bool {
        let (df, total) = self.ratio.get(artifact).copied().unwrap_or((0, 0));
        if is_hub_artifact(df, total) {
            return true;
        }
        // 只有一条记忆提到它 ⇒ 无关联对可言（但仍可能是有效产物，
        // 只是本维度对它不产出边）
        // 注：此处不用 `is_none_or`（Rust 1.82+），项目 MSRV 为 1.80
        match self.members.get(artifact) {
            None => true,
            Some(ids) => ids.len() < 2,
        }
    }
}

/// 全库派生的联想统计表（v0.9.13 缓存化）
///
/// **为什么需要缓存**：hub 实体表 / 自动事件表 / artifact 两张表都是**全库统计量**，
/// 每次检索都重建一次。线上实测（449,431 条 / 632MB）：`expand_associations`
/// 的「建表」一段需 **17.0 秒**，而这段产出**只取决于数据内容**——两次检索之间
/// 若没有写入，结果必然逐字节相同。
///
/// **失效口径**：`version` 记录建表时的 [`crate::memory_store_cache::MemoryStoreCache::data_version`]。
/// 任何写入（含别的进程写入导致的重载）都会让版本递增 ⇒ 下次取表时版本不等 ⇒ 自动重建。
/// 这保证了"缓存命中 ⇔ 数据未变"，不会读到陈旧统计。
struct AssocTables {
    /// 建表时所依据的数据版本
    version: u64,
    /// hub 实体集合（判定口径见 `hub_entity_set`）
    hub_set: std::collections::HashMap<(String, EntityKind), (usize, usize)>,
    /// 自动事件表（口径见 `auto_event_map`）
    auto_event_map: std::collections::HashMap<String, Vec<(String, i64, String)>>,
    /// 事件索引：`event_id → 记忆下标`（下标按 `all` 顺序升序）
    ///
    /// ★ 2026-10-30：`same_event` 规则原先对每个"有 event_id 的锚点"全库扫一遍，
    /// 实测在 46.7 万条库上每种子固定 0.18s。索引后为 O(同事件条数)，顺序不变。
    event_index: std::collections::HashMap<String, Vec<usize>>,
    /// 反向谱系索引：`来源记忆 ID → 引用它的记忆下标`（下标按 `all` 顺序升序）
    ///
    /// ★ 2026-10-30（性能回归修复）：修前 `associations_in` 的「反向谱系」规则
    /// 对**每个起点**都无条件全库扫一遍（`for m in all`），16 个起点 ⇒ 16 次
    /// 46.7 万条扫描，线上实测逐种子 3.7s（每次 0.23s，全是跨 `all` 的缓存缺失）。
    /// 建一次索引后每次都是 O(命中数)，且**下标按 `all` 顺序升序** ⇒ 产出顺序
    /// 与原全库扫描**逐条一致**（确定性不变）。
    source_index: std::collections::HashMap<String, Vec<usize>>,
    /// 实体索引：`(实体名, 类型) → 含该实体的记忆下标`（下标按 `all` 顺序升序）
    ///
    /// ★ 2026-10-30（性能回归修复）：`associations_in` 的 `shared_entity` 规则
    /// 原先是「每个实体内层全库扫一遍」，而该规则**没有** `if entities.is_empty()`
    /// 之外的短路 ⇒ 只要锚点填了实体，每次调用就固定多付一次全库扫描
    /// （46.7 万条实测 ≈ 0.18s）。按 `all` 顺序建索引后为 O(命中数)，产出顺序不变。
    entity_index: std::collections::HashMap<(String, EntityKind), Vec<usize>>,
    /// artifact 两张表（口径见 [`ArtifactTables`]）
    artifact_tabs: ArtifactTables,
}

/// 判定某个"同项目 + 同窗口"分组是否构成**自动事件**
///
/// 判据：条数 ≥ 2（否则无关联可言）且**不是批量写入**
/// （时间跨度/条数 ≥ [`AUTO_EVENT_MIN_SECS_PER_MEMORY`]）。
///
/// **为什么条数 ≥ 2 才能成为事件**：单条记忆没有"共同经历"可言——
/// 它与谁都不是"同一次"。（但它仍可作 shared_entity 关联的来源。）
fn is_auto_event_cluster(count: usize, span_secs: i64) -> bool {
    if count < 2 {
        return false;
    }
    // 跨度/条数：整数除法在 count 很大时足够（判据本身是量级判断）
    span_secs / (count as i64) >= AUTO_EVENT_MIN_SECS_PER_MEMORY
}

/// 实词集 Jaccard 相似度——**「意外性」的廉价代理**（v0.9.8）
///
/// # 它是做什么的（这是本轮的核心设计）
///
/// 用户对"联想"的价值判据（§3.43.9 逐字）：
/// > 「道体的价值判据不是'能否产出关联图'，而是'**产出的关联图中，
/// >   有多少条是 BGE 给不出的**'」
///
/// 实测（`temp/assoc-bge-giveup.py`，真实库 1285 条 + BGE 全库排名）：
/// 联想产出的对，**BGE 排名中位仅 0.0685**（= BGE top 6.9%）——
/// 即**大部分联想对 BGE 本来就能找到**，那部分没有增量。
///
/// 因此需要"该对是否 BGE 给不出"的判据。精确做法要编码全库（热路径不可接受），
/// 故用本函数做**廉价代理**。实测有效性（`temp/assoc-proxy-test.py`）：
///
/// | 代理 | Spearman（vs BGE 排名） | AUC（判"给不出"） |
/// | --- | --- | --- |
/// | **实词 Jaccard（本函数）** | **−0.6855** | **0.9275** |
/// | 3-gram Jaccard | −0.6678 | 0.9099 |
/// | 字符集 Jaccard | −0.5964 | 0.8748 |
///
/// # 为什么它是"代理"而不是"又一层相似度打分"
///
/// **陷阱检验**（同上脚本）：若代理只是 BGE 的粗粒度版本，那用它筛低相似对
/// 与用 BGE 筛等价 ⇒ 无独立价值。实测**否证了该陷阱**：
/// 代理筛出的低分对与 BGE 低相似对**重叠 Jaccard 仅 0.081**（θ_p=0.02）；
/// 且代理选出的对里 **BGE 给不出率 98.4%**，而随机同量对照仅 65.3%
/// （**+33.1pp**）⇒ 代理确实在**识别意外关联**，不是在复刻 BGE。
///
/// # 词表口径
/// 复用生产既有的 CJK bigram + ASCII 词抽取口径，并过滤泛指虚词
/// （「什么」「怎么」「可以」等）——虚词命中不代表主题相关，
/// 留着会让"两条都在讲废话"的记忆产生虚假高相似（承 §3.47 的泛指 bigram 教训）。
fn content_words(text: &str) -> std::collections::HashSet<String> {
    use std::collections::HashSet;
    // 泛指虚词（单字）：这些字参与组成的 bigram 不携带主题信息
    const GENERIC_CHARS: &[char] = &[
        '的', '是', '了', '在', '和', '有', '就', '不', '人', '都', '一', '上', '也', '很', '到',
        '说', '要', '去', '你', '会', '着', '没', '看', '好', '自', '己', '这', '那', '么', '些',
        '什', '怎',
    ];
    // 泛指 bigram（双字词）：整体是功能短语，非主题

    let lower = text.to_lowercase();
    let mut out: HashSet<String> = HashSet::new();

    // ASCII 词（长度 ≥2，含 `_`/`-`），保留整词以便与 CJK 区分
    let mut buf = String::new();
    let flush_ascii = |buf: &mut String, out: &mut HashSet<String>| {
        if buf.chars().count() >= 2 {
            out.insert(buf.clone());
        }
        buf.clear();
    };
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            buf.push(ch);
        } else {
            flush_ascii(&mut buf, &mut out);
        }
    }
    flush_ascii(&mut buf, &mut out);

    // CJK bigram（跳过含泛指虚词或跨 ASCII 边界的组合）
    let cjk: Vec<char> = lower
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii())
        .collect();
    for w in cjk.windows(2) {
        let (a, b) = (w[0], w[1]);
        if GENERIC_CHARS.contains(&a) || GENERIC_CHARS.contains(&b) {
            continue;
        }
        out.insert(format!("{a}{b}"));
    }
    out
}

/// 实词 Jaccard 相似度（0.0 ~ 1.0）。两文本均无实词时返回 0.0。
fn word_jaccard(
    a: &std::collections::HashSet<String>,
    b: &std::collections::HashSet<String>,
) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f32;
    let union = a.union(b).count() as f32;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

/// 门控：道体预判卦是否参与候选剪枝（**v0.9.8 起默认关闭**）
///
/// `LRC_DAOTI_PREVIEW_PRUNE=1` / `=true` 时开启；未设或其它值 ⇒ 关闭。
///
/// **为什么默认关闭**：该剪枝的第二证据 `daoti_preview_bagua` 与
/// `bagua_index` 同源（均出自洛书编码器 + `mirror_project`），
/// 而 `daoti/PREREG_ACTIVE_DISCOVERY.md` §3.37 已实测该编码**不读语义**——
/// 打乱字符顺序后分类 100% 不变（根因：9 维特征仅含字符密度/字符熵/位置权重），
/// 且真实语料上最大单类占比 99~100%（`data_beir_eval` 3633 条全落同一卦）。
///
/// 抽成独立函数（而非内联 `matches!`）的原因：门控判据是**默认值契约**
/// 的单一事实来源，测试须直接断言本函数而非复刻判据（承方法论 79：
/// 两处实现必然漂移，而漂移后的测试会失去鉴别力）。
pub(crate) fn daoti_preview_prune_enabled() -> bool {
    matches!(
        std::env::var("LRC_DAOTI_PREVIEW_PRUNE").as_deref(),
        Ok("1") | Ok("true")
    )
}

/// 关系类型的中文标签（用于把路径写成人可读的解释）
///
/// 存在的原因：`why` 字段的判据是"**人类可解释**"（用户指引 §六）。
/// 直接输出 `same_event` 这类标识符对用户无意义，必须给出中文说明。
///
/// **注意（§3.49.2）**：间接边的解释**不使用**本函数——
/// 它直接拼接两段的真实 `why`（含具体实体名，如"共享 thing 实体「app.js」"），
/// 因为只写"共享实体"而不写共享的是什么，恰好违背可解释判据。
/// 本函数保留供 `why` 的生成路径与未来按类型聚合展示复用。
pub(crate) fn relation_label(relation: &str) -> &'static str {
    match relation {
        "same_event" => "同一次经历",
        "same_event_auto" => "同期工作记录",
        "shared_entity" => "共享实体",
        "shared_artifact" => "共享具体产物",
        "derived_from" => "结晶来源",
        "crystallized_into" => "被结晶为",
        "evolved_from" => "被更新过",
        "indirect" => "间接关联",
        // ═══ ★符号层（§5.3 逻辑关系）标签（2026-09-18 修 S5）═══
        //
        // ## 此前的问题
        //
        // 符号层边经 `/external-edge` 落图后，会在 `expand_associations`
        // 的并入段被读回并渲染。但那段用的是**本表**，而本表当时没有
        // 这 5 个键 ⇒ 全部落到兜底 `"相关联"` ⇒ 用户拿到一条**无法分辨
        // 是因果、时序还是约束**的联想。
        //
        // 更矛盾的是：同一轮里作者在 `server.rs` 明确写过
        //   「不能复用 relation_label：那是**记录层**标签表，
        //     符号层的 CONSTRAINT/COORDINATE 撞进去会全部落到兜底值
        //     『相关联』，把类型信息抹平。两张表语义不同，必须分开。」
        // 并为此新写了 `structural_rel_label` —— 但它只用在了 MCP 的
        // `/cycle`、`/build_edges` 两个**写入端回显**分区上，
        // **真正落图并进入 recall 的那条路没接上**。
        //
        // ## 修法：把符号层键并入本表，而非让调用方换函数
        //
        // 为什么并入而不是"让调用方改用 structural_rel_label"：
        //   · `relation` 字段存的是**小写**（`EdgeType::as_str()`），
        //     而 `structural_rel_label` 的键是**大写**（COORDINATE/…）
        //     ⇒ 直接换函数会**全部失配**（这是上一轮已有的隐患）。
        //   · 本表已是"关系名 → 中文标签"的**唯一**通用入口，
        //     分散成两表就还会再有第三处漏接。
        //   ⇒ 保留 `structural_rel_label` 供大写输入（道体响应直接回显），
        //     本表覆盖小写输入（图存储读出），两者标签文案**逐字一致**。
        "cause" => "因果",
        "temporal" => "时序",
        "constraint" => "相错（约束）",
        "facilitate" => "变爻（促成）",
        "coordinate" => "相综/互卦（协同）",
        _ => "相关联",
    }
}

/// 该图边类型是否属于**符号层（§5.3 逻辑关系）**。
///
/// 用途：`expand_associations` 的落盘边并入段据此**分区**（2026-09-18 修 S4）。
/// 为什么需要：图里有三类来源不同的边，混在一起会混淆证据性质：
///   · 图存储内生（系统推断）：`contradicts` / `evolves` / `synthesizes_from` / `related_to`
///   · 记录层（记录事实）：`same_event` 等 7 类
///   · 符号层（结构推导）：`cause` / `temporal` / `constraint` / `facilitate` / `coordinate`
pub(crate) fn is_symbolic_edge_type(rel: &str) -> bool {
    matches!(
        rel,
        "cause" | "temporal" | "constraint" | "facilitate" | "coordinate"
    )
}

/// 该图边类型是否属于**记录层**（记录事实）。
///
/// # 生产调用方
///
/// `expand_associations` 的**落图段**用它做白名单：只把记录层关系写进图。
/// （语义上那段就是"记录层关系图化"；符号层边有自己的写入口
/// `/v1/memories/external-edge`，且是**从图里读出来**的，不该再写回。）
///
/// # 与 [`is_symbolic_edge_type`] 一起构成「图边三来源」的完整分类
///
///   · 图存储内生（系统推断）：`contradicts` / `evolves` / `synthesizes_from` / `related_to`
///     —— 上述两个判定都返回 `false`（**不属于**记录层/符号层）
///   · 记录层（记录事实）：本函数返回 `true`
///   · 符号层（结构推导）：[`is_symbolic_edge_type`] 返回 `true`
///
/// 该分类由 `test_edge_type_three_source_taxonomy_is_exhaustive` 断言
/// **穷尽且互斥**（新增 `EdgeType` 变体若忘记归类会当场变红）。
pub(crate) fn is_record_edge_type(rel: &str) -> bool {
    matches!(
        rel,
        "same_event"
            | "same_event_auto"
            | "shared_entity"
            | "shared_artifact"
            | "derived_from"
            | "crystallized_into"
            | "evolved_from"
    )
}

/// 数据契约类型重导出（v0.9.7，GLOBAL_CODE_REVIEW_REPORT P2-2「MemoryStore God Object」）
///
/// 以下类型的**本体**已外提至 [`crate::memory_store_types`]（纯数据契约、零状态依赖）。
/// 在此重导出以保持 `crate::memory_store::Xxx` 既有路径与
/// `use crate::memory_store::*` 调用方**零改动**。
pub use crate::memory_store_types::{
    AnnotationCandidate, ArchiveByTagReport, AssociatedMemory, AssociationGraph,
    DeleteByProjectReport, DuplicateGroup, DuplicateReport, GraphEdge, GraphNode, ListFilter,
    MemoryAssociation, MemoryStats, MergeDuplicateGroup, MergeDuplicatesReport, RecallFilter,
    RecallResult, RegulatorHeartbeat, SortBy, SortOrder, StoredEdge, SynthesisSnapshot,
};

/// 批量编码（**纯函数 / 无泛型**，可在存储锁之外调用）：记忆文本 → 洛书向量。
///
/// 与 [`MemoryStore::remember_batch`] 内部所用编码**逐位一致**（同一编码器引用、
/// 同一分块策略、同一长度契约防御），因此把它挪到锁外**不改变任何写入语义**。
///
/// 之所以做成**自由函数**而非 `MemoryStore` 的关联函数：调用方（如 v1 的
/// `/v1/memories/consolidate`）需要在**不持存储锁**的时段调用它，而关联函数
/// 会要求指定泛型参数 `P`（存储后端类型），在锁外无从推断。
///
/// 派生字段逐条走 `MemoryStore::bagua_from_luoshu` 同一投影链路，
/// 与重分类路径口径逐位一致（分块与长度契约防御同 `recompute_bagua_fields_batch`）。
pub fn encode_luoshu_batch(
    encoder: &HybridLuoShuEncoder,
    memories: &[Memory],
) -> Vec<LuoShuVector> {
    // 先借用 memories 收集文本，编码完成后释放借用，之后方可移动 memories。
    let texts: Vec<&str> = memories.iter().map(|m| m.content.as_str()).collect();
    let mut vecs: Vec<LuoShuVector> = Vec::with_capacity(texts.len());
    for chunk in texts.chunks(BAGUA_RECLASSIFY_ENCODE_CHUNK) {
        let batch = encoder.encode_text_batch(chunk);
        if batch.len() == chunk.len() {
            vecs.extend(batch);
        } else {
            // 长度契约防御：理论上不应发生，退化为逐条编码，绝不静默错位。
            eprintln!(
                "[LRC·写入] 批量编码返回 {} 条，期望 {} 条；本块逐条回退",
                batch.len(),
                chunk.len()
            );
            for t in chunk.iter() {
                vecs.push(encoder.encode_text(t));
            }
        }
    }
    vecs
}

/// 判定**旧格式洛书合成空壳**（2026-11-17 前的产物）。
///
/// 旧格式只有一句标题、没有成员内容预览：
/// ```text
/// 「洛书合成·变动触发」823 条相关记忆的几何融合结果。
/// ```
/// 当前 `build_luoshu_summary` 生成的是
/// `「洛书合成·X」N 条记忆的融合结果。` + 多行成员预览，措辞与结构都不同。
/// 因此用「相关记忆的几何融合结果」+ **单行** 双重判定：
/// 既不误伤新格式，也不误伤带预览的「合成知识」摘要。
fn is_legacy_synthesis_shell(content: &str) -> bool {
    let text = content.trim();
    // 旧格式是单行；新格式恒带成员预览（多行）。
    if text.contains('\n') {
        return false;
    }
    let Some(rest) = text.strip_prefix("「洛书合成·") else {
        return false;
    };
    let Some((_category, tail)) = rest.split_once('」') else {
        return false;
    };
    // 容忍数字前后的空白差异（外部导入可能删掉空格），但后缀必须精确。
    // 只认 ASCII 数字：旧数据由 `format!("{}", len)` 产出，必为半角；
    // 不用 `char::is_numeric` 是因为全角数字按字符计数会破坏下面的字节切片。
    let tail = tail.trim_start();
    let digits = tail.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return false;
    }
    tail[digits..].trim_start() == "条相关记忆的几何融合结果。"
}

/// FNV-1a 64 位哈希（带种子）：MinHash 用，零依赖、跨平台稳定。
fn fnv1a(seed: u64, bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// 字符二元组集合的 Jaccard 相似度（近重复报告用）。
fn jaccard_sets(
    left: &std::collections::HashSet<String>,
    right: &std::collections::HashSet<String>,
) -> f32 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let inter = left.intersection(right).count() as f32;
    let union = left.union(right).count() as f32;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

/// 并查集查找（路径压缩）。
fn dsu_find(parent: &mut [usize], mut index: usize) -> usize {
    while parent[index] != index {
        parent[index] = parent[parent[index]];
        index = parent[index];
    }
    index
}

pub struct MemoryStore<P: Persistence> {
    persistence: P,
    /// 冲突检测相似度阈值（0.0 ~ 1.0），默认 0.5
    /// 高于此阈值的记忆将被视为重复并自动合并
    similarity_threshold: f32,
    /// 合成触发阈值：相似记忆数量达到此值时触发递归合成（默认 3）
    ///
    /// ★ 2026-11-05（读并发改造）：改为 `AtomicUsize`，使 `regulate(&self)` 可写。
    pub synthesis_min_cluster: std::sync::atomic::AtomicUsize,
    /// 合成相似度阈值：记忆相似度超过此值时纳入同一簇（默认 0.4）
    pub synthesis_similarity: f32,
    /// 洛书编码器（用于记忆的 9 维坐标编码 + 八卦分类）
    ///
    /// v0.9.12：改为 `Arc` 持有。`HybridLuoShuEncoder` 内含 `Arc<LuoShuMlEncoder>`
    /// （模型不重复加载），但它不是 `Clone`；用 `Arc` 包一层后，调用方可以
    /// **零拷贝**取到句柄，从而把编码挪到存储锁之外执行
    /// （见 `luoshu_encoder_handle` 与 `encode_luoshu_batch`）。
    luoshu_encoder: Arc<HybridLuoShuEncoder>,
    /// 道同构度指标（L5 监控仪表）
    ///
    /// 内部全为 `AtomicU64`，所有方法均为 `&self` ⇒ 无需外层锁。
    pub dao_metrics: DaoMetrics,
    /// 合成日志：记录每次合成事件，支持质量反馈闭环
    ///
    /// ★ 2026-11-05（读并发改造）：包 `RwLock`，使写方法可改 `&self`。
    pub synthesis_journal: std::sync::RwLock<SynthesisJournal>,
    /// 道同构度调节器：从感知到行动的闭环
    pub dao_regulator: std::sync::RwLock<DaoRegulator>,
    /// P1 调节器心跳：记录最近一次 regulate() 的执行状态（供 /v1/health/system 与前端展示）
    pub regulator_heartbeat: std::sync::RwLock<RegulatorHeartbeat>,
    /// 合成引擎：记忆簇发现与递归合成
    pub synthesis_engine: std::sync::RwLock<SynthesisEngine>,
    /// 衰减曲线配置（可外部化，控制记忆衰减行为）
    pub decay_config: std::sync::RwLock<DecayConfig>,
    /// 可选图存储（用于自动建立冲突/演进关系边）
    graph_store: std::sync::RwLock<Option<GraphMemoryStore>>,
    /// LRC 内置道体状态机：跟踪当前活跃记忆与联想转移
    pub memory_state_machine: std::sync::RwLock<MemoryStateMachine>,
    /// 用户反馈回路：将人类判断力注入系统演化（解决质疑四）
    pub user_feedback: std::sync::RwLock<UserFeedback>,
    /// 自主记忆垃圾回收器：定期清理低质量、长期未用的记忆
    pub memory_gc: std::sync::RwLock<MemoryGarbageCollector>,
    /// GC 延迟执行标记（质疑三：避免 GC 阻塞用户请求关键路径）
    /// v0.8.48 P0 修复：改为 AtomicBool 解决竞态条件
    /// 多个后台任务并发检查时，使用原子 CAS 操作确保 GC 恰好执行一次
    pub gc_pending: std::sync::atomic::AtomicBool,
    /// v0.5.4 合成延迟执行标记：避免合成阻塞用户请求关键路径
    /// 写入记忆后设为 true，由后台健康检查或定时任务触发执行
    /// v0.8.48 P0 修复：改为 AtomicBool 解决竞态条件
    /// 多个后台任务并发检查时，使用原子 CAS 操作确保合成恰好执行一次
    pub synthesis_pending: std::sync::atomic::AtomicBool,
    /// 审计追踪：记录系统所有自主行为（质疑五：透明度与信任）
    pub audit_trail: std::sync::RwLock<AuditTrail>,
    /// 提示升级追踪器：防止 ActionHint 重复警告的"狼来了"效应（质疑一）
    pub hint_escalation: std::sync::RwLock<HintEscalationTracker>,
    /// 复杂度预算（质疑五·终极：防止系统超出人类可理解范围）
    pub complexity_budget: std::sync::RwLock<ComplexityBudget>,
    /// v0.5.4 增量缓存 + v0.9.7 结构化拆分（GLOBAL_CODE_REVIEW_REPORT P2-2）：
    /// 本地缓存子系统，原 6 个缓存字段（memory_cache / cache_dirty / bigram_index /
    /// bigram_index_dirty / recall_documents / assoc_frequency）及其全部纯缓存逻辑
    /// 已外提至 [`crate::memory_store_cache::MemoryStoreCache`]，此处只保留单一字段。
    cache: crate::memory_store_cache::MemoryStoreCache,
    /// v0.9.13：全库派生的联想统计表缓存（hub / 自动事件 / artifact）。
    ///
    /// 只在 `MemoryStore` 被存储锁独占时访问（`&self` / `&mut self` 皆可），
    /// 用 `Mutex` 是因为 `associations()` 等只读入口也需惰性建表并写回缓存，
    /// 且 `MemoryStore` 需满足 `Sync`（外层 `RwLock` 并发读）。
    /// 缓存以 [`crate::memory_store_cache::MemoryStoreCache::data_version`] 失效，
    /// 语义与正确性论证见 [`AssocTables`]。
    assoc_tables_cache: std::sync::Mutex<Option<std::sync::Arc<AssocTables>>>,
    /// v0.9.13：artifact 抽取缓存（记忆 ID → 正文指纹 + artifact 列表）。
    ///
    /// 为什么需要：artifact 两张表每次重建都要对 449k 条正文跑 `extract_artifacts`，
    /// 线上实测单次 17.0 秒。写入（Add）会按版本让 `assoc_tables_cache` 失效，
    /// 但**绝大多数记忆的正文并未改变** ⇒ 以"正文指纹相同即复用"避免重算，
    /// 使写入后的重建代价从 17s 降到亚秒级。正确性由指纹保证（见
    /// [`artifact_content_hash`] 的文档：不依赖"哪条写路径改的正文"）。
    artifact_cache: std::sync::Mutex<ArtifactExtractCache>,
    /// v0.5.5 P1-1：LLM 是否已配置
    /// LLM 配置后替代本地 ML 模型提供语义理解能力，编码器不再视为"降级"
    /// 通过 set_llm_configured() 在 sidecar 启动后设置
    llm_configured: std::sync::atomic::AtomicBool,
    /// v0.6.0+ 参赛扩展：探索日志记录器（默认禁用，由 sidecar 启动时注入）
    /// 用于记录科学探索过程的结构化日志（JSON Lines 格式）
    exploration_logger: std::sync::RwLock<crate::engine::exploration_log::ExplorationLogger>,
    /// 记忆生命周期表（取代 / 衰减 / 抑制），持久化到独立的 `lifecycle.json`。
    ///
    /// **为什么不放进 `Memory`**：旧版 exe 无 `deny_unknown_fields`，读到未知字段会
    /// 静默丢弃并在下次全量写入时抹掉（回滚变单向门）；且整库压实是全量重写
    /// （632MB 级），检索命中若写它会触发 503 风暴。因此只维护内存副本，按节流合并。
    lifecycle: std::sync::RwLock<crate::lifecycle::LifecycleTable>,
    /// 生命周期表是否有未落盘的变更
    lifecycle_dirty: std::sync::atomic::AtomicBool,
    /// 上次落盘时刻（节流用）
    lifecycle_flushed_at: std::sync::Mutex<std::time::Instant>,
    /// 读路径（`&self`）产生的状态写回队列（2026-11-05 并发改造）。
    ///
    /// **为什么需要**：`recall_with_cancel` / `trapezoid_focus_recall_with_cancel`
    /// 改为 `&self` 后，可在外层 `RwLock` 的**读锁**下并发执行。但检索命中需要
    /// 写回道体状态机（激活/转移）与生命周期表——这些是共享可变状态，若在读锁下
    /// 直接写会数据竞争（且 `save_memory_state` 并发写同一文件会损坏数据）。
    ///
    /// 故读路径只把"要写什么"追加到本队列（`Mutex` 保护，临界区仅一次 push），
    /// 由调用方在**释放读锁后**调用 [`Self::flush_recall_side_effects`]（需 `&mut self`，
    /// 即写锁）统一应用。语义与改造前逐条一致：激活顺序、转移顺序、落盘时机不变。
    pending_recall_effects: std::sync::Mutex<Vec<RecallSideEffect>>,
    /// 读路径待写入的审计事件（2026-11-05，B1）。
    ///
    /// **为什么需要**：`audit_trail` 是 `RwLock`，`record` 需取写锁；读路径若直接
    /// 记录会与其它读者争抢内部写锁。审计是**可观测性**数据，不参与检索结果，
    /// 故改为入队 + 后台写锁下统一记录。
    /// 队列上限 [`PENDING_AUDIT_CAP`]，防止后台长期拿不到锁时无限增长。
    pending_audit: std::sync::Mutex<Vec<PendingAuditEvent>>,
}

/// 图存储只读守卫：`RwLock<Option<GraphMemoryStore>>` 的映射视图。
///
/// 为什么需要：`graph_store` 改为 `RwLock` 后无法再返回 `&GraphMemoryStore`
/// （引用会逃逸出锁守卫），而 `MappedRwLockReadGuard` 在当前工具链仍不稳定。
/// 本类型持有守卫并 `Deref` 到内部图存储，保持既有调用点（测试）不变。
pub struct GraphStoreReadGuard<'a>(std::sync::RwLockReadGuard<'a, Option<GraphMemoryStore>>);

impl std::ops::Deref for GraphStoreReadGuard<'_> {
    type Target = GraphMemoryStore;

    fn deref(&self) -> &GraphMemoryStore {
        self.0
            .as_ref()
            .expect("GraphStoreReadGuard 仅在 Some 时构造")
    }
}

/// 图存储可变守卫（测试用），语义同 [`GraphStoreReadGuard`]。
pub struct GraphStoreWriteGuard<'a>(std::sync::RwLockWriteGuard<'a, Option<GraphMemoryStore>>);

impl std::ops::Deref for GraphStoreWriteGuard<'_> {
    type Target = GraphMemoryStore;

    fn deref(&self) -> &GraphMemoryStore {
        self.0
            .as_ref()
            .expect("GraphStoreWriteGuard 仅在 Some 时构造")
    }
}

impl std::ops::DerefMut for GraphStoreWriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut GraphMemoryStore {
        self.0
            .as_mut()
            .expect("GraphStoreWriteGuard 仅在 Some 时构造")
    }
}

/// 读路径待写入的审计事件（见 [`MemoryStore::pending_audit`]）。
pub struct PendingAuditEvent {
    pub event_type: AuditEventType,
    pub description: String,
    pub reason: String,
    pub affected_memory_ids: Vec<String>,
    pub metadata: std::collections::HashMap<String, String>,
}

/// 待写审计队列上限（超出时丢弃最旧的一条并告警）。
const PENDING_AUDIT_CAP: usize = 4096;

/// 读路径副作用队列上限（审查 P2-3）。
///
/// 与 [`PENDING_AUDIT_CAP`] 同口径：后台 flusher 用 `try_write`（不排队），
/// 长读持续时可能长期拿不到写锁 ⇒ 队列必须有界。满时丢弃最旧批次。
const PENDING_RECALL_EFFECTS_CAP: usize = 4096;

/// 读路径待写回的状态变更（见 [`MemoryStore::pending_recall_effects`]）。
enum RecallSideEffect {
    /// 道体状态机激活 + 转移（对应原 `bake_activation`）
    Activation { memories: Vec<(String, f32)> },
    /// 生命周期命中（对应原 `record_lifecycle_hits`）
    LifecycleHits { ids: Vec<String> },
    /// 记录层关联边写入图存储（对应原 `expand_associations` 尾部的直接写图）。
    ///
    /// **为什么可以延后**：同一次检索里"读回"的只有**符号层**边
    /// （`is_symbolic_edge_type`），而这里产出的是**记录层**边
    /// （`is_record_edge_type`），两者集合不相交 ⇒ 延后不改变本次响应。
    GraphEdges {
        pending: Vec<(String, String, EdgeType, f32)>,
    },
}

/// 洛书八卦历史重分类报告（v0.9.10 塔缩修复·第 2 层）
///
/// 背景：`bagua_index` 在写入时被冻结（写时持久化），存量记忆长期停留在
/// 旧编码器的错误分类下（实测 95%+ 同卦）。本报告让调用方能**如实**看到
/// 一次重分类扫描的处理量与分布变化，而不是只看一个"成功"。
#[derive(Debug, Clone)]
pub struct BaguaReclassifyReport {
    /// 扫描到的记忆总数（全库）
    pub scanned: usize,
    /// 实际用当前编码器重算的条数（受 `limit` 约束）
    pub processed: usize,
    /// 本轮未处理的条数（`scanned - processed`）
    pub skipped: usize,
    /// `bagua_index` 发生变化的条数（仅计已处理部分）
    pub changed: usize,
    /// 重分类前全量分布（按 `bagua_index` 0..8 计数）
    pub before: [usize; 8],
    /// 重分类后全量分布（已处理用新值、未处理沿用旧值）
    pub after: [usize; 8],
    /// 重分类前分布香农熵（范围 [0, 3.0]）
    pub entropy_before: f32,
    /// 重分类后分布香农熵（范围 [0, 3.0]）
    pub entropy_after: f32,
}

/// 重分类批量编码的分块大小（v0.9.10 吞吐优化）。
///
/// 每块调用一次 `HybridLuoShuEncoder::encode_text_batch` 做单次 BERT 批量前向。
/// 取值权衡：过小则批量收益被摊薄，过大则单次前向的峰值内存与单次持锁时长上升。
/// 16 在 CPU 前向下兼顾吞吐与内存，且与异步任务的批大小（50）解耦——
/// 一个任务批可含多个编码块。
const BAGUA_RECLASSIFY_ENCODE_CHUNK: usize = 16;

/// 单条记忆的洛书/八卦派生字段重算结果（内部使用）。
///
/// 抽取目的：让"全量重分类 / 分批重分类 / 异步任务"三条路径复用**同一套编码口径**，
/// 与写入路径（remember）保持一致，避免不同入口产生分类漂移。
struct BaguaRecompute {
    /// 重算后的八卦下标（0..8）
    new_index: u8,
    /// 重算后的卦名
    new_category: String,
    /// 重算后的洛书 9 维向量
    new_values: [f32; 9],
    /// 重算后的拓扑深度
    new_depth: f32,
    /// 任一派生字段与旧值不同（即需要落盘）
    field_changed: bool,
}

/// 单批重分类的结果（供异步任务按 offset 分片推进）。
///
/// 与 `BaguaReclassifyReport` 的区别：报告面向"一次全量扫描"的分布前后对比；
/// 本结构面向"分片推进"——只统计本批切片，分布以 `old_counts`/`new_counts`
/// **增量**形式给出，由调用方跨批累加，从而在不做全量重扫的前提下得到全库进度。
#[derive(Debug, Clone)]
pub struct BaguaReclassifyBatch {
    /// 全库记忆总数
    pub total: usize,
    /// 本批实际起始下标（已按 [0, total] 夹取）
    pub offset: usize,
    /// 本批实际处理条数
    pub processed: usize,
    /// 本批 `bagua_index` 发生变化的条数
    pub changed: usize,
    /// 本批所处理记忆的旧分布（按处理前的 `bagua_index` 计数，仅计 0..8）
    pub old_counts: [usize; 8],
    /// 本批所处理记忆的新分布（按重算后的 `bagua_index` 计数，仅计 0..8）
    pub new_counts: [usize; 8],
}

// ============================================================
// 依赖倒置：实现引擎侧声明的检索接口（v0.9.11 / G9 / CR-15）
// ============================================================
//
// 方向说明：`engine::navigation::FocusRecall` 由**引擎**声明（引擎只依赖纯数据契约
// `memory_store_types`），**由此处（Layer 1）反向实现** ⇒ 依赖方向为
// `MemoryStore → 引擎接口`，从而切断 engine → memory_store 的反向依赖边。

impl<P: Persistence> crate::engine::navigation::FocusRecall for MemoryStore<P> {
    type Error = PersistenceError;

    fn focus_recall(
        &self,
        query: &str,
        filter: &RecallFilter,
        depth: u32,
    ) -> Result<RecallResult, Self::Error> {
        self.trapezoid_focus_recall_with_cancel(query, filter, depth, None)
    }
}

// ============================================================
// MemoryGraphQuery trait 实现（供两阶段确认的影响评估使用）
// ============================================================

impl<P: Persistence> MemoryGraphQuery for MemoryStore<P> {
    /// 查询与指定记忆直接关联的记忆数
    fn count_direct_neighbors(&self, memory_id: &str) -> usize {
        // 通过 source_ids 反向查找：哪些记忆引用了该记忆
        let all = match self.load_cached() {
            Ok(memories) => memories,
            Err(_) => return 0,
        };
        // 统计有多少其他记忆的 source_ids 中包含此记忆 ID
        all.iter()
            .filter(|m| m.source_ids.contains(&memory_id.to_string()))
            .count()
    }

    /// 查询与指定记忆关联的记忆 ID 列表及关系类型
    fn get_neighbor_info(&self, memory_id: &str) -> Vec<AffectedMemoryInfo> {
        let all = match self.load_cached() {
            Ok(memories) => memories,
            Err(_) => return Vec::new(),
        };

        // 收集所有引用此记忆的其他记忆（source_ids 反向查找）
        let mut neighbors = Vec::new();
        for m in all.iter() {
            if m.source_ids.contains(&memory_id.to_string()) {
                neighbors.push(AffectedMemoryInfo {
                    memory_id: m.id.clone(),
                    memory_type: m.memory_type.as_str().to_string(),
                    relation_type: "synthesizes_from".to_string(),
                    weight: m.confidence.unwrap_or(0.5),
                    depth: 0, // 由调用方（request_impact_assessment）设置
                });
            }
        }
        // 如果图存储可用，也查询图中的边关系
        if let Some(ref graph) = *self.graph_store.read_recover() {
            for edge in graph.query_edges(memory_id) {
                let other = if edge.source_id == memory_id {
                    &edge.target_id
                } else {
                    &edge.source_id
                };
                // 避免重复添加已在 source_ids 中的记忆
                if !neighbors.iter().any(|n| n.memory_id == *other) {
                    neighbors.push(AffectedMemoryInfo {
                        memory_id: other.clone(),
                        memory_type: "fact".to_string(),
                        relation_type: format!("{:?}", edge.edge_type).to_lowercase(),
                        weight: edge.weight,
                        depth: 0, // 由调用方（request_impact_assessment）设置
                    });
                }
            }
        }
        neighbors
    }

    /// 查询记忆是否为核心合成节点（被多条合成边引用）
    fn is_core_synthesis_node(&self, memory_id: &str) -> bool {
        // 核心节点判定：被 ≥ 3 条其他记忆的 source_ids 引用
        let all = match self.load_cached() {
            Ok(memories) => memories,
            Err(_) => return false,
        };
        let ref_count = all
            .iter()
            .filter(|m| m.source_ids.contains(&memory_id.to_string()))
            .count();
        ref_count >= 3
    }

    /// 查询受影响的合成链数量
    fn count_affected_synthesis_chains(&self, memory_ids: &[String]) -> usize {
        let all = match self.load_cached() {
            Ok(memories) => memories,
            Err(_) => return 0,
        };

        // 收集所有受影响记忆的 source_ids，去重后统计合成链数
        let mut affected_chains = std::collections::HashSet::new();
        for target_id in memory_ids {
            for m in all.iter() {
                if m.source_ids.contains(target_id) {
                    // 每条合成边代表一条链
                    affected_chains.insert(format!("{}->{}", target_id, m.id));
                }
            }
        }
        affected_chains.len()
    }
}

// ============================================================
// MemoryInfoQuery trait 实现（供自主内存垃圾回收器使用）
// ============================================================

impl<P: Persistence> MemoryInfoQuery for MemoryStore<P> {
    fn get_last_accessed_ms(&self, memory_id: &str) -> Option<u64> {
        let all = self.load_cached().ok()?;
        all.iter()
            .find(|m| m.id == memory_id)
            .map(|m| m.last_accessed.timestamp_millis() as u64)
    }

    fn get_importance(&self, memory_id: &str) -> Option<u8> {
        let all = self.load_cached().ok()?;
        all.iter()
            .find(|m| m.id == memory_id)
            .map(|m| m.importance.value())
    }

    fn get_memory_type(&self, memory_id: &str) -> Option<String> {
        let all = self.load_cached().ok()?;
        all.iter()
            .find(|m| m.id == memory_id)
            .map(|m| m.memory_type.as_str().to_string())
    }

    fn get_reference_count(&self, memory_id: &str) -> usize {
        let all = match self.load_cached() {
            Ok(memories) => memories,
            Err(_) => return 0,
        };
        all.iter()
            .filter(|m| m.source_ids.contains(&memory_id.to_string()))
            .count()
    }

    fn is_core_synthesis_node(&self, memory_id: &str) -> bool {
        // 复用 MemoryGraphQuery 的实现
        MemoryGraphQuery::is_core_synthesis_node(self, memory_id)
    }

    fn is_low_quality_synthesis(&self, memory_id: &str) -> bool {
        self.synthesis_journal
            .read()
            .unwrap()
            .get_low_quality_ids()
            .contains(&memory_id.to_string())
    }

    fn get_quality_score(&self, memory_id: &str) -> f32 {
        // 从合成日志中获取质量评分（通过命中记录计算）
        let events = self.synthesis_journal.read_recover().get_events();
        for event in &events {
            if event.synthesis_id == memory_id {
                return event.avg_relevance;
            }
        }
        // 未在合成日志中 → 默认中等质量
        0.5
    }

    fn get_negative_feedback_count(&self, memory_id: &str) -> usize {
        self.user_feedback
            .read()
            .unwrap()
            .get_negative_feedback_count(memory_id)
    }

    fn get_all_memory_ids(&self) -> Vec<String> {
        match self.load_cached() {
            Ok(memories) => memories.iter().map(|m| m.id.clone()).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn delete_memory(&mut self, memory_id: &str) -> bool {
        let result = self
            .persistence
            .delete_memory(memory_id)
            .unwrap_or_else(|e| {
                eprintln!("[memory_store] 删除记忆失败 ({}): {}", memory_id, e);
                false
            });
        // P2-1 修复：GC 删除记忆时记录审计事件（MemoryDeleted），补全审计追踪覆盖
        if result {
            self.record_audit(
                AuditEventType::MemoryDeleted,
                format!("GC 删除记忆 {}", memory_id),
                "自主垃圾回收器删除过期/低质量记忆",
                vec![memory_id.to_string()],
            );
        }
        // v0.5.4 写操作后标记缓存为脏
        self.invalidate_cache();
        result
    }
}

// ============================================================
// v0.5.4 P1-9 修复：中文检索精度 — CJK 分词辅助函数
// ============================================================

/// 计算 CJK 字符在文本中的比例（0.0 ~ 1.0）
///
/// 当 CJK 字符比例超过 30% 时，应使用 bigram 分词策略。
pub(crate) fn cjk_ratio(text: &str) -> f32 {
    let total = text.chars().filter(|c| !c.is_whitespace()).count();
    if total == 0 {
        return 0.0;
    }
    let cjk_count = text
        .chars()
        .filter(|c| {
            let cp = *c as u32;
            (0x4E00..=0x9FFF).contains(&cp)
                || (0x3400..=0x4DBF).contains(&cp)
                || (0xF900..=0xFAFF).contains(&cp)
        })
        .count();
    cjk_count as f32 / total as f32
}

/// v0.5.4 P1-9 修复：智能分词函数
///
/// 根据文本的 CJK 字符比例自动选择分词策略：
/// - CJK 比例 ≥ 30%：使用字符级 bigram 分词（中文友好）
/// - CJK 比例 < 30%：使用空格分词（英文/混合文本）
///
/// 返回分词后的 token 列表（已转为小写）。
///
/// # 示例
///
/// ```ignore
/// // 中文文本 → bigram 分词
/// let tokens = tokenize_query("数据库连接");
/// assert!(tokens.contains(&"数据".to_string()));
/// assert!(tokens.contains(&"据库".to_string()));
/// assert!(tokens.contains(&"库连".to_string()));
/// assert!(tokens.contains(&"连接".to_string()));
///
/// // 英文文本 → 空格分词
/// let tokens = tokenize_query("database connection");
/// assert!(tokens.contains(&"database".to_string()));
/// ```
///
/// v0.9.7：开放为 pub——联想探索 API 层（v1_api）需要用同一套分词
/// 口径实现"根节点实质共鸣门禁"，避免分词逻辑被复制产生漂移。
pub fn tokenize_query(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();

    // CJK 比例 ≥ 30% 使用 bigram 分词
    if cjk_ratio(&lower) >= 0.3 {
        tokenize_cjk(&lower)
    } else {
        // 英文/混合文本：空格分词 + **去首尾标点** + 过滤空 token
        //
        // ★ v0.9.12 修复（实测缺陷，非推测）：此前不去标点，句尾标点会粘在 token 上，
        //   而 `contains_word` 对**长度 ≥3 的纯 ASCII 词**做词边界匹配
        //   ⇒ `"…for my phone?"` 分出的 `phone?` 在正文里**永远匹配不上**
        //   （正文里是 `phone` + 空格/逗号）。
        //   而它往往正是查询里最关键的内容词——问句尤甚：实测 LongMemEval 18 个问题里
        //   **14 个以 `?` 结尾**，即每条查询都在丢掉一个实义 token。
        //   去首尾非字母数字字符即可修复；词内的 `'`/`-` 保留（`don't`、`e5-small` 不受影响）。
        lower
            .split_whitespace()
            .filter_map(|s| {
                let t = s.trim_matches(|c: char| !c.is_alphanumeric());
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            })
            .collect()
    }
}

/// 判断一个分词 token 是否为"泛指 bigram"——两个字符都属于问句
/// 功能字/高频虚词的组合（如「是什」「什么」「怎么」「这个」）。
///
/// v0.9.7 联想根门禁专用：泛指 bigram 的命中不代表主题相关——
/// "量子物理是什么"会因「是什」「什么」两个泛指 bigram，与恰好
/// 含测试文本"是什么"的代码 chunk 虚假共鸣并抢走起点。过滤后
/// 门禁只统计实义 token（量子/物理/今晚/吃什 等）的重叠。
pub fn is_generic_bigram(token: &str) -> bool {
    const GENERIC_CJK_CHARS: &[char] = &[
        '是', '什', '么', '吗', '呢', '吧', '啊', '怎', '样', '办', '的', '了', '这', '那', '个',
    ];
    let mut chars = token.chars();
    let (Some(first), Some(second), None) = (chars.next(), chars.next(), chars.next()) else {
        return false;
    };
    GENERIC_CJK_CHARS.contains(&first) && GENERIC_CJK_CHARS.contains(&second)
}

/// CJK 字符级 bigram 分词（含混合语言兜底）
///
/// 将中文文本拆分为相邻字符对（bigram），例如 "数据库" → ["数据", "据库"]。
/// 对于长度 < 2 的文本，返回单字符 token。
///
/// v8 检索质量修复（混合语言兜底）：当文本为 "CJK + 英文/数字" 混合时（如
/// "所有try_lock()读操作改为try_read()"），连续 ASCII 字母/数字/下划线/连字符段
/// 被保留为独立 token（如 try_read、try_lock），而非按 bigram 切成 2 字符碎片，
/// 使 `contains_word` 能对这类标识符做整词边界匹配（词边界判定对长度 ≥ 3 的
/// ASCII 词生效）。中文部分仍按 bigram 切分，标点/符号作为分隔符。
///
/// 修复前引入的缺陷：混合文本被整体按字符切 bigram，英文标识符被切碎
/// （try_read → tr/ry/y_/_r/re/ea/ad），`contains_word` 对 2 字符英文仅做
/// 子串匹配，DF 高、IDF 低，正确记忆与大量无关文档同分甚至落榜。
pub(crate) fn tokenize_cjk(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();

    if chars.is_empty() {
        return Vec::new();
    }

    if chars.len() == 1 {
        return vec![chars[0].to_string()];
    }

    let mut result = Vec::new();
    // 连续 ASCII 字母/数字/下划线/连字符段（保留整词）
    let mut ascii_run = String::new();
    // CJK 等非 ASCII 字母段（按 bigram 切分）
    let mut cjk_run: Vec<char> = Vec::new();

    // 将 CJK 段按字符 bigram 产出 token
    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.is_empty() {
            return;
        }
        if run.len() == 1 {
            out.push(run[0].to_string());
        } else {
            for pair in run.windows(2) {
                out.push(format!("{}{}", pair[0], pair[1]));
            }
        }
        run.clear();
    };

    for &c in &chars {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            // ASCII 字母/数字/下划线/连字符：刷新 CJK 段后累积到整词段
            flush_cjk(&mut cjk_run, &mut result);
            ascii_run.push(c);
        } else if c.is_alphabetic() && !c.is_ascii() {
            // CJK 等非 ASCII 字母：刷新英文段后累积到 CJK 段
            if !ascii_run.is_empty() {
                result.push(std::mem::take(&mut ascii_run));
            }
            cjk_run.push(c);
        } else {
            // 标点/符号：作为分隔符，刷新两侧段
            if !ascii_run.is_empty() {
                result.push(std::mem::take(&mut ascii_run));
            }
            flush_cjk(&mut cjk_run, &mut result);
        }
    }
    if !ascii_run.is_empty() {
        result.push(std::mem::take(&mut ascii_run));
    }
    flush_cjk(&mut cjk_run, &mut result);

    result
}

/// v0.5.4 P1-9 修复：计算文档长度（token 数量）
///
/// 与 `tokenize_query` 配合使用，确保 CJK 文本的文档长度基于 bigram 数量，
/// 而非 `split_whitespace().count()`（对中文无效）。
pub(crate) fn doc_token_count(text: &str) -> usize {
    tokenize_query(text).len().max(1)
}

/// S6（2026-11-02）：快路"候选生成索引化"开关（**默认关闭**）。
///
/// 开启后，`recall` 用既有 `BigramIndex` 的 postings 并集作为评分候选集，
/// 只对"含查询词"的记忆做全文扫描。**关闭时行为与改造前逐字节一致**
/// （`active` 恒为全量、所有统计量口径不变）。
///
/// 为什么默认关闭：判据要求"结果集合与全量扫描一致 + 20k 库 P95 达标"，
/// 须先用 `scripts/s6_n_scaling.py --indexed` 复测通过，才允许翻默认。
pub(crate) fn fast_candidate_index_enabled() -> bool {
    std::env::var("LRC_FAST_CANDIDATE_INDEX")
        .map(|v| v == "1")
        .unwrap_or(false)
}

/// 该查询词能否用倒排索引**等价替代** `count_word_occurrences > 0` 的判定。
///
/// 候选裁剪的正确性前提是「索引 term 命中」⟺「打分命中」。两套口径并不天然同源
/// （索引见 `MemoryStoreCache::index_terms_for_memory`，打分见
/// `count_word_occurrences`），只有满足下列条件的词才等价：
///
/// - **CJK**：打分做子串匹配，而索引对 CJK 段只产**相邻两字** bigram ⇒
///   仅"恰好 2 个 CJK 字符"的词等价；单字词（子串可命中更长中文段）不安全。
/// - **纯 ASCII**：打分对长度 ≥3 做词边界匹配、<3 做子串匹配 ⇒ 仅
///   `[a-z0-9_-]{3,}`（即 `tokenize_cjk` 的 ASCII 整词字符集）才可用索引；
///   短词、含标点（`nginx.conf`、`don't`）、含非 ASCII 字母的词一律不安全。
///
/// 不安全的词会让**整次检索**回退到全量扫描——宁可慢，不可漏召回。
pub(crate) fn is_index_safe_term(word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    if chars.is_empty() {
        return false;
    }
    if chars.iter().any(|c| {
        let cp = *c as u32;
        (0x4E00..=0x9FFF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0xF900..=0xFAFF).contains(&cp)
    }) {
        return chars.len() == 2;
    }
    chars.len() >= 3
        && chars
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
}

/// v0.5.5 修复二：词边界感知的子串匹配
///
/// 解决 TF-IDF 检索中 "cat" 错误匹配 "category" 的问题。
///
/// 匹配规则：
/// - **CJK bigram**（包含 CJK 字符的 token）：保留 `contains()` 子串匹配
///   理由：CJK 文本无空格分词，bigram 本身就是 2 字符子串，子串匹配是合理的
/// - **英文单词**（纯 ASCII 字母）：要求词边界匹配
///   即匹配位置前后字符不能是字母（或位于字符串开头/结尾）
///
/// # 示例
///
/// ```ignore
/// // 英文单词：词边界匹配
/// assert!(contains_word("the cat sat", "cat"));
/// assert!(!contains_word("the category sat", "cat"));  // 不再误匹配
/// assert!(contains_word("cat", "cat"));               // 整词匹配
///
/// // CJK bigram：保留子串匹配
/// assert!(contains_word("数据库连接", "据库"));
/// ```
pub(crate) fn contains_word(content: &str, word: &str) -> bool {
    // 空 word 直接返回 false（防御性）
    if word.is_empty() {
        return false;
    }

    // 判断 word 是否为 CJK token（包含 CJK 字符）
    let is_cjk_token = word.chars().any(|c| {
        let cp = c as u32;
        (0x4E00..=0x9FFF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0xF900..=0xFAFF).contains(&cp)
    });

    // CJK token：保留子串匹配（bigram 本身就是子串）
    if is_cjk_token {
        return content.contains(word);
    }

    // v0.5.5 修复：仅对长度 ≥ 3 的纯 ASCII 字母单词做词边界检测
    // 理由：CJK bigram 分词会把英文单词拆成 2 字符 bigram（如 "Rust" → "ru", "us", "st"），
    // 这些 2 字符 bigram 是纯 ASCII 字母，但应保留子串匹配（否则 "ru" 无法匹配 "rust"）。
    // 长度 ≥ 3 的英文单词（如 "cat", "category"）才做词边界检测，避免 "cat" 匹配 "category"。
    let char_count = word.chars().count();
    if char_count < 3 {
        return content.contains(word);
    }

    // 英文单词（长度 ≥ 3）：词边界匹配
    // 使用 char_indices 遍历所有匹配位置，检查前后字符是否为词边界
    let word_bytes = word.as_bytes();
    let content_bytes = content.as_bytes();
    let word_len = word_bytes.len();

    if word_len == 0 || word_len > content_bytes.len() {
        return false;
    }

    // 遍历所有可能的起始位置
    let mut start = 0;
    while start + word_len <= content_bytes.len() {
        // 查找下一个匹配位置
        if let Some(pos) = content[start..].find(word) {
            let match_start = start + pos;
            let match_end = match_start + word_len;

            // 检查前一个字符是否为词边界（非字母）
            let prefix_ok = match_start == 0 || !is_alpha_byte(content_bytes[match_start - 1]);

            // 检查后一个字符是否为词边界（非字母）
            let suffix_ok =
                match_end == content_bytes.len() || !is_alpha_byte(content_bytes[match_end]);

            if prefix_ok && suffix_ok {
                return true;
            }

            // 继续查找下一个匹配位置
            // 按完整字符推进，避免多字节词的下一次切片落在 UTF-8 字符内部
            let next_char_len = content[match_start..]
                .chars()
                .next()
                .map_or(word_len, char::len_utf8);
            start = match_start + next_char_len;
        } else {
            break;
        }
    }

    false
}

/// 判断字节是否为 ASCII 字母（用于词边界检测）
fn is_alpha_byte(b: u8) -> bool {
    b.is_ascii_alphabetic()
}

/// v0.5.5 修复二：词边界感知的词频统计
///
/// 与 `contains_word` 配套，统计 word 在 content 中以整词形式出现的次数。
/// CJK token 使用 `matches().count()` 子串计数，英文单词使用词边界计数。
pub(crate) fn count_word_occurrences(content: &str, word: &str) -> usize {
    if word.is_empty() {
        return 0;
    }

    // 判断 word 是否为 CJK token
    let is_cjk_token = word.chars().any(|c| {
        let cp = c as u32;
        (0x4E00..=0x9FFF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0xF900..=0xFAFF).contains(&cp)
    });

    // CJK token：子串计数
    if is_cjk_token {
        return content.matches(word).count();
    }

    // v0.5.5 修复：仅对长度 ≥ 3 的纯 ASCII 字母单词做词边界计数
    // 与 contains_word 的判断逻辑保持一致
    let char_count = word.chars().count();
    if char_count < 3 {
        return content.matches(word).count();
    }

    // 英文单词（长度 ≥ 3）：词边界计数
    let content_bytes = content.as_bytes();
    let word_bytes = word.as_bytes();
    let word_len = word_bytes.len();
    let mut count = 0;
    let mut start = 0;

    while start + word_len <= content_bytes.len() {
        if let Some(pos) = content[start..].find(word) {
            let match_start = start + pos;
            let match_end = match_start + word_len;

            let prefix_ok = match_start == 0 || !is_alpha_byte(content_bytes[match_start - 1]);
            let suffix_ok =
                match_end == content_bytes.len() || !is_alpha_byte(content_bytes[match_end]);

            if prefix_ok && suffix_ok {
                count += 1;
            }

            // 按完整字符推进，避免多字节词的下一次切片落在 UTF-8 字符内部
            let next_char_len = content[match_start..]
                .chars()
                .next()
                .map_or(word_len, char::len_utf8);
            start = match_start + next_char_len;
        } else {
            break;
        }
    }

    count
}

/// 隐私过滤辅助函数：判断记忆是否对指定隐私上下文可见
///
/// 隐私作用域：`(级别, session_id, user_id)`（v0.9.11 / G3）。
///
/// 抽出别名的目的：把"隐私上下文长什么样"收敛为**一处定义**，
/// 避免各处散落的元组字面量在未来加字段（如 tenant）时漏改。
pub type PrivacyScope = (PrivacyLevel, Option<String>, Option<String>);

/// 可见性判定：记忆对给定隐私上下文是否**可见**。
///
/// 规则（Section 3.3 隐私与权限）：
///
/// - Global 级别：对所有上下文可见
/// - User 级别：仅当 user_id 匹配时可见
/// - Session 级别：仅当 session_id 匹配时可见
/// - 无隐私上下文时：显示所有记忆（向后兼容）
pub(crate) fn is_visible(memory: &Memory, context: &Option<PrivacyScope>) -> bool {
    match context {
        None => true, // 无隐私上下文，全部可见
        Some((_level, session_id, user_id)) => {
            match memory.privacy_level {
                PrivacyLevel::Global => true,
                PrivacyLevel::User => {
                    // User 级别：需要匹配 user_id。
                    // `(None, None)` 表示"匿名上下文 ↔ 匿名记忆"：二者都没有
                    // user_id，语义上属于同一匿名域，允许互相合并去重。
                    // 多租户域不会走到这里（请求必须带 user_id），不存在跨租户风险。
                    match (user_id, &memory.user_id) {
                        (Some(uid), Some(mid)) => uid == mid,
                        (None, None) => true,
                        _ => false,
                    }
                }
                PrivacyLevel::Session => {
                    // Session 级别：session_id 必须匹配；
                    // 若记忆带 user_id，则 user 也必须匹配 —— 否则「自己的 user_id +
                    // 他人的 session_id」就能越权读写他人的会话级记忆。
                    let session_match = match (session_id, &memory.session_id) {
                        (Some(sid), Some(mid)) => sid == mid,
                        _ => false,
                    };
                    if !session_match {
                        return false;
                    }
                    match (&memory.user_id, user_id) {
                        (Some(mid), Some(uid)) => mid == uid,
                        (Some(_), None) => false,
                        // 旧数据可能没有 user_id：**纯 session 上下文**（请求方也没有
                        // user）保持兼容；但请求方带了 user_id 时必须拒绝 ——
                        // 否则多租户域下「自己的 user + 他人的匿名 session」
                        // 仍可跨租户读取（v0.11 独立审查修复）。
                        (None, None) => true,
                        (None, Some(_)) => false,
                    }
                }
            }
        }
    }
}

/// 查询是否在问"偏好"。
///
/// 只影响**加分**，不做硬过滤：命中偏好问法时给 `preference` 类型 +0.25，
/// 避免因为库里暂时没有 preference 记忆而返回空结果。
fn is_preference_query(query_lower: &str) -> bool {
    // 否定问法不算偏好意图："我不喜欢什么" 更像排除/对比查询，
    // 给 preference 类型加分会把结果拉向无关条目。
    const NEGATED: &[&str] = &[
        "不喜欢",
        "不常用",
        "不习惯",
        "不偏好",
        "不优先用",
        "不偏爱",
        "不倾向于",
        "not prefer",
        "don't like",
        "do not like",
    ];
    const CUES: &[&str] = &[
        "偏好",
        "prefer",
        "喜欢",
        "习惯",
        "常用",
        "倾向",
        "偏爱",
        "平时用",
        "通常用",
        "一般用",
        "优先用",
        "usually",
        "tend to",
    ];
    // 按分句判定：`不喜欢 A 但喜欢 B` 仍应识别为偏好意图；
    // 纯否定问法（单分句且被否定）返回 false。
    query_lower
        .split(['，', '。', '；', ',', ';', '？', '?', '但'])
        .any(|clause| {
            if NEGATED.iter().any(|cue| clause.contains(cue)) {
                return false;
            }
            CUES.iter().any(|cue| clause.contains(cue))
        })
}

/// 写入去重（`remember` 相似合并）所用的 Jaccard 相似度阈值。
///
/// 默认 `0.5`，与历史行为**完全一致** —— 不设环境变量时行为零变化。
///
/// 可用环境变量 `LRC_SIMILARITY_THRESHOLD` 覆盖（取值需在 `[0.0, 1.0]`，
/// 非法值回退默认）。设为接近 `1.0` 即可近乎关闭"相似即合并"，
/// 使每一次写入都独立成条、可被单独召回。
///
/// 为什么需要这个开关：默认策略下，两条 Jaccard 词集相似度 ≥ 0.5 的记忆
/// 会被**合并为一条**（内容替换 + 版本号 +1）。这对代码记忆库是合理的抗重复
/// 设计，但在"投喂的每个分块都必须能被召回"的记忆评测场景（如 AML）中，
/// 模板相近的分块会被大量压掉，导致召回量严重不足。
fn similarity_threshold_from_env() -> f32 {
    const DEFAULT: f32 = 0.5;
    match std::env::var("LRC_SIMILARITY_THRESHOLD") {
        Ok(raw) => {
            let trimmed = raw.trim();
            match trimmed.parse::<f32>() {
                Ok(v) if (0.0..=1.0).contains(&v) => {
                    if (v - DEFAULT).abs() > f32::EPSILON {
                        eprintln!(
                            "[LRC·写入去重] 相似度阈值被 LRC_SIMILARITY_THRESHOLD 覆盖为 {:.3}（默认 {:.3}）",
                            v, DEFAULT
                        );
                    }
                    v
                }
                _ => {
                    eprintln!(
                        "[LRC·写入去重] ⚠ 环境变量 LRC_SIMILARITY_THRESHOLD={:?} 非法（需 0.0~1.0），已回退默认 {:.3}",
                        raw, DEFAULT
                    );
                    DEFAULT
                }
            }
        }
        Err(_) => DEFAULT,
    }
}

/// bge-zh 官方用法：短查询侧需加检索指令前缀，文档侧不加。
/// 缺省前缀时句向量各向异性严重（实测相关对与无关对差距仅 ~0.01）。
#[cfg(feature = "ml")]
const BGE_QUERY_INSTRUCTION: &str = "为这个句子生成表示以用于检索相关文章：";

/// 向量 L2 范数（句向量余弦归一化用）。
#[cfg(feature = "ml")]
fn l2_norm(v: &[f32]) -> f32 {
    v.iter().map(|x| x * x).sum::<f32>().sqrt()
}

/// 向量点积（句向量余弦分子）。
#[cfg(feature = "ml")]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// 解析候选记忆的语义向量：**优先命中侧车缓存**，仅在未命中时于时间预算内编码回填。
///
/// **为什么需要它**（承「复用侧车缓存」决策，见内存报告 §semantic）：
/// Path A 联想探索旁路原先对**每条候选实时编码**（实测 ≈2.25s/条、并发无加速），
/// 全库规模下不可行；而仓库既有 `semantic_vectors.json` 侧车缓存设施（[`crate::state_matcher`]）
/// 此前**仅 Path B 使用**。本函数使旁路复用同一缓存，消除逐条实时编码。
///
/// 契约（不变量，逐条被 `memory_store_tests` 覆盖）：
///   - **命中判据**：条目存在**且** `v.len() == dim`（`dim > 0`）——换模型后旧维度
///     向量不可复用，视为未命中（绝不按旧维度打分，绝不放宽标准）；
///   - **预算硬保护**：每块编码前检查 `started.elapsed() >= budget` 立即截断，
///     零预算 ⇒ 零编码；**绝不超支**（外层 6s 旁路时限的兜底）；
///   - **失败诚实降级**：编码返回 `None` 或维度不符 ⇒ 该条保持 `None`，
///     不写入缓存、不置 `dirty`；
///   - **成功回填**：编码成功且维度合规 ⇒ 写回 `cache_vectors` 并置 `dirty=true`，
///     由调用方决定是否落盘。
///
/// 返回 `(每候选向量, 是否产生新回填)`，顺序与 `memories` 严格一致。
///
/// 并发说明：本函数只共享**编码闭包**（`F: Sync` ⇒ `&F: Send`），
/// 不跨线程共享 `MemoryStore` 本身（读并发改造后它已是 `Sync`，
/// 但此处按"纯函数 + 闭包"范式并行，避免在编码阶段持存储锁）。
#[cfg(feature = "ml")]
fn resolve_candidate_vectors<F>(
    memories: &[&Memory],
    cache_vectors: &mut std::collections::HashMap<String, Vec<f32>>,
    dim: usize,
    encode: F,
    budget: std::time::Duration,
) -> (Vec<Option<Vec<f32>>>, bool)
where
    F: Fn(&str) -> Option<Vec<f32>> + Sync,
{
    let mut out: Vec<Option<Vec<f32>>> = Vec::with_capacity(memories.len());
    // 第一遍：缓存命中直接复用（零编码）；未命中登记索引与文本待回填。
    let mut pending: Vec<(usize, &str)> = Vec::new();
    for memory in memories {
        if dim > 0 {
            if let Some(v) = cache_vectors.get(&memory.id) {
                if v.len() == dim {
                    out.push(Some(v.clone()));
                    continue;
                }
            }
        }
        out.push(None);
        pending.push((out.len() - 1, memory.content.as_str()));
    }
    if pending.is_empty() {
        return (out, false);
    }
    // 第二遍：预算内并行编码回填。按可用并行度分块，块间复核时间预算——
    // 单块内并发不打断，保证墙钟时间压缩到单条耗时量级（历史范式）。
    let started = std::time::Instant::now();
    let parallelism = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1);
    let encode_ref = &encode;
    let mut dirty = false;
    let mut chunk_start = 0usize;
    while chunk_start < pending.len() {
        if started.elapsed() >= budget {
            break;
        }
        let chunk_end = (chunk_start + parallelism).min(pending.len());
        let chunk = &pending[chunk_start..chunk_end];
        let encoded: Vec<Option<Vec<f32>>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|(_, text)| scope.spawn(move || encode_ref(text)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or(None))
                .collect()
        });
        for ((idx, _), vector) in chunk.iter().zip(encoded) {
            if let Some(v) = vector {
                if dim > 0 && v.len() == dim {
                    cache_vectors.insert(memories[*idx].id.clone(), v.clone());
                    out[*idx] = Some(v);
                    dirty = true;
                }
            }
        }
        chunk_start = chunk_end;
    }
    (out, dirty)
}

/// 相似检查的候选集合（P3 分层锁：**锁内**构建，**锁外**扫描）
///
/// 拆分的唯一目的：把 `remember` 的 Jaccard 全库扫描（7048 条实测约 50ms）
/// 移出存储锁。候选集合本身只依赖索引查询与快照，构建成本远低于扫描。
struct CandidateSet {
    /// 候选在快照中的 position（已排序去重）
    positions: Vec<usize>,
    /// 是否启用了候选索引（关闭时等价全库扫描）
    index_enabled: bool,
    /// 索引为空时是否回退到全库
    fallback_triggered: bool,
    /// 索引命中的 position 数（剖析用）
    indexed_position_count: usize,
    /// 同项目候选数（剖析用）
    primary_candidate_count: usize,
    /// 同语言候选数（剖析用）
    same_language_count: usize,
    /// 回退候选数（剖析用）
    fallback_candidate_count: usize,
    /// 同项目命中数（剖析用）
    same_project_count: usize,
    /// 索引模式名（剖析用）
    index_mode: &'static str,
    /// 查询内容是否含 CJK（剖析用）
    content_is_cjk: bool,
    /// 候选构建耗时（毫秒，剖析用）
    candidate_build_ms: f64,
}

impl CandidateSet {
    /// 把 position 重映射为"候选子集内的 0..len"（2026-11-05 实验）。
    ///
    /// 子集按原 `positions` 升序构建，因此扫描顺序与原来一致（仅去掉桶路由）。
    fn into_subset(mut self, len: usize) -> Self {
        self.positions = (0..len).collect();
        self
    }

    /// 是否启用 M.T.R. 桶路由（只改扫描顺序，不改候选集合）
    fn use_bucket_routing(&self) -> bool {
        let is_full_scan = !self.index_enabled || self.fallback_triggered;
        is_full_scan
            && self.positions.len() > 64
            && std::env::var_os("LRC_BUCKET_ROUTING_OFF").is_none()
    }
}

/// 扫描候选并返回第一条相似记忆（P3 分层锁：**锁外**执行，纯 CPU）
///
/// 与 [`MemoryStore::build_candidates`] 配对：候选集合在锁内构建，本函数在锁外执行，
/// 从而把 `remember` 的 Jaccard 全库扫描移出存储锁。
#[allow(clippy::too_many_arguments)]
fn scan_candidates(
    all: &[Arc<Memory>],
    candidates: &CandidateSet,
    query_jaccard_terms: &JaccardTerms,
    similarity_threshold: f32,
    privacy_context: &Option<PrivacyScope>,
    buckets: Option<&[Vec<usize>; 8]>,
    query_bagua: Option<usize>,
    scope_project: Option<&str>,
    cached_terms: Option<&std::collections::HashMap<String, Arc<JaccardTerms>>>,
) -> Option<Memory> {
    let candidate_count = candidates.positions.len();
    let mut comparisons = 0usize;
    let similarity_start = std::time::Instant::now();
    // P3 / M.T.R. 传输层：全库扫描时按"查询桶 → 相邻桶 → 其余桶"路由。
    //
    // 只改变**扫描顺序**，不改变候选集合（仍覆盖全部候选）⇒ 召回不变；
    // 相似记忆大概率落在同桶/相邻桶，命中即返回，从而减少实际比较次数。
    // 关闭开关：LRC_BUCKET_ROUTING_OFF=1（回归对照用）。
    let scan_positions: Vec<usize> = match (buckets, query_bagua) {
        (Some(buckets), Some(query_bagua)) => {
            let mut order = Vec::with_capacity(candidates.positions.len());
            order.extend(buckets[query_bagua].iter().copied());
            for d in 1..=4 {
                order.extend(buckets[(query_bagua + d) % 8].iter().copied());
                if d != 4 {
                    order.extend(buckets[(query_bagua + 8 - d) % 8].iter().copied());
                }
            }
            order
        }
        _ => candidates.positions.clone(),
    };
    // **项目隔离**：只在同项目内做相似合并。
    //
    // 为什么：候选集里同时有同项目（`primary_candidates`）与同语言的其他项目
    // （`same_language_candidates`）。跨项目合并会让调用方看到
    // "写入成功但项目里查不到" —— 记忆被静默搬进了别的项目。
    // 记忆归属是用户显式指定的，不能因为内容相似就改归属。
    //
    // 无项目的记忆（`_global_`）只与同样无项目的记忆合并。
    //
    // ★2026-11-07（代码审查 #1）：项目身份按**大小写不敏感**比较，
    //   与 `stats()` 的 `by_project` 归并口径保持一致（`YL` 与 `Yl` 视为同一项目）。
    let scope_project_lower = scope_project.map(|s| s.to_lowercase());
    for position in &scan_positions {
        let m = &all[*position];
        if m.is_expired() {
            continue;
        }
        // 隐私隔离：跳过对调用方不可见的记忆（不参与相似合并）
        if !is_visible(m, privacy_context) {
            continue;
        }
        // 项目隔离：跨项目不参与相似合并（大小写不敏感）
        let same_project = match (m.project.as_deref(), scope_project_lower.as_deref()) {
            (Some(a), Some(b)) => a.to_lowercase() == b,
            (None, None) => true,
            _ => false,
        };
        if !same_project {
            continue;
        }
        comparisons += 1;
        // ★ 2026-11-05：优先用缓存好的 Jaccard 预计算集合（省掉 to_lowercase +
        //   建 HashSet 的 ~3µs/条）；未命中时现算，结果逐位一致。
        let sim = match cached_terms.and_then(|terms| terms.get(&m.id)) {
            Some(cached) => jaccard_with_terms(query_jaccard_terms, cached),
            None => jaccard_with_terms(query_jaccard_terms, &JaccardTerms::new(&m.content)),
        };
        if sim >= similarity_threshold {
            if std::env::var_os("LRC_PROFILE_REMEMBER").is_some() {
                emit_remember_profile(format!(
                    "[LRC_PROFILING] remember candidates={} indexed_positions={} primary_candidates={} same_language_candidates={} fallback_candidates={} fallback_triggered={} fallback_comparisons={} same_project={} jaccard_comparisons={} index_mode={} query_is_cjk={} scope_project={:?} candidate_build_ms={:.3} similarity_ms={:.3} hit=true",
                    candidate_count,
                    candidates.indexed_position_count,
                    candidates.primary_candidate_count,
                    candidates.same_language_count,
                    candidates.fallback_candidate_count,
                    candidates.fallback_triggered,
                    if candidates.fallback_triggered { comparisons } else { 0 },
                    candidates.same_project_count,
                    comparisons,
                    candidates.index_mode,
                    candidates.content_is_cjk,
                    scope_project,
                    candidates.candidate_build_ms,
                    similarity_start.elapsed().as_secs_f64() * 1000.0
                ));
            }
            return Some(m.as_ref().clone());
        }
    }

    if std::env::var_os("LRC_PROFILE_REMEMBER").is_some() {
        emit_remember_profile(format!(
            "[LRC_PROFILING] remember candidates={} indexed_positions={} primary_candidates={} same_language_candidates={} fallback_candidates={} fallback_triggered={} fallback_comparisons={} same_project={} jaccard_comparisons={} index_mode={} query_is_cjk={} scope_project={:?} candidate_build_ms={:.3} similarity_ms={:.3}",
            candidate_count,
            candidates.indexed_position_count,
            candidates.primary_candidate_count,
            candidates.same_language_count,
            candidates.fallback_candidate_count,
            candidates.fallback_triggered,
            if candidates.fallback_triggered { comparisons } else { 0 },
            candidates.same_project_count,
            comparisons,
            candidates.index_mode,
            candidates.content_is_cjk,
            scope_project,
            candidates.candidate_build_ms,
            similarity_start.elapsed().as_secs_f64() * 1000.0
        ));
    }
    None
}

/// `remember` 三阶段锁解耦·阶段 1 产物（**锁内**构建，**锁外**分析）
///
/// 目的：把 `remember` 的 Jaccard 全库扫描与洛书编码移出存储锁，
/// 使单次写入的持锁时长从「扫描 + 编码 + 落盘」降为「取快照 + 落盘」。
pub enum RememberPrep {
    /// `LRC_DISABLE_MEMORY` 命中：不落盘，直接返回该记忆
    /// （Box 化：`Memory` 约 504 字节，与 `Ready` 的 8 字节差距过大）
    NoOp(Box<Memory>),
    /// 正常路径
    Ready(Box<RememberPrepData>),
}

/// 正常路径的锁内快照与候选（字段全部为只读数据，可安全跨线程）
pub struct RememberPrepData {
    memory: Memory,
    /// **候选子集**（2026-11-05 实验）：只含 `candidates.positions` 指向的条目。
    ///
    /// 修前这里是整库快照 `Arc<Vec<Memory>>`，被 `analyze()` 持有到提交前；
    /// 16 并发写时提交侧 `Arc::make_mut` 因引用计数 > 1 而**整库克隆**。
    /// 改为子集后，整库 Arc 在 `prepare_remember` 返回时即释放 ⇒ 提交可原地修改。
    snapshot: Vec<Arc<Memory>>,
    candidates: CandidateSet,
    query_terms: JaccardTerms,
    threshold: f32,
    privacy: Option<PrivacyScope>,
    buckets: Option<Arc<[Vec<usize>; 8]>>,
    scope_project: Option<String>,
    snapshot_version: u64,
    encoder: Arc<HybridLuoShuEncoder>,
    started_at: std::time::Instant,
    mem_type_str: String,
    mem_importance: u8,
    mem_tags: Vec<String>,
    /// 候选子集的 Jaccard 预计算集合（2026-11-05 实验）。
    ///
    /// 修前是整库 `Arc<HashMap>`，被 `analyze()` 持有到提交前 ⇒ 提交侧
    /// `fill_jaccard_terms` 的 `Arc::make_mut` 会整表克隆。改为子集后不再持有整表。
    cached_terms: std::collections::HashMap<String, Arc<JaccardTerms>>,
}

/// `remember` 三阶段锁解耦·阶段 2 产物（**锁外**分析完成）
pub enum RememberAnalysis {
    NoOp(Box<Memory>),
    Ready(Box<RememberAnalysisData>),
}

/// 锁外分析结果：相似记忆 + 洛书向量
pub struct RememberAnalysisData {
    memory: Memory,
    similar: Option<Memory>,
    luoshu_vec: LuoShuVector,
    encoded_content: String,
    snapshot_version: u64,
    /// 本次写入使用的相似合并阈值（提交侧并发重检必须沿用，不能回落到全局默认）
    threshold: f32,
    privacy: Option<PrivacyScope>,
    started_at: std::time::Instant,
    mem_type_str: String,
    mem_importance: u8,
    mem_tags: Vec<String>,
}

impl RememberAnalysis {
    /// 本次写入是否会**合并**进已有记忆（相似度命中 `similar`）。
    ///
    /// 只读判定，不改变任何写入行为。供 `/v1/context/migrate` 统计 `merged` 用：
    /// 迁移必须幂等，调用方需要区分"新增一条"与"合并进已有条目"。
    pub fn is_merge(&self) -> bool {
        match self {
            RememberAnalysis::NoOp(_) => false,
            RememberAnalysis::Ready(data) => data.similar.is_some(),
        }
    }

    /// 是否为 `LRC_DISABLE_MEMORY` 对照实验的空操作。
    ///
    /// 调用方据此**不得**把本条计入 `written`——NoOp 不会落盘
    /// （见 `commit_remember` 的 NoOp 分支直接返回）。
    pub fn is_noop(&self) -> bool {
        matches!(self, RememberAnalysis::NoOp(_))
    }
}

impl RememberPrep {
    /// 是否为 `LRC_DISABLE_MEMORY` 对照实验的空操作。
    ///
    /// 调用方据此可跳过昂贵的批量编码（NoOp 不会落盘，编码结果也无处使用）。
    pub fn is_noop(&self) -> bool {
        matches!(self, RememberPrep::NoOp(_))
    }

    /// 阶段 2：**锁外**执行编码与候选扫描（纯 CPU，不触碰存储）
    pub fn analyze(self) -> RememberAnalysis {
        match self {
            RememberPrep::NoOp(memory) => RememberAnalysis::NoOp(memory),
            RememberPrep::Ready(data) => {
                let data = *data;
                // v0.10.4（P0）：同一段文本只编码一次。
                // 修前此处对 `data.memory.content` 调了两次 `encode_text`——
                // 一次算八卦（桶路由），一次算洛书向量（落盘字段）。输入与函数完全相同，
                // 纯属重复计算；ML 编码器下单条写入因此白花一倍时间。
                let luoshu_vec = data.encoder.encode_text(&data.memory.content);
                Self::analyze_ready(data, luoshu_vec)
            }
        }
    }

    /// 阶段 2（**预编码变体**）：用调用方批量算好的洛书向量，跳过逐条 `encode_text`。
    ///
    /// # 契约
    ///
    /// `luoshu_vec` 必须由**同一编码器、同一角色（`Passage`）** 对
    /// `memory.content` 编码得到。批量编码与逐条编码的输出逐位一致
    /// （见 `HybridLuoShuEncoder::encode_text_batch` 文档），因此本入口
    /// **不改变任何写入语义**，只把固定开销从 N 次前向摊薄为 1 次。
    ///
    /// `RememberPrep::NoOp`（`LRC_DISABLE_MEMORY` 对照实验）忽略该参数。
    pub fn analyze_with_luoshu(self, luoshu_vec: LuoShuVector) -> RememberAnalysis {
        match self {
            RememberPrep::NoOp(memory) => RememberAnalysis::NoOp(memory),
            RememberPrep::Ready(data) => Self::analyze_ready(*data, luoshu_vec),
        }
    }

    /// `analyze` 与 `analyze_with_luoshu` 的公共后半段（候选扫描 + 产物组装）。
    fn analyze_ready(data: RememberPrepData, luoshu_vec: LuoShuVector) -> RememberAnalysis {
        let similarity_start = std::time::Instant::now();
        let query_bagua = data
            .buckets
            .as_ref()
            .map(|_| mirror_project(&luoshu_vec).best_index % 8);
        let similar = scan_candidates(
            &data.snapshot,
            &data.candidates,
            &data.query_terms,
            data.threshold,
            &data.privacy,
            data.buckets.as_deref(),
            query_bagua,
            data.scope_project.as_deref(),
            Some(&data.cached_terms),
        );
        if std::env::var_os("LRC_PROFILE_REMEMBER").is_some() {
            eprintln!(
                "[LRC_PROFILING] remember similarity_lookup_ms={:.3} found={}",
                similarity_start.elapsed().as_secs_f64() * 1000.0,
                similar.is_some()
            );
        }
        RememberAnalysis::Ready(Box::new(RememberAnalysisData {
            encoded_content: data.memory.content.clone(),
            memory: data.memory,
            similar,
            luoshu_vec,
            snapshot_version: data.snapshot_version,
            threshold: data.threshold,
            privacy: data.privacy,
            started_at: data.started_at,
            mem_type_str: data.mem_type_str,
            mem_importance: data.mem_importance,
            mem_tags: data.mem_tags,
        }))
    }
}

impl<P: Persistence> MemoryStore<P> {
    /// 创建新的记忆存储器（相似度阈值默认 0.5，可用 LRC_SIMILARITY_THRESHOLD 覆盖）
    pub fn new(persistence: P) -> Self {
        let memory_state = persistence.load_memory_state().unwrap_or_default();
        let assoc_frequency = persistence.load_assoc_frequency().unwrap_or_default();
        // 生命周期表：文件缺失/为空即空表（等价"全部 Active 且不衰减"），无需迁移。
        let lifecycle = persistence.load_lifecycle().unwrap_or_default();
        // v0.9.8：状态持久化能力**显式可见**。
        //
        // 背景：`load/save_memory_state` 与 `load/save_assoc_frequency` 有
        // trait 默认实现（返回空 + 忽略保存）。若后端未实现且**无人声明**，
        // 用户会看到"联想活性/语义吸铁石压制每次重启归零"却**毫无提示**，
        // 只感觉"联想时好时坏"——这是**静默功能降级**。
        //
        // 注意：此处用 `supports_state_persistence()` 自报开关，而不是
        // 靠"加载到的状态是否为空"推断——首次运行（正常的空）与
        // 后端不持久化（降级的空）在返回值上**完全一样**，无法区分。
        if !persistence.supports_state_persistence() {
            eprintln!(
                "[LRC·持久化] ⚠ 当前后端未实现状态持久化：\
联想活性（近期在想什么）与「语义吸铁石」压制统计**仅在本进程内有效，重启后归零**。\
这是已知限制，不是故障；若需跨重启保留，请使用 JSON 后端（默认）。"
            );
        }
        // 质疑二·终极：启动时打印完整的隐私清单，而非一闪而过的日志
        eprintln!(
            "{}",
            crate::engine::user_feedback::UserFeedback::privacy_manifest()
        );

        let mut store = Self {
            persistence,
            similarity_threshold: similarity_threshold_from_env(),
            // v0.9.11（G9 / CR-24）：改用合成阈值的**单一真源**（修前此处硬编码 3 / 0.4）
            synthesis_min_cluster: std::sync::atomic::AtomicUsize::new(
                crate::engine::synthesis_engine::DEFAULT_MIN_CLUSTER,
            ),
            synthesis_similarity: crate::engine::synthesis_engine::DEFAULT_SIMILARITY,
            luoshu_encoder: Arc::new(HybridLuoShuEncoder::default()),
            dao_metrics: DaoMetrics::new(),
            synthesis_journal: std::sync::RwLock::new(SynthesisJournal::new()),
            dao_regulator: std::sync::RwLock::new(DaoRegulator::new()),
            regulator_heartbeat: std::sync::RwLock::new(RegulatorHeartbeat::default()),
            synthesis_engine: std::sync::RwLock::new(SynthesisEngine::new(
                SynthesisConfig::default(),
            )),
            decay_config: std::sync::RwLock::new(DecayConfig::default()),
            graph_store: std::sync::RwLock::new(None),
            memory_state_machine: std::sync::RwLock::new(MemoryStateMachine::from_state(
                memory_state,
            )),
            user_feedback: std::sync::RwLock::new(UserFeedback::new()),
            memory_gc: std::sync::RwLock::new(MemoryGarbageCollector::default()),
            gc_pending: std::sync::atomic::AtomicBool::new(false),
            synthesis_pending: std::sync::atomic::AtomicBool::new(false), // v0.5.4 初始无待合成任务
            audit_trail: std::sync::RwLock::new(AuditTrail::new()),
            hint_escalation: std::sync::RwLock::new(HintEscalationTracker::new()),
            // 质疑五·终极：初始化复杂度预算
            // 当前系统: ~20 个核心模块, ~200 个 pub fn, ~40 个跨模块依赖, 最深因果链 5 层
            complexity_budget: std::sync::RwLock::new({
                let mut budget = ComplexityBudget::new();
                budget.update(20, 200, 40, 5);
                budget
            }),
            // v0.5.4 增量缓存初始化（v0.9.7：整体委托 MemoryStoreCache）
            cache: crate::memory_store_cache::MemoryStoreCache::new(assoc_frequency),
            // v0.9.13：联想统计表缓存初始为空，首次检索时惰性建表
            assoc_tables_cache: std::sync::Mutex::new(None),
            // v0.9.13：artifact 抽取缓存初始为空，首次建表时逐条填充
            artifact_cache: std::sync::Mutex::new(std::collections::HashMap::new()),
            // v0.5.5 P1-1：LLM 默认未配置，由 sidecar 启动后通过 set_llm_configured() 设置
            llm_configured: std::sync::atomic::AtomicBool::new(false),
            // v0.6.0+ 参赛扩展：探索日志默认禁用
            exploration_logger: std::sync::RwLock::new(
                crate::engine::exploration_log::ExplorationLogger::disabled(),
            ),
            lifecycle: std::sync::RwLock::new(lifecycle),
            lifecycle_dirty: std::sync::atomic::AtomicBool::new(false),
            lifecycle_flushed_at: std::sync::Mutex::new(std::time::Instant::now()),
            pending_recall_effects: std::sync::Mutex::new(Vec::new()),
            pending_audit: std::sync::Mutex::new(Vec::new()),
        };
        // A+B+D：构造期用存量语料定型 IDF 表（编码器此后不再自动变更）
        store.init_encoder_idf();
        store
    }

    /// 创建使用统计编码器的 MemoryStore（跳过 ML 模型下载，适合基准测试）
    ///
    /// **v0.9.11（G9 / CR-25）**：修前本函数把 `new()` 的构造逻辑**逐字复制了近 40 行**，
    /// 只在 3 个字段上不同 ⇒ 任何字段级改动都必须两处同步，漏一处即产生
    /// "两个构造函数造出的 store 不一致"这类**静默差异**（且极难发现）。
    /// 现改为复用 `new()` 再覆写那 3 个字段 —— 与同文件 `new_with_encoder` 同一模式。
    pub fn new_statistical(persistence: P) -> Self {
        let mut store = Self::new(persistence);
        // ① 编码器：统计模式（ml 下用无模型的统计编码器；非 ml 下本就只有统计编码器）
        #[cfg(feature = "ml")]
        {
            store.luoshu_encoder = Arc::new(HybridLuoShuEncoder::new_statistical());
        }
        #[cfg(not(feature = "ml"))]
        {
            store.luoshu_encoder = Arc::new(HybridLuoShuEncoder::new());
        }
        // ②/③ P8.2o 状态化方案：统计模式构造点**不加载磁盘状态与统计**，以空态起步。
        // （`new()` 会先加载再用，这里覆写为空；语义与修前一致，仅多一次磁盘读。）
        *store.memory_state_machine.write_recover() = MemoryStateMachine::new();
        store.cache = crate::memory_store_cache::MemoryStoreCache::new(AssocFrequency::default());
        // 编码器已被替换 ⇒ 用存量语料重新定型 IDF（A+B+D）
        store.rebuild_encoder_idf();
        store
    }

    /// v0.9.0 新增：创建带指定编码器的 MemoryStore
    ///
    /// 用于 sidecar 启动时根据本地模型检测结果注入 ML 语义编码器。
    /// 复用 `new()` 的全部初始化逻辑，仅替换洛书编码器，
    /// 避免复制构造函数导致字段遗漏。
    pub fn new_with_encoder(persistence: P, luoshu_encoder: HybridLuoShuEncoder) -> Self {
        let mut store = Self::new(persistence);
        store.luoshu_encoder = Arc::new(luoshu_encoder);
        // 编码器已被替换 ⇒ 用存量语料重新定型 IDF（A+B+D）
        store.rebuild_encoder_idf();
        store
    }

    /// v0.9.0 新增：判断当前编码器是否为 ML 语义模式（而非统计降级模式）
    ///
    /// 统计模式下洛书 9 维向量对语义的区分度低，深度检索路径（trapezoid_focus_recall）
    /// 会把不相关记忆排到前面，稀释字面匹配结果。调用方据此决定是否跳过深度路径。
    pub fn is_ml_encoder(&self) -> bool {
        self.luoshu_encoder.get_status().mode.as_str() == "ml"
    }

    /// 状态驱动发现（方向二）：编码**单条文本**为完整句向量（bge 原始维度）。
    ///
    /// **为什么需要这个入口**（实测驱动）：
    /// 状态驱动发现的语义匹配需要"道体状态锚点 → 句向量"，再与记忆缓存向量
    /// 做点积。9 维洛书投影承载不了语义区分度（实测：语义差异极大的文本
    /// 只落 2 个母卦、真实库 4450 条中 96.8% 同属一卦），故必须用**未投影的
    /// 完整句向量**。
    ///
    /// 契约：
    ///   - ML 编码器不可用（未开 ml feature / 模型缺失）→ 返回 None，调用方
    ///     回退到标签匹配路径（绝不放宽标准，也不报错）；
    ///   - 单条耗时实测 ≈2.25s（bge-base-zh, 6 核已饱和、并发无加速），
    ///     **故调用方只能编码极少量文本**（如单个锚点），不得逐条编码全库。
    #[cfg(feature = "ml")]
    pub fn encode_sentence_vector(&self, text: &str) -> Option<Vec<f32>> {
        self.luoshu_encoder.encode_embedding(text)
    }

    /// 非 ml 构建下的同名入口：恒返回 None（调用方回退标签匹配）。
    #[cfg(not(feature = "ml"))]
    pub fn encode_sentence_vector(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    /// v0.9.7 联想探索·真实语义相似度（bge 完整句向量余弦，0-1）。
    ///
    /// 9 维洛书投影粒度太粗，承担不了"重要日子 ↔ 结婚纪念日"这类
    /// 语义强相关、词面零重叠的判断；本方法用底层 BERT 句向量直接
    /// 计算余弦。ML 编码器不可用（未加载/未启用 ml feature）时全部
    /// 返回 None，调用方退回纯词面通路——绝不放宽标准。
    ///
    /// 查询向量只编码一次，候选并行编码（见下）。调用方应惰性使用：
    /// 仅在词面门禁无人通过时调用，避免给常规检索热路径增加 ML 开销。
    #[cfg(feature = "ml")]
    pub fn semantic_similarities(&self, query: &str, memories: &[&Memory]) -> Vec<Option<f32>> {
        self.semantic_similarities_impl(query, memories, false, None)
    }

    /// v0.9.7 联想探索·去中心化语义相似度（P8.2j 实验通路，默认关）。
    ///
    /// 与 [`Self::semantic_similarities`] 的唯一差别：算余弦前，以**候选池自身的
    /// 均值向量**估计句向量的公共分量，并从查询/文档两侧同时减去（mean-centering）。
    /// 动机：bge-zh 句向量各向异性严重——全库向量挤在一个公共方向附近，使无关内容
    /// 的绝对余弦也被抬到 0.6+，任何绝对/相对标量阈值都难分离（P8.2h/P8.2i 已实测）。
    ///
    /// 用候选池均值而非全库均值，是因为全库均值需常驻全库向量（P8.2j 行动前侦查已证
    /// 仓库既有缓存为 2026-06-03 旧语料 208 维、不可复用，全库重编码叠加 10.8 的编码
    /// 吞吐风险）；而候选池向量本就要编码，属**零额外编码开销**，可满足旁路 6s 硬时限。
    ///
    /// 本方法仅在门控 `LRC_ASSOC_DEBIAS` 开启时被调用；关闭时生产路径仍走
    /// [`Self::semantic_similarities`]，与 P8.2h 逐字节一致（零影响承诺）。
    ///
    /// `suppress`（P8.2n）为可选的**池内中心度压制强度 λ**：`None` = 不压制，
    /// 与 P8.2m 逐字节一致；`Some(λ)` = 对显著超出池内中位中心度的候选按
    /// `s' = s − λ·max(0, κ − median(κ))` 扣减余弦（κ = 候选与同池其他候选的
    /// 平均去中心化余弦）。压制**以去中心化池内口径为界**——调用方须同时开启
    /// `LRC_ASSOC_DEBIAS`，否则本参数不生效（原始空间无中心度语义）。
    #[cfg(feature = "ml")]
    pub fn semantic_similarities_debiased(
        &self,
        query: &str,
        memories: &[&Memory],
        suppress: Option<f32>,
    ) -> Vec<Option<f32>> {
        self.semantic_similarities_impl(query, memories, true, suppress)
    }

    /// 语义相似度公共实现。`decenter=false` 时与历史实现逐字节一致；
    /// `decenter=true` 时追加"候选池均值去中心化"步骤（P8.2j）；
    /// `suppress=Some(λ)` 时在去中心化余弦上追加"池内中心度去偏"（P8.2n）。
    ///
    /// 本方法保持"实时逐条编码"语义（供历史通路与既有测试使用）；旁路的
    /// 侧车缓存复用入口见 [`Self::semantic_similarities_cached`]。两者打分逻辑
    /// 共用 [`Self::score_semantic_vectors`]，确保判别力**逐字节一致**。
    #[cfg(feature = "ml")]
    fn semantic_similarities_impl(
        &self,
        query: &str,
        memories: &[&Memory],
        decenter: bool,
        suppress: Option<f32>,
    ) -> Vec<Option<f32>> {
        let instructed_query = format!("{BGE_QUERY_INSTRUCTION}{query}");
        let Some(q) = self.luoshu_encoder.encode_embedding(&instructed_query) else {
            return vec![None; memories.len()];
        };
        let q_norm_pre = l2_norm(&q);
        if !q_norm_pre.is_finite() || q_norm_pre <= 0.0 {
            return vec![None; memories.len()];
        }
        // v0.9.7 性能修复：候选并行编码。语义旁路只在词面零命中时触发，
        // 候选逐条串行前向（每条 ~2s）会在 root 召回阶段耗尽外层 15s
        // 超时，把"诚实空态"变成 503 错误。std::thread::scope 并发前向，
        // 墙钟时间压缩到单条耗时量级。
        // 注意：跨线程只共享编码器字段（HybridLuoShuEncoder 本身 Sync），
        // 不共享 MemoryStore 本身——编码阶段不持存储锁。
        let encoder = &self.luoshu_encoder;
        let vectors: Vec<Option<Vec<f32>>> = std::thread::scope(|scope| {
            let handles: Vec<_> = memories
                .iter()
                .map(|m| {
                    let content = m.content.clone();
                    scope.spawn(move || encoder.encode_embedding(&content))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or(None))
                .collect()
        });
        self.score_semantic_vectors(q, q_norm_pre, vectors, memories, decenter, suppress)
    }

    /// 语义打分：给定查询向量与候选向量，产出每候选相似度（0-1 或 None）。
    ///
    /// **逐字节保留历史打分逻辑**——`!decenter` 原始余弦 / `decenter` 池内
    /// 去中心化 / `suppress` 跨查询留一率折扣。两条入口（实时编码
    /// [`Self::semantic_similarities_impl`] 与缓存复用
    /// [`Self::semantic_similarities_cached`]）共用本函数，保证判别力零偏移。
    ///
    /// `q` 以值传入：去中心化分支需就地在查询侧减去池均值。
    #[cfg(feature = "ml")]
    fn score_semantic_vectors(
        &self,
        mut q: Vec<f32>,
        q_norm_pre: f32,
        vectors: Vec<Option<Vec<f32>>>,
        memories: &[&Memory],
        decenter: bool,
        suppress: Option<f32>,
    ) -> Vec<Option<f32>> {
        if !decenter {
            // 历史路径（逐字节保留）：直接以原始句向量算余弦。
            return memories
                .iter()
                .zip(vectors)
                .map(|(_, v)| {
                    let v = v?;
                    let n = l2_norm(&v);
                    if !n.is_finite() || n <= 0.0 || v.len() != q.len() {
                        return None;
                    }
                    Some((dot(&q, &v) / (q_norm_pre * n)).clamp(0.0, 1.0))
                })
                .collect();
        }
        // P8.2j 去中心化：以候选池内"维度合法"的向量估计公共分量（均值向量），
        // 查询与文档两侧同时减去后再算余弦。池内向量本就要编码，零额外编码开销。
        let mut mean = vec![0.0f32; q.len()];
        let mut counted = 0usize;
        for v in vectors.iter().flatten() {
            if v.len() != q.len() {
                continue;
            }
            for (acc, x) in mean.iter_mut().zip(v.iter()) {
                *acc += *x;
            }
            counted += 1;
        }
        if counted == 0 {
            return vec![None; memories.len()];
        }
        let inv = 1.0f32 / counted as f32;
        for acc in mean.iter_mut() {
            *acc *= inv;
        }
        // 公共分量同时从查询侧与文档侧减去（对称去中心化），保持余弦可比性。
        for (x, m) in q.iter_mut().zip(mean.iter()) {
            *x -= *m;
        }
        let q_norm = l2_norm(&q);
        if !q_norm.is_finite() || q_norm <= 0.0 {
            return vec![None; memories.len()];
        }
        // 第一遍：算各候选的去中心化余弦。`suppress=None` 时下面的返回值与
        // P8.2m 逐字节一致（同一表达式、同一顺序）。
        let mut sims: Vec<Option<f32>> = Vec::with_capacity(memories.len());
        for v in &vectors {
            let Some(v) = v.as_ref() else {
                sims.push(None);
                continue;
            };
            if v.len() != q.len() {
                sims.push(None);
                continue;
            }
            let centered: Vec<f32> = v.iter().zip(mean.iter()).map(|(x, m)| *x - *m).collect();
            let n = l2_norm(&centered);
            if !n.is_finite() || n <= 0.0 {
                sims.push(None);
                continue;
            }
            sims.push(Some((dot(&q, &centered) / (q_norm * n)).clamp(0.0, 1.0)));
        }
        let Some(lambda) = suppress else {
            return sims;
        };
        if !lambda.is_finite() || lambda <= 0.0 {
            return sims;
        }
        // P8.2o 状态化压制（跨查询命中频次折扣）：以**独立统计文件**持久化的
        // 跨查询文档频率 df(content) 计算留一命中率
        //   l1_rate(c) = df(c) / max(total_queries, 1)
        // 作为"语义吸铁石"的真实度量，替代 P8.2n 的池内中心度**无状态代理**
        // （该代理在 §10.17 实测证伪：κ 仅随去中心化模长单调递减，霸榜者恰是
        // 模长最大者 ⇒ excess=0 ⇒ 永不被压，反杀平庸正确召回）。折扣形式
        //   s' = s − λ·l1_rate(c)，**不额外 clamp**
        // 与 §10.19 探针口径逐字一致（对 H2 不施加人为偏利）。
        //
        // 留一法保证：调用方（`run_association_explore`）必须在**完成本次压制判定
        // 之后**才调用 `record_assoc_query` 累计本查询的池，故当前查询不计入自身
        // 贡献——在线增量口径 (df+1)/(n+1) 与离线探针 (df_all−1)/(n_all−1) 恒等
        // （df_all = df+1、n_all = n+1），满足 §10.19.1 的防自证要求。
        //
        // 该量以"跨查询出现次数"为统计口径，是**跨查询原生可比的状态量**——正落在
        // §10.18 否证边界（查询内、无状态标量阈值族）之外（见 §10.19.4）。
        let freq = self.cache.borrow_assoc();
        for (memory, s) in memories.iter().zip(sims.iter_mut()) {
            let Some(s) = s else { continue };
            let rate = freq.leave_one_rate(&memory.content);
            if rate > 0.0 {
                *s -= lambda * rate;
            }
        }
        drop(freq);
        sims
    }

    /// v0.9.8 联想探索·**缓存复用**语义相似度（承「复用侧车缓存」决策）。
    ///
    /// 与 [`Self::semantic_similarities`] 的差别**仅在候选向量的取得方式**：
    ///   - 本方法**优先命中** `semantic_vectors.json` 侧车缓存（零编码），仅对
    ///     未命中项在 `encode_budget` 内编码回填（见 `resolve_candidate_vectors`）；
    ///   - 历史方法对**每条候选实时编码**，全库规模不可行。
    ///
    /// 打分逻辑与 `semantic_similarities_impl` 共用 `score_semantic_vectors`，
    /// 判别力零偏移。
    ///
    /// 返回 `(每候选相似度, 是否产生新回填, 查询向量维度)`：
    ///   - `dim == 0` 表示编码器不可用（诚实降级，调用方不应落盘）；
    ///   - `dirty == true` 时调用方应将更新后的缓存落盘（
    ///     见 [`crate::state_matcher::save_semantic_cache`]）。
    ///
    /// **调用约束**：`cache_vectors` 由调用方从侧车文件载入并在维度变更时
    /// 先行校准（[`crate::state_matcher::ensure_semantic_cache_dim`]），
    /// 本方法只负责命中/回填，不负责版本与维度治理。
    #[cfg(feature = "ml")]
    pub fn semantic_similarities_cached(
        &self,
        query: &str,
        memories: &[&Memory],
        cache_vectors: &mut std::collections::HashMap<String, Vec<f32>>,
        decenter: bool,
        suppress: Option<f32>,
        encode_budget: std::time::Duration,
    ) -> (Vec<Option<f32>>, bool, usize) {
        let instructed_query = format!("{BGE_QUERY_INSTRUCTION}{query}");
        let Some(q) = self.luoshu_encoder.encode_embedding(&instructed_query) else {
            return (vec![None; memories.len()], false, 0);
        };
        let q_norm_pre = l2_norm(&q);
        if !q_norm_pre.is_finite() || q_norm_pre <= 0.0 {
            return (vec![None; memories.len()], false, 0);
        }
        let dim = q.len();
        // 跨线程只共享编码器字段（编码阶段不持存储锁）。
        let encoder = &self.luoshu_encoder;
        let (vectors, dirty) = resolve_candidate_vectors(
            memories,
            cache_vectors,
            dim,
            |text| encoder.encode_embedding(text),
            encode_budget,
        );
        let sims =
            self.score_semantic_vectors(q, q_norm_pre, vectors, memories, decenter, suppress);
        (sims, dirty, dim)
    }

    /// 非 ml 构建：缓存复用语义相似度同样恒不可用（无编码器、无向量可算）。
    /// 返回 `dim == 0` 明确告知调用方**未产出任何向量**，不应落盘缓存。
    #[cfg(not(feature = "ml"))]
    pub fn semantic_similarities_cached(
        &self,
        _query: &str,
        memories: &[&Memory],
        _cache_vectors: &mut std::collections::HashMap<String, Vec<f32>>,
        _decenter: bool,
        _suppress: Option<f32>,
        _encode_budget: std::time::Duration,
    ) -> (Vec<Option<f32>>, bool, usize) {
        (vec![None; memories.len()], false, 0)
    }

    /// 非 ml 构建：语义相似度恒不可用（返回全 None），词面通路独自生效。
    #[cfg(not(feature = "ml"))]
    pub fn semantic_similarities(&self, _query: &str, memories: &[&Memory]) -> Vec<Option<f32>> {
        vec![None; memories.len()]
    }

    /// 非 ml 构建：去中心化语义相似度同样恒不可用（门控开启也不改变行为）。
    /// P8.2n/P8.2o 压制参数在非 ml 下无编码器可依，同样静默忽略。
    #[cfg(not(feature = "ml"))]
    pub fn semantic_similarities_debiased(
        &self,
        _query: &str,
        memories: &[&Memory],
        _suppress: Option<f32>,
    ) -> Vec<Option<f32>> {
        vec![None; memories.len()]
    }

    /// P8.2o 状态化方案：累计一次查询的根候选池命中频次，并持久化统计快照。
    ///
    /// **留一法调用约束（强）**：调用方必须在**完成本次压制判定之后**才调用本方法。
    /// 判定读取的是"本次查询尚未计入"的历史统计，故当前查询不计入自身贡献；
    /// 在线增量口径 `df(c)/max(total,1)` 与离线探针
    /// `(df_all − 1_{c∈q池})/(n_all − 1)` 恒等（df_all = df+1、n_all = n+1），
    /// 满足防自证要求（口径推导见 [`Self::semantic_similarities_impl`] 内注释）。
    ///
    /// 持久化失败不阻塞检索/探索——跨查询统计是增强项，与 `bake_activation`
    /// 对 `save_memory_state` 的容错同一范式（`let _ =`）。
    pub fn record_assoc_query(&self, pool_contents: &[String]) {
        if pool_contents.is_empty() {
            // 与离线探针口径一致：空池不计数（探针见空池直接 continue）
            return;
        }
        {
            let mut freq = self.cache.borrow_assoc_mut();
            freq.record_query(pool_contents.iter().map(|s| s.as_str()));
        }
        let snapshot = self.cache.assoc_snapshot();
        let _ = self.persistence.save_assoc_frequency(&snapshot);
    }

    /// v0.6.0+ 参赛扩展：设置探索日志记录器
    /// 由 sidecar 启动时根据 `--exploration-log <path>` 参数注入
    /// 未调用此方法时，所有日志调用为空操作（disabled 模式）
    pub fn set_exploration_logger(
        &self,
        logger: crate::engine::exploration_log::ExplorationLogger,
    ) {
        *self.exploration_logger.write_recover() = logger;
    }

    /// v0.5.5 P1-1：设置 LLM 配置状态
    /// LLM 配置后替代本地 ML 模型提供语义理解能力，编码器不再视为"降级"
    /// 由 sidecar 启动后根据 LLM 配置情况调用
    pub fn set_llm_configured(&self, configured: bool) {
        self.llm_configured
            .store(configured, std::sync::atomic::Ordering::Relaxed);
    }

    /// v0.5.5 P1-1：获取 LLM 配置状态
    pub fn is_llm_configured(&self) -> bool {
        self.llm_configured
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 检查编码器是否处于降级状态（条件编译：仅 ml feature 时检查）
    #[cfg(feature = "ml")]
    fn check_encoder_degraded(encoder: &HybridLuoShuEncoder) -> bool {
        encoder.is_degraded()
    }

    #[cfg(not(feature = "ml"))]
    fn check_encoder_degraded(_encoder: &HybridLuoShuEncoder) -> bool {
        false // 纯统计编码器永不降级
    }

    /// 获取编码器恢复进度（条件编译：仅 ml feature 时获取）
    #[cfg(feature = "ml")]
    fn get_encoder_recovery_progress(encoder: &HybridLuoShuEncoder) -> (u32, u32) {
        encoder.recovery_progress()
    }

    #[cfg(not(feature = "ml"))]
    fn get_encoder_recovery_progress(_encoder: &HybridLuoShuEncoder) -> (u32, u32) {
        (0, 0) // 纯统计编码器无恢复进度
    }

    // ============================================================
    // v0.5.4 增量缓存辅助方法
    // ============================================================

    /// 确保缓存有效并返回全量记忆快照
    ///
    /// v0.9.7（GLOBAL_CODE_REVIEW_REPORT P2-2）：缓存的存储与惰性加载已外提至
    /// [`crate::memory_store_cache::MemoryStoreCache`]，本方法仅保留"脏则先从持久层
    /// 加载，再取副本"的编排与性能剖析埋点，行为与拆分前逐字节一致。
    ///
    /// ★ v0.9.13（建议二）：返回值由 `Vec<Memory>` 改为 `Arc<Vec<Memory>>`。
    /// 修前每次调用都深拷贝整库，而一次 enrich 内会调用十余次
    /// （快路 recall、深路 recall、联想扩散的每个节点、`expand_associations`、
    /// 关联三表建表……），这些拷贝全在存储锁内，是锁等待与 503 的结构性成本。
    /// 改为 `Arc` 后**读取路径零拷贝**：同一次请求里的所有读取共享同一份不可变视图，
    /// 写入路径走 `Arc::make_mut`（写时复制），语义上"快照不受后续写入影响"不变。
    ///
    /// 需要可变副本的调用方（过滤/排序/回写）显式 `(*snapshot).clone()` 或
    /// `Arc::make_mut`——这与修前"拿到的本来就是独立副本"的代价相同。
    fn load_cached(&self) -> Result<Arc<Vec<Arc<Memory>>>, PersistenceError> {
        let load_start = std::time::Instant::now();
        // v0.9.11（G9 收尾 / CR-42）：除"自身脏"外，还要看**数据源指纹**是否变了 ——
        // 多窗口桌面端 / CLI 与 sidecar 并存时，别的进程写入不会通知本进程，
        // 修前本进程会**无限期读陈旧数据**（用户："我明明刚记过，怎么搜不到"）。
        let fingerprint = self.persistence.source_fingerprint();
        let needed_reload = self.cache.needs_reload(fingerprint);
        if needed_reload {
            let loaded = self.persistence.load_all_memories()?;
            self.cache.store(loaded, fingerprint);
        }
        let result = self.cache.snapshot();
        if std::env::var_os("LRC_PROFILE_REMEMBER").is_some() {
            eprintln!(
                "[LRC_PROFILING] load_cached_ms={:.3} cache_reload={} memory_count={}",
                load_start.elapsed().as_secs_f64() * 1000.0,
                needed_reload,
                result.len()
            );
        }
        Ok(result)
    }

    /// 构造期一次性初始化编码器的 bigram IDF 表（A+B+D 的 B 部分）。
    ///
    /// **为什么需要**：身份通道此前用"文档内逆频率"（A+D），只能压制**单篇内**
    /// 的高频 bigram，压不住**跨文档**的通用组合（如英文 "th"、中文 "的"）。
    /// 语料级 IDF 才能把"全库都有的组合"降权，实测最大落宫占比 62.1% → 24.7%。
    ///
    /// **为什么必须在构造期定型**：IDF 是语料级统计量，一旦变化，**已落盘的
    /// `bagua_index` 就会与当前编码器不一致**（存量记忆是用旧 IDF 编码的）。
    /// 因此编码器必须在 store 可用之前定型，整个生命周期不再自动变更；
    /// 需要刷新统计量时走显式入口 [`Self::rebuild_encoder_idf`]，
    /// 并配合 `reclassify_bagua` 重算存量派生字段。
    ///
    /// 同时把语料装入缓存，避免首次访问重复解析整库。
    #[cfg(not(feature = "ml"))]
    fn init_encoder_idf(&mut self) {
        if let Ok(mems) = self.persistence.load_all_memories() {
            if !mems.is_empty() {
                let texts: Vec<&str> = mems.iter().map(|m| m.content.as_str()).collect();
                self.apply_idf_from_texts(&texts);
            }
            let fingerprint = self.persistence.source_fingerprint();
            self.cache.store(mems, fingerprint);
        }
    }

    /// 从语料构建并注入 IDF 表；语料无区分度（单篇 / 所有 bigram 全库通用）时
    /// 放弃注入、保持 A+D，避免身份通道被整体归零。
    ///
    /// 返回是否真正注入。
    #[cfg(not(feature = "ml"))]
    fn apply_idf_from_texts(&self, texts: &[&str]) -> bool {
        let idf = HybridLuoShuEncoder::build_idf(texts);
        if idf.is_empty() || idf.max_weight() <= 0.0 {
            return false;
        }
        self.luoshu_encoder.set_idf(idf);
        true
    }

    /// ml 构建下编码器是 ML 语义模型，IDF 表不适用（空实现，保持调用点同构）。
    #[cfg(feature = "ml")]
    fn init_encoder_idf(&mut self) {}

    /// 用当前全库语料重建编码器 IDF 表（A+B+D 的 B 部分）。
    ///
    /// 供压测/基准在批量导入后刷新统计量。**注意**：重建会改变编码口径，
    /// 存量记忆的 `bagua_index` 随之过期，需配合 `reclassify_bagua` 重算。
    /// 返回参与统计的记忆条数（0 表示库为空、未构建）。
    pub fn rebuild_encoder_idf(&self) -> usize {
        #[cfg(not(feature = "ml"))]
        {
            if self.ensure_cache_loaded().is_err() {
                return 0;
            }
            let snapshot = self.cache.snapshot();
            if snapshot.is_empty() {
                return 0;
            }
            let texts: Vec<&str> = snapshot.iter().map(|m| m.content.as_str()).collect();
            if self.apply_idf_from_texts(&texts) {
                snapshot.len()
            } else {
                0
            }
        }
        #[cfg(feature = "ml")]
        {
            0
        }
    }

    /// 标记缓存为脏：任何写操作（保存/删除/修改）后调用
    /// 下次 load_cached 时会重新从持久层加载
    fn invalidate_cache(&self) {
        self.cache.invalidate();
    }

    /// 确保缓存有效（脏则从持久层重载），**不做任何克隆**
    ///
    /// 供只读元信息查询使用（如"某 ID 是否存在"）——这类调用不需要
    /// `Memory` 本体，只需缓存处于可用状态。
    fn ensure_cache_loaded(&self) -> Result<(), PersistenceError> {
        // v0.9.11（G9 收尾 / CR-42）：与 `load_cached` 同口径 —— 别的进程写入也要被发现。
        let fingerprint = self.persistence.source_fingerprint();
        if self.cache.needs_reload(fingerprint) {
            let loaded = self.persistence.load_all_memories()?;
            self.cache.store(loaded, fingerprint);
        }
        Ok(())
    }

    /// 判断指定 ID 的记忆是否存在（v0.9.8 审查 G6 修复引入）
    ///
    /// 与 `memories_by_ids(&[id]).len() == 1` 等价，但**不克隆记忆本体**：
    /// 后者会走 `load_cached()` → `snapshot()`（整库深拷贝）再过滤，
    /// 在逐条调用的存在性校验路径上是纯浪费。
    ///
    /// # 为什么返回 `Result` 而非 `bool`
    ///
    /// 初版写成"出错即 `false`"，但那是**静默降级**：磁盘故障与"该 ID 确实
    /// 不存在"会得到同一个结果，而两者对调用方的含义完全不同——前者是
    /// 系统故障（应上报），后者是**正常的业务过滤**（宁缺勿错，静默跳过）。
    /// 把故障伪装成业务拒绝，排查时看到的是"边被规则拒了"，而无从知道
    /// 持久层不可读。故错误**必须**向上传播（与原来的 `load_cached()?` 一致）。
    pub fn has_memory_id(&self, id: &str) -> Result<bool, PersistenceError> {
        self.ensure_cache_loaded()?;
        Ok(self.cache.contains_id(id))
    }

    /// 按 ID 集合只读取出记忆（P7 主动发现构造探索查询用）。
    ///
    /// 语义：纯读，不做过滤/排序/写回。`ids` 为空时返回空列表。
    /// 抽出本方法的原因：`load_cached` 是私有实现细节，而调用方（discovery）
    /// 需要一个"只读、不触发任何状态写入"的公开入口——若改用 `list_memories`
    /// 则要先全量排序再按 limit 截断，既多算又可能截不到目标 ID。
    pub fn memories_by_ids(&self, ids: &[String]) -> Vec<Memory> {
        if ids.is_empty() {
            return Vec::new();
        }
        let wanted: std::collections::HashSet<&str> = ids.iter().map(|s| s.as_str()).collect();
        // ★ v0.9.13（建议二）：快照是共享的 `Arc`，只克隆命中的少数几条（修前克隆整库）
        self.load_cached()
            .unwrap_or_default()
            .iter()
            .filter(|m| wanted.contains(m.id.as_str()))
            .map(|m| m.as_ref().clone())
            .collect()
    }

    /// 按 id 取记忆，并**强制施加可见性过滤**（纵深防御）。
    ///
    /// ## 为什么需要它（安全性质，不是可选优化）
    ///
    /// [`Self::memories_by_ids`] 只按 id 匹配、**不做任何可见性判断**。
    /// 调用方若用它把「联想补全」的结果并回检索出口（`v1_api` 的 P8），
    /// 就等于把越权防线**完全押在"上游 `expand_associations` 已过滤"这一个单点上**：
    /// 上游一旦被改坏或误配 `expand_filter`，出口会**静默带出其他 user/session
    /// 的私有记忆**——而"出口不得泄漏"是产品红线。
    ///
    /// 本方法在**出口处再判一次** `is_visible`，取向与 `privacy::inherit_privacy`
    /// 的 fail-closed 一致：**可见性不成立即剔除**。
    pub fn memories_by_ids_visible(
        &self,
        ids: &[String],
        privacy_context: &Option<(PrivacyLevel, Option<String>, Option<String>)>,
    ) -> Vec<Memory> {
        self.memories_by_ids(ids)
            .into_iter()
            .filter(|m| is_visible(m, privacy_context))
            .collect()
    }

    /// v0.9.7 审查修复：外部替换数据文件（如备份恢复）后强制失效内存缓存，
    /// 否则后续读取仍返回恢复前的旧缓存数据
    pub fn invalidate_cache_after_external_restore(&self) {
        self.cache.invalidate();
    }

    fn mark_cache_dirty_preserving_index(&self) {
        self.cache.mark_dirty_preserving_index();
    }

    fn recall_document(&self, memory: &Memory) -> crate::memory_store_cache::RecallDocument {
        self.cache.recall_document(memory)
    }

    /// 统计一条记忆与查询的词面实质重叠 token 数（v0.9.7 精确度门禁信号源）。
    ///
    /// 复用 recall 内部的规范化文档缓存与词边界匹配逻辑，保证与评分口径
    /// 完全一致。调用方（联想探索 API）用它实现"根节点必须与查询实质
    /// 共鸣"的门禁：仅凭单个泛指词（如"什么"）重叠的无关记忆不得上位。
    ///
    /// # 参数
    /// - `memory`：待统计的候选记忆
    /// - `query_tokens`：调用方预先用 [`tokenize_query`] 分好的查询 token
    ///   （避免对同一查询的 N 条候选重复分词）
    pub fn query_overlap_count(&self, memory: &Memory, query_tokens: &[String]) -> usize {
        let content_lower = self.recall_document(memory).normalized_content;
        query_tokens
            .iter()
            .filter(|token| contains_word(&content_lower, token))
            .count()
    }

    /// 设置冲突检测的相似度阈值
    ///
    /// 范围 0.0 ~ 1.0，值越高表示要求越严格（越相似才会合并）。
    pub fn with_similarity_threshold(mut self, threshold: f32) -> Self {
        self.similarity_threshold = threshold.clamp(0.0, 1.0);
        self
    }

    /// 设置隐式反馈开关（质疑二·隐私）
    ///
    /// 启用时，系统通过用户行为（点击、复制、停留、重复查询等）推断相关性。
    /// 禁用时，仅依赖用户的显式反馈指令。
    /// 数据仅留在本地，不会上传到任何外部服务器。
    pub fn set_implicit_feedback_enabled(&self, enabled: bool) {
        self.user_feedback
            .read()
            .unwrap()
            .set_implicit_feedback_enabled(enabled);
    }

    /// 检查隐式反馈是否启用（质疑二·隐私）
    pub fn is_implicit_feedback_enabled(&self) -> bool {
        self.user_feedback
            .read()
            .unwrap()
            .is_implicit_feedback_enabled()
    }

    /// 设置图存储（用于自动建立冲突/演进/合成关系边）
    ///
    /// 启用后，写入冲突时会自动创建 Contradicts/Evolves 边，
    /// 递归合成时会自动创建 SynthesizesFrom 边。
    pub fn with_graph_store(self, graph_store: GraphMemoryStore) -> Self {
        *self.graph_store.write_recover() = Some(graph_store);
        self
    }

    /// 图存储的只读访问（v0.9.8：测试与诊断用）
    ///
    /// 生产路径不需要它——图由 `expand_associations` 内部写入。
    /// 暴露只读引用是为了让测试能**直接断言图的真实内容**，
    /// 而不是只断言返回值（返回值写图失败时仍可能正确，
    /// 只断言返回值会让"图化失效"静默通过）。
    pub fn graph_store_ref(&self) -> Option<GraphStoreReadGuard<'_>> {
        let guard = self.graph_store.read_recover();
        if guard.is_some() {
            Some(GraphStoreReadGuard(guard))
        } else {
            None
        }
    }

    /// 测试用：可变访问图存储，以便**直接写入特定类型的边**。
    ///
    /// **为什么必须可变访问**（与 `graph_store_ref` 同理由，2026-09-18 补）：
    /// 有些边类型**无法经生产路径构造**——例如 `Evolves` /
    /// `SynthesizesFrom` / `Contradicts` / `RelatedTo` 由图存储内生的
    /// 合成/冲突链路产出，而 `add_external_edge` 又（正确地）拒绝它们
    /// ⇒ 若不给测试直写图的口子，就无法验证"这些边不得冒充记录型关联"。
    ///
    /// **为什么只给测试**：生产代码**不应**绕过 `add_external_edge` 的白名单
    /// 直写图（那正是 S3 要防的）。故此处显式标注 `_for_test` 并仅由单测调用。
    #[cfg(test)]
    pub fn graph_store_mut_for_test(&mut self) -> Option<GraphStoreWriteGuard<'_>> {
        let guard = self.graph_store.write_recover();
        if guard.is_some() {
            Some(GraphStoreWriteGuard(guard))
        } else {
            None
        }
    }

    /// 若图存在**未落盘变更**则立即落盘一次（供关停路径/测试调用）。
    ///
    /// 读路径（`expand_associations`）产生的边走 deferred 通道，只有这里
    /// 或后台 flush 任务把它们写到磁盘。返回是否真的写了盘。
    pub fn flush_graph_if_dirty(&self) -> Result<bool, PersistenceError> {
        match self.graph_store.write_recover().as_mut() {
            Some(graph) => graph.flush_if_dirty(),
            None => Ok(false),
        }
    }

    /// 取一份**增量**图快照（脏标记已清），调用方在**锁外**追加日志。
    ///
    /// 后台 flush 任务用它把增量追加挪出全局存储锁；只有日志达到阈值时
    /// 才附带整图快照用于压实（具体理由见 `GraphMemoryStore::take_pending_snapshot`）。
    pub fn take_graph_snapshot(&self) -> Option<crate::graph_store::GraphPending> {
        self.graph_store
            .write()
            .unwrap()
            .as_mut()
            .and_then(|g| g.take_pending_snapshot())
    }

    /// 重新置图脏标记（后台 flush 写盘失败时补回）。
    pub fn mark_graph_dirty(&self) {
        if let Some(graph) = self.graph_store.write_recover().as_mut() {
            graph.mark_dirty();
        }
    }

    /// 写盘失败时把增量边放回图存储（配合 [`Self::take_graph_snapshot`]）。
    pub fn restore_graph_pending(&self, edges: Vec<crate::graph_store::MemoryEdge>) {
        if let Some(graph) = self.graph_store.write_recover().as_mut() {
            graph.restore_pending(edges);
        }
    }

    /// 写入一条**外部推导的**关系边（v0.9.8，承《记忆联想系统设计文档》§5.4）
    ///
    /// # 用途
    ///
    /// 道体联想服务（`temp/daoti_assoc`）由结构算子（互/错/综/变）产出候选关系，
    /// 经 HTTP 回传后由本方法落入图。这是 §5.4「候选命中 → 生成边」的写入端。
    ///
    /// # 与 `expand_associations` 内建写入的区别（不可混同）
    ///
    /// | | `expand_associations` 内建 | 本方法 |
    /// |---|---|---|
    /// | 边来源 | **记录层事实**（event_id/entities/source_ids） | **结构算子推导**（道体） |
    /// | 证据性质 | 记录必然成立 | 推导，可能不成立 |
    /// | rel_type | 7 类记录层关系 | 5 类逻辑关系（§5.3） |
    ///
    /// 两者写入同一张图，但 `rel_type` 不同 ⇒ 消费方可按类型区分证据强度。
    ///
    /// # 参数
    /// - `from_id` / `to_id`：两端记忆 ID。**必须都已存在于记忆库**，
    ///   否则边指向不存在的记忆（悬空边），消费时会查到空节点。
    /// - `rel_type`：§5.3 的关系名（大小写皆可，见 `EdgeType::from_relation_str`）
    /// - `weight`：置信度 0~1（超出会被 clamp）
    ///
    /// # 返回
    /// `Ok(true)` 表示新写入；`Ok(false)` 表示已存在（去重）或校验不通过被跳过。
    /// 校验不通过**不报错**——外部推导的候选本就允许被过滤（宁缺勿错）。
    pub fn add_external_edge(
        &self,
        from_id: &str,
        to_id: &str,
        rel_type: &str,
        weight: f32,
    ) -> Result<bool, PersistenceError> {
        // 解析关系类型：★走**外部白名单**（只接受 §5.3 五类逻辑关系）。
        //
        // 为什么不能用通用的 `from_relation_str`（2026-09-18 修 S3）：
        //   通用解析器接受**全部 12 类**，包括记录层的 `same_event`——
        //   那是"知情者断言"、证据最强（relation_priority=0、权重 1.0），
        //   且会经 expand_associations 进入 recall 并被渲染为"由记录推导、
        //   必然成立"。若外部可写，任意本机进程都能把两条真实记忆伪造成
        //   "同一次经历"，用户看到的是最高证据等级的**假事实**。
        //   本方法文档上方也明写"5 类逻辑关系"，故这是**实现向注释对齐**。
        let Some(etype) = EdgeType::from_external_rel_str(rel_type) else {
            return Ok(false);
        };
        // 自环无信息量
        if from_id == to_id {
            return Ok(false);
        }
        // ★两端必须都是**已知记忆**：防悬空边（图里出现指向不存在记忆的边，
        //   消费方按图取节点会得到空，用户看到"关联到空"）
        //
        // ★★ 2026-09-18 审查 G6 修复：不再用 `load_cached()` ★★
        //
        // ## 此前的问题
        //
        // 原实现 `let all = self.load_cached()?` 会**深拷贝整库**
        // （`MemoryStoreCache::snapshot()` 是 `Vec<Memory>::clone()`），
        // 然后再 `all.iter().any(...)` 线性查两个 ID。
        //
        // 而本端点的设计用途是**批量回传候选边**
        // （`max_out_per_seed × max_seeds` 可达 48 条），
        // 且调用方是逐条 HTTP 回传 ⇒ 每条边一次全库克隆 = **O(N×M)**。
        // 在真实库（4500+ 条）上会放大成明显的内存抖动与锁持有时间。
        //
        // ## 修法：用只查存在性的 `has_memory_id`（无克隆）
        //
        // 语义完全等价（都只判断 ID 是否存在），但不复制任何 `Memory`。
        // 实现见 `MemoryStoreCache::contains_id`（直接遍历缓存借用，不取副本）。
        // ★返回 `Result`：持久层不可读时**照旧向上报错**（不降级成 false——
        //   那会把"磁盘故障"伪装成"该边被规则拒绝"，两者处置完全不同）。
        if !self.has_memory_id(from_id)? || !self.has_memory_id(to_id)? {
            return Ok(false);
        }
        let Some(ref mut graph) = *self.graph_store.write_recover() else {
            return Ok(false); // 未启用图存储：静默跳过（图是增强能力）
        };
        let before = graph.edge_count();
        graph.add_edges_batch(&[(
            from_id.to_string(),
            to_id.to_string(),
            etype,
            weight.clamp(0.0, 1.0),
        )])?;
        Ok(graph.edge_count() > before)
    }

    /// 从图存储**直读**关系边（v0.9.8，补文档 §6 #4 的读通路）
    ///
    /// # 为什么需要它（实测缺口，2026-09-17）
    ///
    /// `graph_store` 此前**只有写入方、没有读出口**：
    ///   · `/memories/association-graph` → 走 `associations_in`（内存记录层推导），
    ///     **完全不读 `graph_store`**
    ///   · `/memories/associations` → 同上
    /// ⇒ `add_external_edge` 写进去的 §5.3 逻辑关系边**无人能读出**。
    /// 实测证据：写入 `coordinate` 边后，`graph_edges.json` 里确有此边，
    /// 但 `association-graph` 的返回中看不到它（见 `temp/daoti_assoc/probe_read_gap.py`）。
    /// 本方法即补这个读出口，使 §5.4「候选命中 → 生成边 → 可检索」闭环成立。
    ///
    /// # 与 `association_graph` 的分工（互补，非替代）
    ///
    /// | | `association_graph` | 本方法 |
    /// |---|---|---|
    /// | 读什么 | 记录层**当场推导**（event_id/entities/source_ids） | 图里**已落盘**的边 |
    /// | 含 2 跳路径合成 | 是（带 `why` 可读路径） | 否（只走真实边，每跳有据） |
    /// | 含 §5.3 逻辑关系 | 否 | **是** |
    ///
    /// 两者回答不同问题："为什么这两条相关"（前者）vs "图里有哪些已确立的关系"（后者）。
    ///
    /// # 参数
    /// - `memory_id`：起点。**必须已存在**，否则返回空（不构造悬空边）。
    /// - `rel_type`：按关系名过滤（大小写皆可，走 `EdgeType::from_relation_str`）；
    ///   `None` = 不过滤。**未知类型返回空**（不兜底为"全部"——
    ///   调用方打错字时若拿到全部边，会误以为过滤生效）。
    /// - `hops`：最大跳数，**上限 3**（承 §6 #4 契约）。传 0 按 1 处理。
    ///
    /// # 返回值
    /// 按 `weight` 降序排列（同权按 `hops` 升序）。多跳边的 `weight` 已按
    /// `γ^hop` 衰减（γ=0.7，承 §4.5），故跨跳比较权重是有意义的。
    ///
    /// # 可见性
    /// 边**两端都必须是当前可见的记忆**才返回——否则图里会漏出
    /// 用户无权看到的记忆 ID（隐私红线，与 `associations_in` 的 `visible`
    /// 过滤同等严重）。任一端不可见 ⇒ 整条边不返回。
    pub fn query_stored_edges(
        &self,
        memory_id: &str,
        rel_type: Option<&str>,
        hops: usize,
        privacy: &Option<(PrivacyLevel, Option<String>, Option<String>)>,
    ) -> Result<Vec<StoredEdge>, PersistenceError> {
        // §6 #4 契约：hops ≤ 3。0 视为 1（"至少一跳"才有意义）
        let max_hops = hops.clamp(1, 3);
        let all = self.load_cached()?;
        let Some(root) = all.iter().find(|m| m.id == memory_id) else {
            return Ok(Vec::new()); // 根不存在：无图可言
        };
        // ★可见性判定必须与检索路径**同口径**（2026-09-18 审查 G1 修复）
        //
        // ## 此前的问题
        //
        // 本函数只调 `is_visible`（**仅隐私三级**），**不查 `is_expired`**。
        // 而 `Memory::is_expired` 的 TTL 语义是"过期即应消失"——
        // recall / list / stats 都已把它排除，本端点却仍能读出其 ID、
        // 关系、权重与创建时间 ⇒ **同一份数据两种可见性口径**。
        //
        // 而本函数自己的文档还写着"边**两端都必须是当前可见的记忆**才算
        // 可见"——实现与文档不一致（同 S7 的一类问题）。
        //
        // ## 为什么抽成闭包（而非两处各写一遍）
        //
        // 下面是"根 + 每个对端"两处判定。若各写一遍，将来加过滤项
        // （如新增某种可见性维度）会漏改其一 —— 承「同一套规则复用谓词，
        // 不另写一份」的既有纪律（`expand_associations` 的 `visible` 闭包
        // 就是这么写的）。
        let visible = |m: &Memory| -> bool {
            if m.is_expired() {
                return false;
            }
            is_visible(m, privacy)
        };
        if !visible(root) {
            return Ok(Vec::new());
        }
        let by_id: std::collections::HashMap<&str, &Memory> =
            all.iter().map(|m| (m.id.as_str(), m.as_ref())).collect();
        let graph_guard = self.graph_store.read_recover();
        let Some(graph) = graph_guard.as_ref() else {
            return Ok(Vec::new()); // 未启用图存储：降态为空（图是增强能力）
        };

        // 过滤函数：None = 不过滤；Some(未知名) = 空（不回退为"全部"）
        let want: Option<EdgeType> = match rel_type {
            None => None,
            Some(s) => match EdgeType::from_relation_str(s) {
                Some(t) => Some(t),
                // 类型名无法识别 ⇒ 直接空结果，避免"打错字却拿到全部边"
                None => return Ok(Vec::new()),
            },
        };

        // ---- BFS（沿无向邻接遍历，但保留每条边的原始方向）----
        //
        // 邻接表按**无向**建：`query_edges` 的语义是"与此记忆相关的边"，
        // 方向不参与"能不能走到"。边的原始方向在产出时由 `edge.source_id`
        // 还原（见下），故遍历无向不会丢失方向信息。
        let mut adj: std::collections::HashMap<&str, Vec<&MemoryEdge>> =
            std::collections::HashMap::new();
        for e in graph.all_edges() {
            adj.entry(e.source_id.as_str()).or_default().push(e);
            adj.entry(e.target_id.as_str()).or_default().push(e);
        }

        let mut out: Vec<StoredEdge> = Vec::new();
        let mut seen_edges: std::collections::HashSet<&str> = std::collections::HashSet::new();
        // 已访问节点：防止在多跳里绕回，也避免同一节点被两条路径重复展开
        let mut visited: std::collections::HashSet<&str> = std::collections::HashSet::new();
        visited.insert(root.id.as_str());
        // 本层待展开：(节点ID, 迄今为止的路径)
        let mut frontier: Vec<(String, Vec<String>)> =
            vec![(root.id.clone(), vec![root.id.clone()])];

        // §4.5 多跳衰减系数 γ = 0.7
        const GAMMA: f32 = 0.7;

        for hop in 1..=max_hops {
            if frontier.is_empty() {
                break;
            }
            let mut next: Vec<(String, Vec<String>)> = Vec::new();
            for (cur_id, path) in &frontier {
                let Some(edges) = adj.get(cur_id.as_str()) else {
                    continue;
                };
                for e in edges.iter() {
                    // 同一条边在一轮里只产出一次（避免 A→B 与 B→A 重复）
                    if !seen_edges.insert(e.id.as_str()) {
                        continue;
                    }
                    let Some(other) = by_id.get(if e.source_id == *cur_id {
                        e.target_id.as_str()
                    } else {
                        e.source_id.as_str()
                    }) else {
                        continue; // 悬空边（对端记忆已删除）：跳过
                    };
                    // ★可见性：任一端不可见 ⇒ 整条边不返回（隐私红线）
                    //   与根同一套规则（含 is_expired，见上方闭包说明）
                    if !visible(other) {
                        continue;
                    }
                    let etype_str = e.edge_type.as_str();
                    // ★过滤只作用于**输出**，不阻断遍历：
                    //   `query(node, rel_type=coordinate, hops=2)` 的语义是
                    //   "两跳内可达的 coordinate 边"，而非"只经由 coordinate 边走"。
                    //   若在此 `continue`，长跳的匹配边会因中间边类型不符而不可达。
                    // 注：此处用 `map_or` 而非 `is_none_or`（Rust 1.82+），
                    // 项目 MSRV 为 1.80（与 memory_store.rs 内既有注释同纪律）。
                    let matched = want.as_ref().map_or(true, |t| e.edge_type == *t);
                    let mut p = path.clone();
                    p.push(other.id.clone());
                    if matched {
                        out.push(StoredEdge {
                            // 原始方向取自落盘边，与遍历方向无关
                            from: e.source_id.clone(),
                            to: e.target_id.clone(),
                            relation: etype_str.to_string(),
                            weight: e.weight * GAMMA.powi(hop as i32 - 1),
                            symmetric: e.edge_type.is_symmetric(),
                            hops: hop,
                            path: p,
                            created_at: e.created_at.clone(),
                        });
                    }
                    if visited.insert(other.id.as_str()) {
                        let mut np = path.clone();
                        np.push(other.id.clone());
                        next.push((other.id.clone(), np));
                    }
                }
            }
            frontier = next;
        }

        // 权重降序；同权按跳数升序（近的更可信）
        out.sort_by(|a, b| {
            b.weight
                .partial_cmp(&a.weight)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.hops.cmp(&b.hops))
        });
        Ok(out)
    }

    /// 计算 Jaccard 词集相似度
    ///
    /// 对于中文文本（无空格分词），使用字符级 bigram 比较。
    /// 对于英文文本，使用空格分词比较。
    fn compute_jaccard(&self, a: &str, b: &str) -> f32 {
        self.synthesis_engine.read_recover().compute_jaccard(a, b)
    }

    fn content_bigrams(content: &str) -> std::collections::HashSet<String> {
        crate::memory_store_cache::MemoryStoreCache::content_bigrams(content)
    }

    /// 域候选索引的 term 提取：与评分侧 `tokenize_query` 保持一致。
    ///
    /// v8 检索质量修复：原先"含任一 CJK 即整体 bigram 切分"会把混合文本中的
    /// 英文标识符切碎（try_read → 2 字符碎片），导致索引 term 与评分 token
    /// 分叉、候选剪枝漏召回正确记忆。现直接复用 `tokenize_query`（混合语言下
    /// 保留英文/数字整词 + 中文 bigram），保证候选索引与 TF-IDF 评分口径统一。
    fn content_index_terms(content: &str) -> std::collections::HashSet<String> {
        crate::memory_store_cache::MemoryStoreCache::content_index_terms(content)
    }

    /// 域候选索引开关：默认启用 NOLANG（项目优先、无语言剪枝），
    /// 对应决策记忆 914a95dd（§5.11 方向 a 线上 A/B 验收通过后默认启用）。
    fn domain_index_enabled() -> bool {
        crate::memory_store_cache::MemoryStoreCache::domain_index_enabled()
    }

    /// NOLANG 子模式：默认启用；仅当显式设置 LRC_DOMAIN_CANDIDATE_INDEX
    /// 而未设置 LRC_DOMAIN_CANDIDATE_INDEX_NOLANG 时，退回带语言剪枝的
    /// 普通 domain 模式（历史兼容语义）。
    fn domain_index_nolang_enabled() -> bool {
        crate::memory_store_cache::MemoryStoreCache::domain_index_nolang_enabled()
    }

    /// 判断"索引无候选 ⇒ Jaccard 必低于阈值"是否成立（用于安全跳过全库回退扫描）。
    ///
    /// ## 为什么需要
    ///
    /// `build_candidates` 在索引无命中时会回退到**全库扫描**（防御索引不完整）。
    /// 但"全新记忆"（内容与库内无任何词面重合）恰恰是最常见的写入场景，
    /// 每次都全库扫描 ⇒ 7048 条库单次 ~16ms，这正是 analyze 的主要成本。
    ///
    /// ## 判据（可证明，不是启发式）
    ///
    /// 索引 term 与 Jaccard 口径的关系：
    /// - **非 CJK**：Jaccard 用空格词集，索引 term 是同一批词去首尾标点 ⇒
    ///   共享任一词必然共享索引 term ⇒ 恒安全。
    /// - **含 CJK**：Jaccard 用**全部相邻字符 bigram**（含标点/空格跨越），
    ///   而索引只收 **CJK 连续段内**的 bigram。二者差集 = 至少含一个非 CJK 字符的
    ///   相邻对（"不安全对"）。
    ///
    /// 若某记忆与查询的 Jaccard ≥ t，则交集 ≥ t × 并集 ≥ t × 查询 bigram 总数。
    /// 若它只共享"不安全对"，交集 ≤ 不安全对总数 ⇒ 只要
    /// `不安全对 / 查询 bigram 总数 < t`，就不可能仅靠不安全对达标
    /// ⇒ 必然共享至少一个 CJK-CJK bigram ⇒ 必然共享索引 term ⇒ 候选集不可能为空。
    ///
    /// 因此该比值 < 阈值时，空候选可以安全地判定为"无相似"，无需全库回退。
    fn index_terms_cover_jaccard(content: &str, threshold: f32) -> bool {
        let lower = content.to_lowercase();
        let is_cjk = |c: char| {
            let cp = c as u32;
            (0x4E00..=0x9FFF).contains(&cp)
                || (0x3400..=0x4DBF).contains(&cp)
                || (0xF900..=0xFAFF).contains(&cp)
        };
        if !lower.chars().any(is_cjk) {
            return true;
        }
        let chars: Vec<char> = lower.chars().collect();
        if chars.len() < 2 {
            return true;
        }
        let total = chars.len() - 1;
        let unsafe_pairs = chars
            .windows(2)
            .filter(|w| !(is_cjk(w[0]) && is_cjk(w[1])))
            .count();
        (unsafe_pairs as f32) / (total as f32) < threshold
    }

    /// 查询文本的 **Jaccard token 数**（与 `JaccardTerms` 的口径一致）
    ///
    /// 含 CJK ⇒ 全部相邻字符 bigram（`chars-1`）；否则 ⇒ 空格词数。
    /// 用于 hub term 过滤的无损判据（见 [`Self::hub_filter_is_lossless`]）。
    fn jaccard_token_count(content: &str) -> usize {
        let lower = content.to_lowercase();
        let has_cjk = lower.chars().any(|c| {
            let cp = c as u32;
            (0x4E00..=0x9FFF).contains(&cp)
        });
        if has_cjk {
            lower.chars().count().saturating_sub(1)
        } else {
            lower.split_whitespace().count()
        }
    }

    /// 该索引 term 是否同时是 Jaccard token（仅 CJK bigram 满足）
    fn is_cjk_bigram(term: &str) -> bool {
        let mut chars = term.chars();
        match (chars.next(), chars.next(), chars.next()) {
            (Some(a), Some(b), None) => {
                let is_cjk = |c: char| {
                    let cp = c as u32;
                    (0x4E00..=0x9FFF).contains(&cp)
                        || (0x3400..=0x4DBF).contains(&cp)
                        || (0xF900..=0xFAFF).contains(&cp)
                };
                is_cjk(a) && is_cjk(b)
            }
            _ => false,
        }
    }

    /// hub term 过滤是否**可证明无损**
    ///
    /// 设查询的 Jaccard token 集为 A（|A| = n），其中 hub token 数为 h。
    /// 若某记忆 B 与 A 的 Jaccard ≥ t，则 `|A∩B| ≥ t·|A∪B| ≥ t·n`。
    /// 若 B 只共享 hub token，则 `|A∩B| ≤ h` ⇒ 只要 `h < t·n`，
    /// B 必然共享至少一个**非 hub** token ⇒ 排除 hub term 不会漏掉 B。
    fn hub_filter_is_lossless(hub_count: usize, jaccard_tokens: usize, threshold: f32) -> bool {
        (hub_count as f32) < threshold * (jaccard_tokens as f32)
    }

    fn add_memory_to_index(&self, memory: &Memory) {
        self.cache.add_to_index(memory);
    }

    fn remove_memory_from_index(&self, memory: &Memory) {
        self.cache.remove_from_index(memory);
    }

    fn replace_memory_in_index(&self, old: &Memory, new: &Memory) {
        self.cache.replace_in_index(old, new);
    }

    fn verify_candidate_equivalence(
        &self,
        all: &[Arc<Memory>],
        candidate_positions: &[usize],
        content: &str,
    ) -> (usize, usize) {
        let exact_matches = all
            .iter()
            .filter(|memory| {
                self.compute_jaccard(content, &memory.content) >= self.similarity_threshold
            })
            .map(|memory| memory.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        let candidate_ids = candidate_positions
            .iter()
            .map(|position| all[*position].id.as_str())
            .collect::<std::collections::HashSet<_>>();
        let indexed_exact_matches = candidate_positions
            .iter()
            .filter(|position| {
                self.compute_jaccard(content, &all[**position].content) >= self.similarity_threshold
            })
            .map(|position| all[*position].id.as_str())
            .collect::<std::collections::HashSet<_>>();
        let missing = exact_matches.difference(&indexed_exact_matches).count();
        let extra = candidate_ids.difference(&exact_matches).count();
        (missing, extra)
    }

    fn rebuild_bigram_index(&self, all: &[Arc<Memory>]) {
        // ★ 2026-11-05：改用"仅脏时重建"（锁内二次检查）。
        //   调用方在锁外判断 `index_is_dirty()`，并发写者会同时进入本函数排队；
        //   若在此无条件重建，16 并发纯写会重复全量重建 16 次（实测 0.8s→15.2s）。
        self.cache.rebuild_index_if_dirty(all);
    }

    /// S6：按倒排索引计算快路的**评分候选槽位**（`None` = 不裁剪，回退全量扫描）
    ///
    /// 调用方（`recall_with_cancel`）只在返回 `Some` 时把全文扫描收缩到这些槽位；
    /// 返回 `None` 的一切情形都必须保持"与改造前逐字节一致"。
    ///
    /// 裁剪条件（缺一不可）：
    /// 1. 开关 `LRC_FAST_CANDIDATE_INDEX=1` 打开；
    /// 2. 域候选索引开启（否则索引 term 口径与打分不同源，英文/混合文本会漏召回）；
    /// 3. 索引干净 —— **读路径不重建**：重建是 O(N) 分词且持锁，冷启动/合成后
    ///    一次可达数秒，会把已修复的读超时风险重新引回来；
    /// 4. **原查询**词 ≥2 个，且每个参与统计的词都满足 [`is_index_safe_term`]；
    ///    （单 token 查询存在"整句子串命中但词边界不命中"：查询 `cat`、正文
    ///    `category` 得 +0.4，而索引里没有 `cat` 这个 term ⇒ 会被错误裁掉）
    /// 5. 命中槽位数 ≥ `top_k` —— 否则结果需要靠零命中的元数据分填充。
    fn fast_candidate_slots(
        &self,
        candidates: &[&Memory],
        count_words: &[&str],
        query_token_count: usize,
        top_k: usize,
    ) -> Option<Vec<usize>> {
        if !fast_candidate_index_enabled()
            || !Self::domain_index_enabled()
            || self.cache.index_is_dirty()
            || query_token_count < 2
            || count_words.len() < 2
            || !count_words.iter().all(|w| is_index_safe_term(w))
        {
            return None;
        }
        let slot_by_id: std::collections::HashMap<&str, usize> = candidates
            .iter()
            .enumerate()
            .map(|(slot, memory)| (memory.id.as_str(), slot))
            .collect();
        let mut keep_slots: std::collections::HashSet<usize> = std::collections::HashSet::new();
        {
            let index = self.cache.borrow_index();
            for word in count_words {
                if let Some(ids) = index.get(*word) {
                    for id in ids {
                        if let Some(slot) = slot_by_id.get(id.as_str()) {
                            keep_slots.insert(*slot);
                        }
                    }
                }
            }
        }
        if keep_slots.len() < top_k.max(1) {
            return None;
        }
        // 排序：让候选顺序与 HashMap 遍历顺序无关，保证同分并列时的输出可复现。
        let mut slots: Vec<usize> = keep_slots.into_iter().collect();
        slots.sort_unstable();
        Some(slots)
    }

    /// 查找与给定内容高度相似的已有记忆。
    pub fn find_similar(&self, content: &str) -> Result<Option<Memory>, PersistenceError> {
        self.find_similar_scoped_with_privacy(content, None, &None)
    }

    /// 按项目和语言域优先查找相似记忆，未命中时受控扩大候选范围。
    /// 仅测试使用（生产路径经 [Self::find_similar_scoped_with_privacy]）。
    #[cfg(test)]
    fn find_similar_scoped(
        &self,
        content: &str,
        scope: Option<&Memory>,
    ) -> Result<Option<Memory>, PersistenceError> {
        self.find_similar_scoped_with_privacy(content, scope, &None)
    }

    /// 按项目和语言域优先查找相似记忆（带隐私可见性过滤）。
    ///
    /// 2026-09-01 隐私隔离修复：评估循环中对每个候选调用 `is_visible`
    /// 过滤——只有对调用方隐私上下文可见的记忆才参与相似合并，避免
    /// `remember` 把其他 session/user 的私有记忆误合并进当前上下文。
    fn find_similar_scoped_with_privacy(
        &self,
        content: &str,
        scope: Option<&Memory>,
        privacy_context: &Option<(PrivacyLevel, Option<String>, Option<String>)>,
    ) -> Result<Option<Memory>, PersistenceError> {
        let all = self.load_cached()?;
        Ok(self.find_similar_in_snapshot(
            &all,
            content,
            scope,
            privacy_context,
            self.similarity_threshold,
        ))
    }

    /// 在**给定快照**上做相似检查（不触发 `load_cached` 的指纹重载）。
    ///
    /// ★ 2026-11-05（读并发改造）：`commit_remember` 的乐观并发分支必须用本函数。
    ///
    /// **为什么**：该分支在 `save_memory` **之后**执行，此时磁盘指纹已变、而 cache 的
    /// `source_fingerprint` 尚未更新 ⇒ `load_cached()` 会判定 `needs_reload` 并
    /// **整库重解析 25MB JSON**。16 并发写下几乎每次 commit 都进入该分支，
    /// 实测 `commit` P50 从 19.8ms 暴增到 650ms、P99 达 90s。
    /// 写路径已持外层写锁，`cache.snapshot()` 就是最新一致视图，无需重载。
    fn find_similar_in_snapshot(
        &self,
        all: &[Arc<Memory>],
        content: &str,
        scope: Option<&Memory>,
        privacy_context: &Option<(PrivacyLevel, Option<String>, Option<String>)>,
        threshold: f32,
    ) -> Option<Memory> {
        // P3：查询侧集合只算一次（全库扫描时不再重复 lowercase + 建集合）
        let query_jaccard_terms = JaccardTerms::new(content);
        let candidates = self.build_candidates(all, content, scope);
        // P3 / M.T.R. 传输层：全库扫描时按"查询桶 → 相邻桶 → 其余桶"路由。
        // 只改变**扫描顺序**，不改变候选集合（仍覆盖全部候选）⇒ 召回不变。
        let buckets = if candidates.use_bucket_routing() {
            Some(self.cache.bagua_buckets())
        } else {
            None
        };
        let query_bagua = buckets
            .as_ref()
            .map(|_| mirror_project(&self.luoshu_encoder.encode_text(content)).best_index % 8);
        let cached_terms = self.cache.jaccard_terms_snapshot();
        scan_candidates(
            all,
            &candidates,
            &query_jaccard_terms,
            threshold,
            privacy_context,
            buckets.as_deref(),
            query_bagua,
            scope.and_then(|memory| memory.project.as_deref()),
            Some(&cached_terms),
        )
    }

    /// 构建相似检查的候选集合（P3 分层锁：**锁内**执行，只查索引，不做 Jaccard）
    fn build_candidates(
        &self,
        all: &[Arc<Memory>],
        content: &str,
        scope: Option<&Memory>,
    ) -> CandidateSet {
        let candidate_start = std::time::Instant::now();
        let use_index = std::env::var_os("LRC_BIGRAM_CANDIDATE_INDEX").is_some();
        let use_rare_index = std::env::var_os("LRC_RARE_BIGRAM_CANDIDATE_INDEX").is_some();
        let use_domain_index = Self::domain_index_enabled();
        let use_domain_index_nolang = Self::domain_index_nolang_enabled();
        let index_mode = if use_domain_index && use_domain_index_nolang {
            "domain-nolang"
        } else if use_domain_index {
            "domain"
        } else if use_rare_index {
            "rare"
        } else if use_index {
            "all"
        } else {
            "off"
        };
        let mut primary_candidates = Vec::new();
        let mut same_language_candidates = Vec::new();
        let fallback_candidates: Vec<usize> = (0..all.len()).collect();
        let mut candidate_positions = Vec::new();
        let mut indexed_position_count = 0usize;
        let mut fallback_triggered = false;
        let mut same_project_count = 0usize;
        // hub term 过滤是否已按无损判据生效（生效时空候选可证明"无相似"）
        let mut hub_filter_applied = false;

        let content_is_cjk = content.chars().any(|c| {
            let code = c as u32;
            (0x4E00..=0x9FFF).contains(&code)
        });
        // ★ 2026-11-05：域候选索引开启时**不再要求 `scope.is_some()`**。
        //   修前 `find_similar(content)`（无 scope）会退化为全库扫描——
        //   实测 7048 条库单次 ~16ms，且这是 `commit_remember` 乐观并发分支
        //   与外部 API 的公共路径。索引 term 是 Jaccard 口径的超集
        //   （见 `index_terms_for_memory` 的 `recall_reachable_terms` 补齐），
        //   最终仍由 Jaccard 判定 ⇒ 候选集只增不减，合并决策不变。
        let index_enabled = use_index || use_rare_index || use_domain_index;
        let query_terms = if use_domain_index {
            Self::content_index_terms(content)
        } else {
            Self::content_bigrams(content)
        };
        if index_enabled && (!query_terms.is_empty()) && (content_is_cjk || use_domain_index) {
            if self.cache.index_is_dirty() {
                self.rebuild_bigram_index(all);
            }
            let index = self.cache.borrow_index();
            // ★ 2026-11-05：hub term 过滤（可证明无损，见 `hub_filter_is_lossless`）。
            //   没有它，查询里只要有一个"几乎每条记忆都有"的高频词，
            //   候选集就等于全库，索引完全失去剪枝能力。
            let hub_limit = ((all.len() as f32) * HUB_TERM_DF_RATIO) as usize;
            let jaccard_tokens = Self::jaccard_token_count(content);
            let mut hub_count = 0usize;
            let mut non_hub_terms: Vec<&str> = Vec::new();
            for term in &query_terms {
                let size = index.get(term).map_or(0, std::collections::HashSet::len);
                let is_hub = size >= HUB_TERM_MIN_DF && size > hub_limit;
                if is_hub {
                    // 只有"同时是 Jaccard token"的 hub term 才计入 h（判据口径）
                    if !content_is_cjk || Self::is_cjk_bigram(term) {
                        hub_count += 1;
                    }
                } else {
                    non_hub_terms.push(term.as_str());
                }
            }
            // 仅域候选索引路径适用：其 term 口径与 Jaccard 同源（`tokenize_query`）。
            // 实验性的 bigram/rare 模式 term 口径不同，不套用本判据。
            hub_filter_applied = use_domain_index
                && !use_rare_index
                && Self::hub_filter_is_lossless(
                    hub_count,
                    jaccard_tokens,
                    self.similarity_threshold,
                );
            let selected_bigrams = if use_rare_index && content_is_cjk {
                let mut ranked = query_terms
                    .iter()
                    .map(|bigram| {
                        (
                            bigram,
                            index.get(bigram).map_or(0, std::collections::HashSet::len),
                        )
                    })
                    .collect::<Vec<_>>();
                ranked.sort_unstable_by_key(|(_, frequency)| *frequency);
                ranked
                    .into_iter()
                    .take(4)
                    .map(|(bigram, _)| bigram.as_str())
                    .collect::<Vec<_>>()
            } else if hub_filter_applied {
                non_hub_terms
            } else {
                query_terms.iter().map(String::as_str).collect()
            };
            let mut candidate_ids = std::collections::HashSet::new();
            for bigram in selected_bigrams {
                if let Some(found) = index.get(bigram) {
                    candidate_ids.extend(found.iter().cloned());
                }
            }
            // ★ 2026-11-05：ID → position 映射由缓存增量维护，不再每次查询 O(N) 重建。
            //   缓存与快照严格对齐（store/append_new/upsert 同步更新），
            //   删除走 mark_dirty_preserving_index ⇒ 下次读整库重载并重建。
            let positions_by_id = self.cache.id_positions_snapshot();
            let positions = candidate_ids
                .iter()
                .filter_map(|id| positions_by_id.get(id.as_str()).copied())
                .collect::<std::collections::HashSet<_>>();
            indexed_position_count = positions.len();
            let scope_is_cjk = scope
                .map(|memory| {
                    memory.content.chars().any(|c| {
                        let code = c as u32;
                        (0x4E00..=0x9FFF).contains(&code)
                    })
                })
                .unwrap_or(content_is_cjk);
            let scope_project = scope.and_then(|memory| memory.project.as_deref());
            let same_project = |memory: &Memory| memory.project.as_deref() == scope_project;
            for position in positions {
                // ★ 防御（审查 P2-2）：快照与 `id_positions` 非原子发布，
                //   并发重载时旧 position 可能越界 ⇒ 用 `get` 跳过而非 panic。
                let Some(memory) = all.get(position) else {
                    continue;
                };
                if use_domain_index && same_project(memory) {
                    // 项目优先桶：同项目即入（NOLANG 模式不按语言剪枝，
                    // 普通 domain 模式仍要求语言一致，见下方同语言并入条件）。
                    primary_candidates.push(position);
                } else if !use_domain_index || use_domain_index_nolang || {
                    let memory_is_cjk = memory.content.chars().any(|c| {
                        let code = c as u32;
                        (0x4E00..=0x9FFF).contains(&code)
                    });
                    memory_is_cjk == scope_is_cjk
                } {
                    same_language_candidates.push(position);
                }
            }
            primary_candidates.sort_unstable();
            same_language_candidates.sort_unstable();
            same_project_count = primary_candidates.len();
            candidate_positions.extend(&primary_candidates);
            candidate_positions.extend(&same_language_candidates);
            candidate_positions.sort_unstable();
            candidate_positions.dedup();
        }
        if !index_enabled {
            candidate_positions = fallback_candidates.clone();
        } else if candidate_positions.is_empty() {
            // ★ 2026-11-05：索引干净且"无候选 ⇒ 无相似"可证明时，不再回退全库扫描。
            //   两条独立依据：
            //   ① hub 过滤已按无损判据生效 ⇒ 任何达标记忆必共享非 hub term；
            //   ② 查询的 Jaccard 口径被索引覆盖（见 `index_terms_cover_jaccard`）。
            let provably_no_match = hub_filter_applied
                || Self::index_terms_cover_jaccard(content, self.similarity_threshold);
            if !provably_no_match {
                fallback_triggered = true;
                candidate_positions = fallback_candidates.clone();
            }
        }

        if std::env::var_os("LRC_CANDIDATE_INDEX_VERIFY").is_some() && index_enabled {
            let (missing, extra) =
                self.verify_candidate_equivalence(all, &candidate_positions, content);
            eprintln!(
                "[LRC_VERIFY] index_mode={} candidates={} missing_exact_matches={} extra_candidates={}",
                index_mode,
                candidate_positions.len(),
                missing,
                extra
            );
        }

        CandidateSet {
            positions: candidate_positions,
            index_enabled,
            fallback_triggered,
            indexed_position_count,
            primary_candidate_count: primary_candidates.len(),
            same_language_count: same_language_candidates.len(),
            fallback_candidate_count: if fallback_triggered {
                fallback_candidates.len()
            } else {
                0
            },
            same_project_count,
            index_mode,
            content_is_cjk,
            candidate_build_ms: candidate_start.elapsed().as_secs_f64() * 1000.0,
        }
    }

    /// 合成快照（三阶段锁解耦·Phase 1）：持锁下快速读取全量记忆 + 配置
    ///
    /// 仅做磁盘读取，不执行 CPU 密集的聚类计算，锁持有时间极短。
    ///
    /// ## ★ v0.9.13：合成禁用时**不再全量读库 + 全库平方聚类**（AML 写入路径修复）
    ///
    /// **实测依据**（受控探针，2026-10-13，直连 LRC、固定库规模只改单次条数）：
    /// 单次 Add 耗时随 **`本次条数 × 库内条数`** 增长 —— 固定库规模下 10/50/100 条
    /// ⇒ 每次 2.09 / 14.01 / 22.40 s（**每条摊薄恒定 ≈200ms**）；库越大越慢。
    ///
    /// **根因**：本方法（每次调用 `load_all_memories()` **全量读库**）+ 紧随其后的
    /// `plan_luoshu*` **对全库做 O(n²) 聚类**，而 `/v1/memories/consolidate` **每次 Add 都跑一遍**。
    /// 而 `--disable-synthesis` 只把 `synthesis_min_cluster` 置为 `usize::MAX`
    /// （见 `bin/server.rs`），**只阻止摘要写回，并不跳过这段计算** ⇒ 计算全白做却照付代价。
    ///
    /// **后果**：6285 条（Full 量级）时单次 Add 数十秒 ⇒ 30s 外层超时先丢弃 future、
    /// 阻塞线程仍跑完并持锁 ⇒ 后续请求 2s 取锁失败 ⇒ **503 级联**（与 `DEPLOY` 附录 D
    /// 及本文件既有记载的"一轮占锁 24~66 秒"一致）。
    ///
    /// **修复**：合成已禁用时返回**空快照** ⇒ 后续 `plan_luoshu*` 对空列表为 O(1)、
    /// 产出空计划、`apply_synthesis_plan` 自然成为空操作 ⇒ **行为与"禁用合成"完全一致**，
    /// 只是不再白算。
    pub fn synthesis_snapshot(&self) -> Result<SynthesisSnapshot, PersistenceError> {
        let min_cluster = self
            .synthesis_min_cluster
            .load(std::sync::atomic::Ordering::Acquire);
        if min_cluster == usize::MAX {
            return Ok(SynthesisSnapshot {
                all: Vec::new(),
                config: SynthesisConfig {
                    min_cluster,
                    similarity: self.synthesis_similarity,
                },
                information_gain_threshold: self
                    .dao_regulator
                    .read()
                    .unwrap()
                    .information_gain_threshold,
            });
        }
        let all = self.persistence.load_all_memories()?;
        Ok(SynthesisSnapshot {
            all,
            config: SynthesisConfig {
                min_cluster,
                similarity: self.synthesis_similarity,
            },
            information_gain_threshold: self
                .dao_regulator
                .read()
                .unwrap()
                .information_gain_threshold,
        })
    }

    /// 采集**分区内**的合成快照（v0.9.11 修复：F1「摘要/长历史全局综合」恒为 0）。
    ///
    /// ## 为什么必须分区（实测依据）
    /// 原 [`Self::synthesis_snapshot`] 每次调用都**从磁盘全量读取整库**（AML 线上实测
    /// 6285 条 / 8.1 MB），随后 `plan_luoshu*` 对**全库**做 O(n²) 聚类。后果：
    ///   · 每次 Add 都要付出"全库读 + 全库平方聚类"的代价 ⇒ 线上曾出现"一轮占锁
    ///     **24~66 秒**"（DEPLOY 附录 D 记载）⇒ 前台取锁超时 ⇒ 大量 **503** ⇒ 数据丢失。
    ///     这正是线上长期 `--disable-synthesis` 把合成**整体关掉**的原因 —— 于是
    ///     依赖全局摘要的能力（F1）恒为 0。
    ///   · 更糟的是：跨 user 聚出来的簇会被 [`Self::apply_synthesis_plan`] 的
    ///     **可见性继承**判定为"跨域"而直接丢弃 ⇒ **白算一遍**。
    ///
    /// ⇒ 结论：合成**必须按分区进行**。一个 AML 用户约 65 条 ⇒ 平方聚类 ~4k 次比较，
    /// 可忽略不计，得以留在**同步**路径上（评测是"先 Add 完再立刻 Search"，
    /// 若只交给 300s 的后台周期，合成根本来不及产生 ⇒ F1 仍会是 0）。
    ///
    /// ## 参数为何显式传入
    /// `min_cluster` / `similarity` 由调用方给出，**不取 store 字段** —— 这样
    /// `--disable-synthesis`（它把 store 的 `synthesis_min_cluster` 置为 `usize::MAX`
    /// 以关掉"后台周期性全库合成"）**不会**误伤本路径。两条路径的开关因此彼此独立。
    pub fn synthesis_snapshot_scoped(
        &self,
        project: Option<&str>,
        user_id: Option<&str>,
        min_cluster: usize,
        similarity: f32,
    ) -> Result<SynthesisSnapshot, PersistenceError> {
        // ★ v0.9.13（建议二）：快照是共享 `Arc`；`SynthesisSnapshot` 需要持有
        //   整个生命周期并可能被过滤，故此处显式克隆成独立 `Vec`（与修前同价）。
        let mut all: Vec<Memory> = self
            .load_cached()?
            .iter()
            .map(|m| m.as_ref().clone())
            .collect();
        if project.is_some() || user_id.is_some() {
            all.retain(|m| {
                project
                    .map(|p| m.project.as_deref() == Some(p))
                    .unwrap_or(true)
                    && user_id
                        .map(|u| m.user_id.as_deref() == Some(u))
                        .unwrap_or(true)
            });
        }
        Ok(SynthesisSnapshot {
            all,
            config: SynthesisConfig {
                min_cluster,
                similarity,
            },
            information_gain_threshold: self
                .dao_regulator
                .read()
                .unwrap()
                .information_gain_threshold,
        })
    }

    /// 应用合成计划（三阶段锁解耦·Phase 3）：持锁下批量写回
    ///
    /// 将 Phase 2 无锁计算产出的 SynthesisPlan 写回：磁盘 + 图 + 日志 + 指标 + 审计。
    /// 返回实际写入的合成记忆数量。
    pub fn apply_synthesis_plan(&self, plan: SynthesisPlan) -> usize {
        if plan.batch.is_empty() {
            return 0;
        }
        // 写者互斥由外层 `RwLock` 写锁保证（`SharedStore` 层）。

        // ★v0.9.11 修复（**派生记忆可达性**）：合成产物必须继承来源的可见性归属。
        //
        // 缺陷：`synthesis_engine` 构造合成记忆时只继承 `project`，`privacy_level`
        // 落到默认 `User` 而 `user_id` 仍为 `None` ⇒ `is_visible` 对
        // `(Some(uid), None)` 判 **false** ⇒ 对**任何** user 都不可见。
        // 实测（真实数据）：**212/212** 条合成记忆全部不可见 —— 即"合成写进去等于消失"，
        // 依赖全局综合/摘要的能力恒为 0。
        //
        // 修法与 CR-04 **同一真源**：`privacy::inherit_privacy(来源)` 取"最严交集"。
        // **fail-closed 三态**（宁可放弃产物，也不产生越权可见的记忆）：
        //   · 有来源且可解析、归属唯一 → 回填三元组；
        //   · 有来源但跨可见性域 → 放弃该产物（跨 user 摘要本身即泄漏）；
        //   · 声明了来源却一条都解析不到（存储异常）→ 放弃该产物；
        //   · 未声明来源（异常数据）→ 不推断，保持原字段不动。
        let wanted: Vec<String> = plan
            .batch
            .iter()
            .flat_map(|m| m.source_ids.iter().cloned())
            .collect();
        let sources: std::collections::HashMap<String, Memory> = self
            .memories_by_ids(&wanted)
            .into_iter()
            .map(|m| (m.id.clone(), m))
            .collect();

        let mut batch: Vec<Memory> = Vec::with_capacity(plan.batch.len());
        let mut dropped_cross_scope = 0usize;
        let mut dropped_unresolved = 0usize;
        for mut synth in plan.batch {
            if synth.source_ids.is_empty() {
                batch.push(synth);
                continue;
            }
            let srcs: Vec<Memory> = synth
                .source_ids
                .iter()
                .filter_map(|id| sources.get(id).cloned())
                .collect();
            if srcs.is_empty() {
                dropped_unresolved += 1;
                continue;
            }
            // **匿名来源**：全部来源都无归属标识（默认 `User` 级但 `user_id` 为空）。
            // 这是本仓既有约定下的"无约束"（`remember` 的匿名分支同口径：
            // "无标识的匿名记忆保持既有行为"）⇒ **原样通过**，不推断、不丢弃。
            // 否则会在默认单用户配置下把合成整体禁用（那是既有的、可接受的语义：
            // 匿名合成记忆对无隐私上下文的查询（桌面端）依然全可见）。
            if srcs
                .iter()
                .all(|m| m.session_id.is_none() && m.user_id.is_none())
            {
                batch.push(synth);
                continue;
            }
            match crate::privacy::inherit_privacy(&srcs) {
                Some((level, session_id, user_id)) => {
                    synth.privacy_level = level;
                    synth.session_id = session_id;
                    synth.user_id = user_id;
                    batch.push(synth);
                }
                None => dropped_cross_scope += 1,
            }
        }
        if dropped_cross_scope > 0 {
            eprintln!(
                "[LRC·合成] 放弃 {dropped_cross_scope} 条跨可见性域的合成产物（来源分属不同 user/session，摘要本身即泄漏）"
            );
        }
        if dropped_unresolved > 0 {
            eprintln!(
                "[LRC·合成] 放弃 {dropped_unresolved} 条来源不可解析的合成产物（无法确定归属，拒写以免越权可见）"
            );
        }
        if batch.is_empty() {
            return 0;
        }
        let synthesized = batch.len();
        let kept_ids: std::collections::HashSet<&str> =
            batch.iter().map(|m| m.id.as_str()).collect();

        // 批量写入磁盘（单次序列化）
        if let Err(e) = self.persistence.save_memories(&batch) {
            eprintln!("[LRC·合成] 批量写入合成记忆失败: {}", e);
            // ═══ v0.10.4：写回失败必须**重新置位**待合成标记 ═══
            //
            // 本函数返回 `usize`，失败与"无产物"都返回 0，调用方无法区分
            // （`consolidation.rs` 把 `Ok(0)` 当成功 ⇒ `synthesis_completed = true`
            //   ⇒ 不再恢复本轮在周期开始时消费掉的增量标记）。
            // 于是这批"取走但没写成"的增量要等到**再下一次写入**才有机会重试。
            //
            // 在源头置位是幂等且安全的：本函数不清标记（消费权在调用方），
            // 只在"确实有产物但没写成"时把标记重新点亮，交由下一轮重试。
            self.synthesis_pending
                .store(true, std::sync::atomic::Ordering::Release);
            return 0;
        }

        // 图边（跳过已被放弃的合成产物，避免悬空边）
        for (synthesis_id, source_ids, confidence) in &plan.graph_edges {
            if !kept_ids.contains(synthesis_id.as_str()) {
                continue;
            }
            if let Some(ref mut graph) = *self.graph_store.write_recover() {
                for sid in source_ids {
                    let _ =
                        graph.add_edge(synthesis_id, sid, EdgeType::SynthesizesFrom, *confidence);
                }
            }
        }

        // 合成日志（同样只记实际落盘的条目）
        for entry in &plan.journal_entries {
            if !kept_ids.contains(entry.synthesis_id.as_str()) {
                continue;
            }
            self.synthesis_journal.read_recover().record_synthesis(
                entry.synthesis_id.clone(),
                &entry.trigger_source,
                &entry.bagua_category,
                entry.bagua_index,
                entry.source_ids.clone(),
                entry.confidence,
                entry.member_count,
            );
        }

        // 指标
        for _ in 0..synthesized {
            self.dao_metrics.record_composition();
        }

        // 审计（系统自主行为，需可回溯）
        self.record_audit(
            AuditEventType::SynthesisCreated,
            format!("合成创建 {} 条合成记忆", synthesized),
            "三阶段锁解耦：聚类计算在锁外执行，仅写回阶段持锁",
            batch.iter().map(|m| m.id.clone()).collect(),
        );

        // v0.5.4 写操作后标记缓存为脏
        self.invalidate_cache();
        // ★v0.10.4：本函数**不再**清除 `synthesis_pending`。
        //
        // 它只是 Phase 3 的写回原语（snapshot → 锁外计算 → 写回）。写回时刻
        // 已经晚于 snapshot，此期间用户可能又写入新记忆（`remember` 置 true）。
        // 若在写回末尾无条件置 false，这些"快照之后的新增"会被抹掉 ——
        // 与 v0.9.1 的旧缺陷同类，只是窗口从"整轮"缩到"Phase 2 计算期间"。
        //
        // 增量标记的消费权因此**上移到调用方**（谁拥有这一轮 cycle，谁负责消费）：
        //   · `luoshu_synthesize`（同步整轮 API）→ 自己消费；
        //   · `/v1/memories/consolidate`（用户显式触发）→ 自己消费；
        //   · `consolidation.rs` 后台流水线 → 周期开始时 `swap(false)` 消费，
        //     失败/取消时恢复（见该文件「增量标记的收尾」段落）。
        synthesized
    }

    /// 洛书驱动递归合成（M.T.R. RecursiveCompose 增强版）
    ///
    /// 与 Jaccard-based try_synthesize 不同，此方法使用洛书向量进行:
    /// 1. MirrorProject 分类 → 按八卦类别分组
    /// 2. RecursiveCompose 门控融合 → 每个类别内合成
    /// 3. 生成高置信度的 Synthesis 记忆
    ///
    /// 返回新生成的合成记忆数量。
    ///
    /// 三阶段锁解耦（v0.9.1）：此兼容接口内部已拆分为 snapshot → plan → apply，
    /// 真正的锁外计算由 consolidation / v1_api 的三阶段调用实现。
    ///
    /// ★v0.10.4：本函数是**完整一轮**周期（拥有 snapshot → apply 全过程），
    /// 故由它自己消费 `synthesis_pending`：开始时 `swap(false)` 取走、失败时恢复。
    /// 理由见 [`Self::apply_synthesis_plan`] 中「消费权上移」的说明。
    pub fn luoshu_synthesize(&self) -> Result<usize, PersistenceError> {
        let synthesize_start = std::time::Instant::now();

        // 本轮是否消费到增量标记（失败时必须恢复，否则这批新增永久丢失）
        let consumed = self
            .synthesis_pending
            .swap(false, std::sync::atomic::Ordering::AcqRel);

        // 同步引擎配置（确保 consolidation 等外部调用者设置的阈值生效）
        *self.synthesis_engine.write_recover() = SynthesisEngine::new(SynthesisConfig {
            min_cluster: self
                .synthesis_min_cluster
                .load(std::sync::atomic::Ordering::Acquire),
            similarity: self.synthesis_similarity,
        });

        // Phase 1：读快照
        let snapshot = match self.synthesis_snapshot() {
            Ok(s) => s,
            Err(e) => {
                // 快照失败 ⇒ 本轮未完成，恢复标记交由下次重试
                if consumed {
                    self.synthesis_pending
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                return Err(e);
            }
        };

        // Phase 2：纯计算（洛书优先，失败降级 Jaccard）
        let engine = SynthesisEngine::new(snapshot.config);
        let mut plan = engine.plan_luoshu(&snapshot.all, snapshot.information_gain_threshold);
        let engine_kind = if plan.synthesized > 0 {
            "luoshu"
        } else {
            plan = engine.plan_jaccard(&snapshot.all);
            "jaccard_fallback"
        };

        // Phase 3：写回
        let result = self.apply_synthesis_plan(plan);

        // v0.6.0+ 参赛扩展：探索日志记录
        self.exploration_logger.read_recover().log(
            crate::engine::exploration_log::ExplorationEventType::Synthesize,
            serde_json::json!({
                "engine": engine_kind,
                "synthesized_count": result,
            }),
            Some(crate::engine::exploration_log::Metrics {
                latency_ms: Some(synthesize_start.elapsed().as_millis() as u64),
                result_count: Some(result),
                ..Default::default()
            }),
        );

        Ok(result)
    }

    /// v0.5.4 运行待处理的合成任务（从关键路径移出，由后台调用）
    ///
    /// 检查 `synthesis_pending` 标记，如果为 true 则执行合成并清除标记。
    ///
    /// ## ★当前接线状态（2026-09-18 审查核实，修正过期注释）
    ///
    /// 本方法**当前无生产调用方**（仅单测调用）。原注释称"由健康检查调用"，
    /// 但实际 `server.rs` 的 `memory_stats` / `system_health` 两个 handler
    /// **都不调用它**——原因是 v0.9.1 三阶段锁解耦后，`synthesis_pending`
    /// 标记改由**后台结晶流水线**消费（见 `consolidation.rs` 的三阶段合成：
    /// 成功后置 `false`、取消/失败则保留以便重试）。
    ///
    /// ⇒ 这是**遗留兼容入口**，不是死代码：它封装了"CAS + 委托 luoshu_synthesize"
    ///   这一在同进程内触发合成的语义，`benchmark.rs` 走的 `luoshu_synthesize`
    ///   是它的无 CAS 版本。**是否删除待定**（删除会连带影响 5 个单测），
    ///   故本轮**只修正注释**，不改行为。
    ///
    /// v0.8.48 P0 修复：使用 AtomicBool + compare_exchange 确保
    /// 多个后台任务并发调用时，合成恰好执行一次（Leader Election 模式）。
    ///
    /// 返回合成的记忆数量，无待合成任务时返回 0。
    pub fn run_pending_synthesis(&self) -> Result<usize, PersistenceError> {
        // ═══ v0.10.4：CAS 只做**互斥门闸**，不承担"消费"语义 ═══
        //
        // 修前：这里 `compare_exchange(true → false)` 先把标记清掉，再调
        // `luoshu_synthesize()`；而后者内部也会 `swap(false)` 取增量 ——
        // 此时必然读到 false ⇒ `consumed = false` ⇒ 它的失败恢复分支不生效。
        // 于是"快照失败"时这批增量永久丢失（与 v1_api 同类缺陷）。
        //
        // 修法：CAS 仍用于 Leader Election（保证并发调用只有一个执行者），
        // 但**立刻把标记还回去**，让真正拥有整轮周期的 `luoshu_synthesize`
        // 去消费与恢复。两次原子操作之间无 await、无锁，不存在可观测的窗口
        // 影响正确性（并发者若在此窗口内写入，其 `store(true)` 会被我们的
        // `store(true)` 覆盖为 true —— 语义一致，都是"有待合成"）。
        use std::sync::atomic::Ordering;
        if self
            .synthesis_pending
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            // 其他线程已获取执行权，或当前无待合成任务
            return Ok(0);
        }
        // 归还标记，交由 `luoshu_synthesize` 统一消费/恢复
        self.synthesis_pending.store(true, Ordering::Release);
        self.luoshu_synthesize()
    }

    /// 道枢映射: 道枢·中枢 — 道枢调节的对外接口，连接哲学根基与工程实践
    /// 道同构度自适应调节（感知→行动闭环）
    ///
    /// 基于 DaoMetrics + SynthesisJournal 的数据，
    /// 自动检测系统健康状态并生成调节动作。
    /// 返回调节动作的描述，供上层决策使用。
    pub fn regulate(&self) -> Option<RegulationAction> {
        if !self.dao_regulator.read_recover().should_regulate() {
            return None;
        }

        // 采集当前系统状态
        let all = match self.load_cached() {
            Ok(memories) => memories,
            Err(_) => return None,
        };

        let total = all.iter().filter(|m| !m.is_expired()).count();
        let crystallized = all
            .iter()
            .filter(|m| m.memory_type == MemoryType::Synthesis)
            .count();
        // 归档记忆 = 已过期但未删除的记忆
        let archived = all.iter().filter(|m| m.is_expired()).count();

        // 计算八卦分布
        let mut bagua_counts = [0usize; 8];
        for m in all.iter() {
            if let Some(idx) = m.bagua_index {
                if (idx as usize) < 8 {
                    bagua_counts[idx as usize] += 1;
                }
            }
        }

        // 计算平均洛书偏离度
        let vectors: Vec<[f32; 9]> = all.iter().filter_map(|m| m.luoshu_vector).collect();
        let avg_deviation = crate::engine::dao_metrics::compute_avg_luoshu_deviation(&vectors);

        // 采集道同构度快照
        let snapshot =
            self.dao_metrics
                .snapshot(total, crystallized, archived, avg_deviation, &bagua_counts);
        let journal_snapshot = self.synthesis_journal.read_recover().snapshot();

        // v0.9.1 深度接线：记录调节前的灾难事件数与冻结状态，用于事后对比审计
        let catastrophic_before = self
            .dao_regulator
            .read()
            .unwrap()
            .get_catastrophic_events()
            .len();
        let was_frozen = self.dao_regulator.read_recover().is_frozen();

        // v0.6.0+ 参赛扩展：探索日志埋点（regulate 事件）
        let regulate_start = std::time::Instant::now();

        // v0.11：把编码器模式传给调节器 —— 语义编码下 dao/偏离度是 9 维投影的
        // 结构特性（实测中位数≈1.84），不能据此建议"重新编码"或压低综合健康。
        let action = self.dao_regulator.write_recover().regulate_with_encoder(
            snapshot.dao_isomorphism_score,
            snapshot.bagua_entropy,
            snapshot.synthesis_ratio,
            avg_deviation,
            journal_snapshot.synthesis_rate_per_minute,
            self.decay_config.read_recover().decay_rate,
            self.synthesis_min_cluster
                .load(std::sync::atomic::Ordering::Acquire),
            self.is_ml_encoder(),
        );

        // v0.6.0+ 参赛扩展：探索日志记录（regulate 事件）
        let action_str = match &action {
            RegulationAction::NoAction => "no_action",
            RegulationAction::AdjustDecayRate { .. } => "adjust_decay_rate",
            RegulationAction::AdjustSynthesisThreshold { .. } => "adjust_synthesis_threshold",
            RegulationAction::SuggestReencoding { .. } => "suggest_reencoding",
            RegulationAction::AdjustRetrievalWeights { .. } => "adjust_retrieval_weights",
            RegulationAction::AdjustInformationGainThreshold { .. } => {
                "adjust_information_gain_threshold"
            }
            RegulationAction::SuggestComprehensiveRebalance { .. } => {
                "suggest_comprehensive_rebalance"
            }
        };
        self.exploration_logger.read_recover().log_regulate(
            snapshot.dao_isomorphism_score,
            snapshot.bagua_entropy,
            snapshot.synthesis_ratio,
            avg_deviation,
            action_str,
            regulate_start.elapsed().as_millis() as u64,
        );

        // 执行调节动作（并记录审计：系统自主调节需可回溯）
        match &action {
            RegulationAction::AdjustDecayRate { new_rate, reason } => {
                let old_rate = self.decay_config.read_recover().decay_rate;
                self.decay_config.write_recover().decay_rate = *new_rate;
                eprintln!(
                    "[LRC·调节] 衰减速率已调整: {:.2} → {:.2}（{}）",
                    old_rate, new_rate, reason
                );
                self.record_audit(
                    AuditEventType::DecayRateChanged,
                    format!("衰减速率 {:.2} → {:.2}", old_rate, new_rate),
                    reason.clone(),
                    Vec::new(),
                );
            }
            RegulationAction::AdjustSynthesisThreshold {
                new_min_cluster,
                reason,
                ..
            } => {
                let old_cluster = self
                    .synthesis_min_cluster
                    .load(std::sync::atomic::Ordering::Acquire);
                // 防御性兜底：上游若发生 usize 下溢（如 2^64-11），会污染合成配置，
                // 导致合成永久无法触发、调节器误判"连续无效"并冻结整个系统。
                let clamped = (*new_min_cluster).clamp(2, 10);
                if clamped != *new_min_cluster {
                    eprintln!(
                        "[LRC·调节] 合成最小聚类越界 {} 已修正为 {}（防御性下限）",
                        new_min_cluster, clamped
                    );
                }
                self.synthesis_min_cluster
                    .store(clamped, std::sync::atomic::Ordering::Release);
                // 同步更新合成引擎配置
                *self.synthesis_engine.write_recover() = SynthesisEngine::new(SynthesisConfig {
                    min_cluster: clamped,
                    similarity: self.synthesis_similarity,
                });
                eprintln!(
                    "[LRC·调节] 合成最小聚类已调整: {} → {}（{}）",
                    old_cluster, new_min_cluster, reason
                );
                self.record_audit(
                    AuditEventType::SynthesisThresholdChanged,
                    format!("合成最小聚类 {} → {}", old_cluster, new_min_cluster),
                    reason.clone(),
                    Vec::new(),
                );
            }
            RegulationAction::SuggestReencoding { reason, .. } => {
                eprintln!("[LRC·调节] 建议重新编码: {}", reason);
                self.record_audit(
                    AuditEventType::ReencodingSuggested,
                    "建议重新编码以恢复洛书几何约束",
                    reason.clone(),
                    Vec::new(),
                );
            }
            RegulationAction::AdjustRetrievalWeights { reason, .. } => {
                eprintln!("[LRC·调节] 建议调整检索权重: {}", reason);
                self.record_audit(
                    AuditEventType::RetrievalWeightsAdjusted,
                    "调整检索权重以平衡八卦分布",
                    reason.clone(),
                    Vec::new(),
                );
            }
            RegulationAction::NoAction => {}
            RegulationAction::AdjustInformationGainThreshold {
                new_threshold,
                reason,
            } => {
                let old = self
                    .dao_regulator
                    .read()
                    .unwrap()
                    .information_gain_threshold;
                self.dao_regulator
                    .write()
                    .unwrap()
                    .information_gain_threshold = *new_threshold;
                eprintln!(
                    "[LRC·调节] 信息增量阈值已调整: {:.4} → {:.4}，原因: {}",
                    old, new_threshold, reason
                );
                self.record_audit(
                    AuditEventType::RegulationApplied,
                    format!("信息增量阈值 {:.4} → {:.4}", old, new_threshold),
                    reason.clone(),
                    Vec::new(),
                );
            }
            RegulationAction::SuggestComprehensiveRebalance {
                anomaly_description,
                coupling_score,
                ..
            } => {
                eprintln!(
                    "[LRC·调节] 综合再平衡建议（耦合指数 {:.2}）: {}",
                    coupling_score, anomaly_description
                );
                self.record_audit(
                    AuditEventType::ComprehensiveRebalance,
                    format!("综合再平衡建议（耦合指数 {:.2}）", coupling_score),
                    anomaly_description.clone(),
                    Vec::new(),
                );
            }
        }

        // 灾难性/慢性恶化事件审计（系统自主守护行为的可回溯记录）
        let catastrophic_events = self.dao_regulator.read_recover().get_catastrophic_events();
        for event in catastrophic_events.iter().skip(catastrophic_before) {
            let is_chronic = event.last_action_before_crash == "chronic_degradation";
            let event_type = if is_chronic {
                AuditEventType::ChronicDegradation
            } else {
                AuditEventType::CatastrophicEvent
            };
            self.record_audit(
                event_type,
                format!("[{}] {}", event.severity, event.diagnosis),
                format!(
                    "健康评分 {:.2} → {:.2}（下降 {:.2}）",
                    event.health_before, event.health_after, event.drop_magnitude
                ),
                Vec::new(),
            );
        }

        // 调节器冻结审计（连续无效调节触发冻结保护）
        if !was_frozen && self.dao_regulator.read_recover().is_frozen() {
            self.record_audit(
                AuditEventType::RegulatorFrozen,
                "调节器已冻结（连续无效调节达到阈值）",
                "防止振荡/漂移进一步恶化，暂停自动调节等待人工介入",
                Vec::new(),
            );
        }

        // 垃圾回收：在每次调节时顺带清理低质量合成记忆
        // 使用隔离 + 渐进式淘汰替代直接删除，防止污染扩散
        if let Ok(quarantined) = self.clean_low_quality_synthesis() {
            if quarantined > 0 {
                eprintln!(
                    "[LRC·调节] 调节过程中隔离了 {} 条低质量合成记忆",
                    quarantined
                );
            }
        }
        // 清除隔离期满的低质量记忆
        if let Ok(purged) = self.purge_quarantine() {
            if purged > 0 {
                eprintln!("[LRC·调节] 隔离区淘汰了 {} 条过期低质量记忆", purged);
            }
        }

        // 用户反馈回路：处理用户的隔离恢复请求和负面反馈
        self.process_user_feedback();

        // 自主记忆垃圾回收：标记为待执行，避免阻塞用户请求关键路径
        // 质疑三核心修复：GC 不在 regulate 中同步执行，而是设置延迟标记。
        // 实际的 GC 工作在 run_gc_if_pending() 中由外部调度触发。
        if self.memory_gc.read_recover().should_run() {
            // v0.8.48 P0 修复：原子写入，Release 语义确保此前的写操作对执行 GC 的线程可见
            self.gc_pending
                .store(true, std::sync::atomic::Ordering::Release);
        }

        // P1 调节器心跳：记录本次调节执行状态（类型 + 原因 + 时间戳 + 计数）
        // 无论 NoAction 还是真实动作都计入心跳，便于前端展示"调节器在运转"
        self.regulator_heartbeat
            .write()
            .unwrap()
            .record(Some(&action));

        Some(action)
    }

    /// 处理用户反馈（调节周期中的反馈回路）
    ///
    /// 在每次调节周期中处理用户反馈：
    /// 1. 隔离恢复：用户标记被误隔离的记忆 → 恢复到活跃存储
    /// 2. 负面反馈加速：用户多次负面反馈 → 主动标记为低质量触发隔离
    /// 3. 正面反馈保护：用户正面反馈 → 提升合成质量评分，阻止被隔离
    ///
    /// 这是"文档总评 3. 引入用户反馈回路"的实现：
    /// 将人的判断力注入到系统的自主演化中，形成人机协同。
    fn process_user_feedback(&self) {
        // 1. 处理隔离恢复请求（用户标记被误隔离的记忆）
        // TOCTOU 防护（2026-09-01 改进）：基于"快照 record_id 精确标记"，
        // 不依赖墙上时钟（系统时钟回拨不会导致已恢复反馈永久无法标记）。
        // 先取 (memory_id, record_id) 精确快照，恢复成功后只标记快照内的记录；
        // 快照后新到的恢复请求不在快照内，保持未处理，下一周期再处理。
        let override_snapshot = self
            .user_feedback
            .read()
            .unwrap()
            .get_quarantine_override_snapshot();
        if !override_snapshot.is_empty() {
            let override_memory_ids: Vec<String> = override_snapshot
                .iter()
                .map(|(memory_id, _)| memory_id.clone())
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect();
            match self.recover_from_quarantine(&override_memory_ids) {
                Ok(recovered) if recovered > 0 => {
                    eprintln!(
                        "[LRC·反馈] 用户反馈回路：恢复了 {} 条被误隔离的记忆",
                        recovered
                    );
                    // 按快照 record_id 精确标记已处理（含持久化），
                    // 避免下一调节周期重复恢复；快照后新到的记录不受影响。
                    let record_ids: Vec<String> =
                        override_snapshot.into_iter().map(|(_, id)| id).collect();
                    self.user_feedback
                        .read()
                        .unwrap()
                        .mark_override_processed_by_records(&record_ids);
                }
                Err(e) => {
                    eprintln!("[LRC·反馈] 隔离恢复失败: {}", e);
                }
                _ => {}
            }
        }

        // 2. 处理用户负面反馈 → 主动标记低质量合成
        let stats = self.user_feedback.read_recover().get_stats();
        if stats.negative_count > 0 {
            let all = match self.load_cached() {
                Ok(m) => m,
                Err(_) => return,
            };
            // 找出所有合成记忆，检查是否有用户负面反馈
            let synth_memories: Vec<&Memory> = all
                .iter()
                .filter(|m| m.memory_type == MemoryType::Synthesis)
                .map(|m| m.as_ref())
                .collect();

            let mut flagged_ids: Vec<String> = Vec::new();
            for mem in synth_memories {
                if self
                    .user_feedback
                    .read()
                    .unwrap()
                    .should_quarantine_by_user(&mem.id)
                {
                    // 用户多次负面反馈 → 主动标记为低质量
                    eprintln!(
                        "[LRC·反馈] 用户负面反馈触发：合成记忆 {} 将被标记为低质量",
                        &mem.id[..16.min(mem.id.len())]
                    );
                    // 显式标记低质量（不伪造检索命中，避免污染检索统计）
                    self.synthesis_journal
                        .read()
                        .unwrap()
                        .mark_low_quality(&mem.id);
                    flagged_ids.push(mem.id.clone());
                }
            }
            if !flagged_ids.is_empty() {
                // 记录审计：用户负面反馈驱动低质量标记（人机协同回路）
                self.record_audit(
                    AuditEventType::FeedbackProcessed,
                    format!("用户负面反馈标记 {} 条合成记忆为低质量", flagged_ids.len()),
                    "用户多次负面反馈，主动标记低质量以触发隔离",
                    flagged_ids,
                );
            }
        }

        // 3. 正面反馈保护：清除低质量标记
        // 如果合成记忆获得了足够的正面反馈，撤销低质量标记
        let all = match self.load_cached() {
            Ok(m) => m,
            Err(_) => return,
        };
        for mem in all.iter() {
            if mem.memory_type == MemoryType::Synthesis {
                let positive = self
                    .user_feedback
                    .read()
                    .unwrap()
                    .get_positive_feedback_count(&mem.id);
                if positive >= 2 {
                    // 用户确认合成质量好 → 提升合成日志中的质量评分
                    if self
                        .synthesis_journal
                        .read()
                        .unwrap()
                        .get_events()
                        .iter()
                        .any(|e| e.synthesis_id == mem.id && e.low_quality)
                    {
                        eprintln!(
                            "[LRC·反馈] 用户正面反馈保护：合成记忆 {} 的低质量标记已撤销",
                            &mem.id[..16.min(mem.id.len())]
                        );
                        // 显式撤销低质量标记（不伪造检索命中，避免污染检索统计）
                        self.synthesis_journal
                            .read()
                            .unwrap()
                            .clear_low_quality(&mem.id);
                    }
                }
            }
        }
    }

    /// 记录隐式反馈信号（质疑三：被动反馈，防止"沉默螺旋"）
    ///
    /// 即使用户不主动反馈，系统也可以通过其行为推断相关性。
    /// 支持的信号类型：Click（点击）、Copy（复制）、Dwell（停留）、
    /// RepeatQuery（重复查询）、Ignore（忽略）。
    ///
    /// 这些隐式信号作为调节器和合成器的软标签，持续校准系统。
    pub fn record_implicit_signal(&self, signal: ImplicitSignal) {
        self.user_feedback
            .read()
            .unwrap()
            .record_implicit_signal(signal);
    }

    /// 获取基于隐式信号的记忆质量调整建议
    ///
    /// 返回 (memory_id, quality_adjustment) 的列表。
    /// 正值表示用户隐式认可该记忆，负值表示隐式否定。
    pub fn get_implicit_quality_adjustments(&self) -> Vec<(String, f32)> {
        self.user_feedback
            .read()
            .unwrap()
            .get_implicit_quality_adjustments()
    }

    /// 记录审计事件（封装 audit_trail.record()，降低各调用点的重复代码）
    ///
    /// 用于系统自主行为（GC 清理、合成、调节等）的可回溯审计。
    /// 事件通过哈希链防篡改，并异步持久化到审计日志文件。
    pub fn record_audit(
        &self,
        event_type: AuditEventType,
        description: impl Into<String>,
        reason: impl Into<String>,
        affected_memory_ids: Vec<String>,
    ) {
        self.audit_trail.write_recover().record(
            event_type,
            description.into(),
            reason.into(),
            affected_memory_ids,
            std::collections::HashMap::new(),
        );
    }

    /// 道枢映射: 兑卦·泽 (☱) — 说以利贞，GC调度如泽水之自然净化
    /// 执行延迟的垃圾回收（质疑三：异步 GC）
    ///
    /// 质疑三核心方法：将 GC 工作从用户请求的关键路径中解耦。
    /// 当 `gc_pending` 为 true 时执行实际的垃圾回收周期。
    ///
    /// v0.8.48 P0 修复：使用 AtomicBool + compare_exchange 确保
    /// 多个后台任务并发调用时，GC 恰好执行一次。
    ///
    /// 此方法设计为可从以下场景调用：
    ///   - 后台定时任务（低优先级周期调用）
    ///   - 系统空闲时主动调用
    ///   - 下次 remember/recall 操作前调用（非关键路径）
    ///
    /// 返回 Some(stats) 表示本次执行了 GC，None 表示无需执行。
    pub fn run_gc_if_pending(&self) -> Option<GcStats> {
        // 原子 CAS：如果当前值为 true，设为 false 并返回 Ok(true) 表示"本线程获取执行权"
        // 如果当前值已为 false，返回 Err(...) 表示"已有其他线程在执行或无需执行"
        use std::sync::atomic::Ordering;
        if self
            .gc_pending
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            // 其他线程已获取 GC 执行权，或当前无待 GC 任务
            return None;
        }

        // 阶段一：收集记忆快照（不可变借用 self）
        let start = std::time::Instant::now();
        let snapshots = MemorySnapshot::collect_all(self);
        let elapsed_ms = start.elapsed().as_millis() as f64;
        // 阶段二：GC 计算候选和待删除列表（仅可变借用 self.memory_gc）
        let (gc_stats, to_delete) = self.memory_gc.write_recover().collect_garbage(&snapshots);
        // 记录性能基线（质疑三：动态警告阈值，替代固定 500ms）
        self.memory_gc
            .write_recover()
            .record_timing(elapsed_ms, snapshots.len());
        // 阶段三：执行删除（可变借用 self.persistence）
        for id in &to_delete {
            // P1-8（2026-10-30）：改为走 `forget` 而非直连持久层。
            // 直删会绕过图边清理 ⇒ 留下指向已删记忆的**悬空边**（与 forget 内
            // "生命周期事件与清理同处"的纪律冲突），也会漏掉索引与寿命状态同步。
            if let Err(e) = self.forget(id) {
                eprintln!("[LRC·GC] 回收记忆 {} 失败: {}", id, e);
            }
        }
        // 记录审计：GC 垃圾回收（系统自主行为，需可回溯）
        if !to_delete.is_empty() {
            self.record_audit(
                AuditEventType::GcCleanup,
                format!("GC 垃圾回收清理 {} 条记忆", to_delete.len()),
                format!(
                    "累计回收 {} 条，最近移除 {} 条",
                    gc_stats.total_freed, gc_stats.last_removed_count
                ),
                to_delete.clone(),
            );
        }
        // v0.5.4 写操作后标记缓存为脏
        if !to_delete.is_empty() {
            self.invalidate_cache();
        }

        if gc_stats.last_removed_count > 0 {
            eprintln!(
                "[LRC·GC] 异步垃圾回收完成: 删除 {} 条记忆，累计回收 {}",
                gc_stats.last_removed_count, gc_stats.total_freed
            );
        }

        Some(gc_stats)
    }

    /// 道枢映射: 震卦·雷 (☳) — 万物出乎震，隔离恢复如春雷唤醒沉睡
    /// 从隔离区恢复记忆（用户反馈驱动）
    ///
    /// 将隔离区中的指定记忆恢复到活跃存储。
    /// 这是用户反馈回路的关键环节——用户可以对系统的自动隔离决定
    /// 进行人工干预。
    ///
    /// 返回恢复的记忆数量。
    pub fn recover_from_quarantine(
        &self,
        memory_ids: &[String],
    ) -> Result<usize, PersistenceError> {
        let archived = self
            .persistence
            .load_archived_memories()
            .unwrap_or_default();
        if archived.is_empty() {
            return Ok(0);
        }

        let mut recovered = 0usize;
        let mut recovered_ids: Vec<String> = Vec::new();
        let mut remaining: Vec<Memory> = Vec::new();

        for mem in archived {
            if memory_ids.contains(&mem.id) {
                // 恢复到活跃存储
                let mut restored = mem.clone();
                restored.last_accessed = chrono::Utc::now();
                self.persistence.save_memory(&restored)?;
                recovered += 1;
                recovered_ids.push(mem.id.clone());
                eprintln!(
                    "[LRC·恢复] 用户反馈驱动：记忆 {} 已从隔离区恢复到活跃存储",
                    &mem.id[..16.min(mem.id.len())]
                );
            } else {
                remaining.push(mem);
            }
        }

        // 重建归档区
        if recovered > 0 {
            self.persistence.clear_archive()?;
            if !remaining.is_empty() {
                self.persistence.add_to_archive(&remaining)?;
            }
            // v0.5.4 写操作后标记缓存为脏
            self.invalidate_cache();
            // 记录审计：用户反馈驱动隔离恢复（人机协同回路）
            self.record_audit(
                AuditEventType::FeedbackProcessed,
                format!("用户反馈驱动恢复 {} 条被隔离记忆", recovered),
                "用户标记被误隔离的记忆，系统恢复到活跃存储",
                recovered_ids,
            );
        }

        Ok(recovered)
    }

    /// 道枢映射: 兑卦·泽 (☱) — 润泽也，清理低质量合成如泽水之洗涤
    /// 清理低质量合成记忆（隔离 + 渐进式淘汰）
    ///
    /// 解决质疑三"垃圾堆积"问题：SynthesisJournal 标记的低质量合成记忆
    /// 不会立即删除，而是经过"隔离→观察→淘汰"三阶段处理：
    ///
    /// 阶段 1（隔离）：首次发现低质量记忆时，将其移入归档区（隔离区），
    ///   从活跃检索中排除，但保留观察机会。
    /// 阶段 2（观察）：在隔离区中保留 N 个调节周期，等待质量改善。
    ///   如果在此期间被外部修正（如用户反馈），可恢复。
    /// 阶段 3（淘汰）：隔离期满后，永久删除。
    ///
    /// 这种渐进式淘汰避免了"标记后立即遗忘"的粗暴处理，
    /// 给系统留出自我纠错和外部干预的窗口。
    ///
    /// 返回被隔离的记忆数量。
    pub fn clean_low_quality_synthesis(&self) -> Result<usize, PersistenceError> {
        let low_quality_ids = self.synthesis_journal.read_recover().get_low_quality_ids();
        if low_quality_ids.is_empty() {
            return Ok(0);
        }

        let count = low_quality_ids.len();
        eprintln!("[LRC·清理] 发现 {} 条低质量合成记忆，开始隔离...", count);

        // 加载所有记忆，找出低质量合成记忆
        let all = self.load_cached()?;
        let mut quarantined = 0usize;
        let mut quarantined_ids: Vec<String> = Vec::new();
        let mut failed = 0usize;

        for id in &low_quality_ids {
            if let Some(memory) = all.iter().find(|m| m.id == *id) {
                // 阶段 1：移入隔离区（归档），而非直接删除
                match self
                    .persistence
                    .add_to_archive(std::slice::from_ref(memory))
                {
                    Ok(()) => {
                        // 从活跃存储中删除
                        // P1-8：同样走 forget，保证图边与索引同步清理（不留悬空边）。
                        if let Err(e) = self.forget(id) {
                            eprintln!("[LRC·隔离区] 归档后从活跃库删除 {} 失败: {}", id, e);
                        }
                        self.synthesis_journal.read_recover().remove_event(id);
                        quarantined += 1;
                        quarantined_ids.push(id.clone());
                    }
                    Err(e) => {
                        failed += 1;
                        eprintln!("[LRC·清理] 隔离低质量合成记忆 {} 失败: {}", id, e);
                    }
                }
            } else {
                // 记忆已不存在，仅清理日志
                self.synthesis_journal.read_recover().remove_event(id);
            }
        }

        // v0.5.4 写操作后标记缓存为脏
        if quarantined > 0 {
            self.invalidate_cache();
            // 记录审计：系统自主隔离低质量合成记忆（三阶段渐进式淘汰·阶段 1）
            self.record_audit(
                AuditEventType::MemoryIsolated,
                format!("隔离 {} 条低质量合成记忆", quarantined),
                "SynthesisJournal 标记为低质量，移入隔离区观察（三阶段渐进式淘汰）",
                quarantined_ids,
            );
            eprintln!(
                "[LRC·清理] 隔离完成: {} 条低质量合成记忆已移入隔离区，{} 条失败",
                quarantined, failed
            );
        }

        Ok(quarantined)
    }

    /// 道枢映射: 离卦·火 (☲) — 明两作，隔离清除如火光之净化
    /// 清除隔离区中的过期记忆（渐进式淘汰的最终阶段）
    ///
    /// 隔离区中的记忆在超过保留期限后被永久删除。
    /// 默认保留期限：3 个调节周期（约 15 分钟），给系统留出观察窗口。
    ///
    /// 返回被永久删除的记忆数量。
    pub fn purge_quarantine(&self) -> Result<usize, PersistenceError> {
        let archived = self
            .persistence
            .load_archived_memories()
            .unwrap_or_default();
        if archived.is_empty() {
            return Ok(0);
        }

        let now = chrono::Utc::now();
        // 隔离保留期限：3 个调节周期（默认 5 分钟/周期 = 15 分钟）
        let retention = chrono::Duration::minutes(15);
        let mut purged = 0usize;
        let mut purged_ids: Vec<String> = Vec::new();

        // 筛选需要保留的归档记忆
        let retained: Vec<Memory> = archived
            .into_iter()
            .filter(|m| {
                if m.memory_type == MemoryType::Synthesis {
                    // 合成类型隔离记忆：检查是否过期
                    let age = now - m.last_accessed;
                    if age > retention {
                        purged += 1;
                        purged_ids.push(m.id.clone());
                        false // 过期，淘汰
                    } else {
                        true // 未过期，保留
                    }
                } else {
                    true // 非合成类型（正常过期归档），保留
                }
            })
            .collect();

        if purged > 0 {
            // 重建归档：逐个删除旧归档并重新添加保留的记忆
            // 由于 Persistence trait 没有 clear_archive，我们通过删除+重建来模拟
            // 注意：当前实现仅支持 JSON 持久化，归档文件会被整体重写
            // 实际清理通过只保留未过期记忆来实现
            self.persistence.clear_archive()?;
            if !retained.is_empty() {
                self.persistence.add_to_archive(&retained)?;
            }
            // v0.5.4 写操作后标记缓存为脏
            self.invalidate_cache();
            // 记录审计：隔离期满后永久删除（三阶段渐进式淘汰·阶段 3）
            self.record_audit(
                AuditEventType::MemoryDeleted,
                format!("隔离区淘汰 {} 条过期低质量合成记忆", purged),
                "隔离保留期（15 分钟）届满，永久删除",
                purged_ids,
            );

            eprintln!(
                "[LRC·清理] 隔离区淘汰: {} 条低质量合成记忆已永久删除",
                purged
            );
        }

        Ok(purged)
    }

    /// 写入一条新记忆（含冲突检测、洛书编码、递归合成触发）
    ///
    /// 自动设置 id、created_at 等元数据。
    /// 如果内容与已有记忆高度相似（Jaccard ≥ 阈值），则自动合并：
    /// - 更新内容为新内容
    /// - 合并标签（去重）
    /// - 更新 last_accessed
    /// - 保留原始 id 和 created_at
    ///
    /// 写入后自动：
    /// 1. 洛书编码：将记忆内容编码为 9 维洛书向量
    /// 2. MirrorProject 分类：自动判定记忆的先天八卦类别
    /// 3. 可选道体预判：仅在 pilot 开关开启时附加独立的卦类元数据
    /// 4. 递归合成：若记忆库中相似记忆数 ≥ 3 条，则自动生成合成记忆
    pub fn remember(&self, memory: Memory) -> Result<Memory, PersistenceError> {
        let prep = self.prepare_remember(memory)?;
        let analysis = prep.analyze();
        self.commit_remember(analysis)
    }

    /// `remember` 三阶段锁解耦·阶段 1（**锁内**）：取快照 + 构建候选
    ///
    /// 只做索引查询与快照引用，不做 Jaccard 扫描、不做洛书编码 ⇒ 持锁时间极短。
    /// 调用方应在释放存储锁后调用 [`RememberPrep::analyze`]，
    /// 再重新取锁调用 [`Self::commit_remember`]。
    pub fn prepare_remember(&self, memory: Memory) -> Result<RememberPrep, PersistenceError> {
        self.prepare_remember_with_threshold(memory, self.similarity_threshold)
    }

    /// 与 [`Self::prepare_remember`] 相同，但**显式指定相似合并阈值**。
    ///
    /// 供 `/v1/context/absorb` 使用：自动沉淀必须用更高的阈值（0.85），
    /// 避免把用户显式写入的高价值记忆按默认 0.5 合并掉。
    pub fn prepare_remember_with_threshold(
        &self,
        memory: Memory,
        threshold: f32,
    ) -> Result<RememberPrep, PersistenceError> {
        // 隐私隔离：从待写入记忆自身派生隐私上下文，相似检查只合并
        // 对当前上下文可见的记忆，避免跨 session/user 污染。
        // 注意：仅当记忆携带真实归属标识（session_id/user_id）时才启用过滤——
        // 无标识的匿名记忆（含默认 User 级但未设 user_id）保持既有合并行为，
        // 避免默认配置下自动合并功能被隐私过滤意外禁用（回归）。
        let privacy = if memory.session_id.is_none() && memory.user_id.is_none() {
            None
        } else {
            Some((
                memory.privacy_level,
                memory.session_id.clone(),
                memory.user_id.clone(),
            ))
        };
        self.prepare_remember_with_privacy(memory, threshold, privacy)
    }

    /// 与 [`Self::prepare_remember_with_threshold`] 相同，但**显式指定隐私上下文**。
    ///
    /// 供 `/v1/context/absorb` 的匿名轮次使用：无 `user_id`/`session_id` 时
    /// 必须传 `Some((User, None, None))`，否则 `is_visible` 恒真，
    /// 自动摘要可能合并进他人的 Session/User 级记忆。
    pub fn prepare_remember_with_privacy(
        &self,
        memory: Memory,
        threshold: f32,
        privacy: Option<PrivacyScope>,
    ) -> Result<RememberPrep, PersistenceError> {
        let started_at = std::time::Instant::now();
        let mem_type_str = memory.memory_type.as_str().to_string();
        let mem_importance = memory.importance.value();
        let mem_tags = memory.tags.clone();
        let threshold = threshold.clamp(0.0, 1.0);

        // v0.6.0+ 参赛扩展：基线 A（zero_memory）支持
        // 当 --disable-memory 启用时，remember 直接返回原始记忆但不持久化
        // 用于对照实验：验证"记忆系统"本身的价值
        if std::env::var("LRC_DISABLE_MEMORY").is_ok() {
            let mut no_op_memory = memory;
            no_op_memory.id = format!("zero_memory_{}", chrono::Utc::now().timestamp_millis());
            // 记录探索日志但不实际存储
            self.exploration_logger.read_recover().log_remember(
                &mem_type_str,
                mem_importance,
                &mem_tags,
                started_at.elapsed().as_millis() as u64,
            );
            return Ok(RememberPrep::NoOp(Box::new(no_op_memory)));
        }

        let snapshot = self.load_cached()?;
        let domain_index = Self::domain_index_enabled();
        let scope_project = if domain_index {
            memory.project.clone()
        } else {
            None
        };
        let scope = if domain_index { Some(&memory) } else { None };
        let candidates = self.build_candidates(&snapshot, &memory.content, scope);
        // ★ 2026-11-05 实验：只把**候选子集**交给锁外 analyze。
        //   这样整库快照 Arc 在本函数返回时即释放，提交侧 `Arc::make_mut`
        //   不再因并发分析者持有引用而整库克隆。
        let subset: Vec<Arc<Memory>> = candidates
            .positions
            .iter()
            .map(|&position| snapshot[position].clone())
            .collect();
        let candidates = candidates.into_subset(subset.len());
        // 子集对应的 Jaccard 预计算集合：只克隆命中的 Arc，不持有整表。
        let full_terms = self.cache.jaccard_terms_snapshot();
        let cached_terms: std::collections::HashMap<String, Arc<JaccardTerms>> = subset
            .iter()
            .filter_map(|m| {
                full_terms
                    .get(&m.id)
                    .map(|terms| (m.id.clone(), Arc::clone(terms)))
            })
            .collect();
        // 子集模式下桶路由的 position 已失效 ⇒ 关闭（只影响扫描顺序，不影响候选集合）。
        let buckets = None;
        Ok(RememberPrep::Ready(Box::new(RememberPrepData {
            query_terms: JaccardTerms::new(&memory.content),
            memory,
            snapshot: subset,
            candidates,
            threshold,
            privacy,
            buckets,
            scope_project,
            snapshot_version: self.cache.data_version(),
            encoder: Arc::clone(&self.luoshu_encoder),
            started_at,
            mem_type_str,
            mem_importance,
            mem_tags,
            cached_terms,
        })))
    }

    /// `remember` 三阶段锁解耦·阶段 3（**锁内**）：合并/新建 + 落盘 + 索引 + 缓存
    pub fn commit_remember(&self, analysis: RememberAnalysis) -> Result<Memory, PersistenceError> {
        // 写者互斥由外层 `RwLock` 写锁保证（`SharedStore` 层）。
        let data = match analysis {
            RememberAnalysis::NoOp(no_op_memory) => return Ok(*no_op_memory),
            RememberAnalysis::Ready(data) => *data,
        };
        let RememberAnalysisData {
            memory,
            similar: analyzed_similar,
            luoshu_vec,
            encoded_content,
            snapshot_version,
            threshold,
            privacy,
            started_at,
            mem_type_str,
            mem_importance,
            mem_tags,
            ..
        } = data;

        // 乐观并发：锁外分析期间若有其它写入，快照已过期 ⇒ 锁内重算相似，
        // 保证"相似即合并"的语义与全程持锁时**逐位一致**（该分支仅在并发写入时触发）。
        //
        // ★ 2026-11-05 实验结论：曾尝试改为"只扫快照之后的增量"，实测**更慢**
        //   （纯写 P50 98ms → 467ms）。原因：本函数走 `build_candidates` 的
        //   **候选索引剪枝**，实际扫描量远小于全库；而增量方案要先 O(N) 建
        //   id→正文映射再 O(N) 求差集，反而把成本抬到全库量级。故保留原实现。
        let similar = if self.cache.data_version() != snapshot_version {
            let scope = if Self::domain_index_enabled() {
                Some(&memory)
            } else {
                None
            };
            // ★ 2026-11-05（读并发改造）：用**内存快照**而非 `load_cached()`。
            //   本分支在 `save_memory` 之后执行，磁盘指纹已变而 cache 指纹未更新，
            //   `load_cached()` 会整库重解析 25MB（实测 commit P50 650ms、P99 90s）。
            //   写路径已持外层写锁，`cache.snapshot()` 即最新一致视图。
            let all = self.cache.snapshot();
            // 必须沿用本次写入的阈值：absorb 用 0.85，若这里回落到全局默认 0.5，
            // 并发写入时会把自动摘要合并进用户显式记忆。
            self.find_similar_in_snapshot(&all, &memory.content, scope, &privacy, threshold)
        } else {
            analyzed_similar
        };

        // v0.11.7 多模态：**不同图片不得因正文相似而合并**。
        //
        // 图片记忆的正文/说明可能完全相同（如两张不同的"西湖日落"），
        // 但资产哈希不同。若按既有相似合并规则并成一条，后一张图会
        // 失去唯一引用（磁盘还在、记忆里没了），用户完全无法察觉。
        // 只有**同一张图重复写入**（哈希相同）才允许走合并去重。
        let similar = similar.filter(
            |existing| match (&memory.asset_hash, &existing.asset_hash) {
                (Some(incoming), Some(existing_hash)) => incoming == existing_hash,
                (None, None) => true,
                _ => false,
            },
        );

        let result = if let Some(existing) = similar.as_ref() {
            // 构建合并后的记忆
            let mut merged = existing.clone();
            let old_content = merged.content.clone();
            // ⭐ 字段合并规则**集中**在 `memory_write::apply_merge`（v0.9.11 单一真源）：
            //   · `content` 真变才 `update_content`（存档旧版本 + 版本号 +1 + 只留最近 5 版；
            //     内容未变**不得**虚增版本号——保留 v0.9.8 §3.55 的修复语义）
            //   · `tags` / `entities` / `source_ids` 取**并集去重**（不得因"这次没提"而丢弃）
            //   · `event_id` 取新值；`importance` 取较大者；`daoti_preview_*` 取新值
            //   · 归属（`session_id`/`user_id`）**只补全不改写**；`privacy_level` **取更严格者**（不扩权）
            //   · `created_at` 取**更早者**（修正错误的"摄入时刻"，同时保留"首次发生"）
            //
            // **为什么必须外提**：这些规则此前**内联在本函数内**，与 API 入参路径各维护一份
            // ⇒ 新增字段时极易只在"新建"路径生效、在"合并"路径被**静默丢弃**
            //   （`created_at` 由 `source_timestamp` 回填后即曾如此）。
            let outcome = crate::memory_write::apply_merge(&memory, &mut merged);
            // 自检：`MergeOutcome` 的判定必须与"内容真变"一致（防两处口径漂移）
            debug_assert_eq!(
                outcome.content_changed,
                old_content != merged.content,
                "MergeOutcome.content_changed 必须与内容真变一致"
            );
            merged.touch();

            // 自动建立冲突/演进关系边（Section 3.3 冲突解决）
            //
            // ★★ 2026-09-18 审查 G4 修复：两处改动 ★★
            //
            // ## 1. 从 `?` 传播改为「显式告警 + 不阻断」
            //
            // 此前这里用 `?` 传播（`graph.add_edge(...)?`），与
            // `expand_associations` 里写图用的**静默**策略**互相矛盾**：
            // 同一种失败（图写盘失败）在一条路径上让用户操作失败、
            // 在另一条上静默 ⇒ 同仓库两套纪律，后来者无法判断哪条是规范。
            //
            // ⇒ 统一为「图是增强能力，写图失败不阻断主操作，但**必须发声**」
            //   （与 `forget` 清理边、`expand_associations` 落图的处置一致）。
            //
            // ## 2. ★写图移到**记忆落盘之后**（修一个真实的悬空边风险）
            //
            // 原顺序是「先写图 → 再 `save_memory`」。而 `Contradicts` 边先写成功后，
            // 若 `Evolves` 边失败并 `?` 返回，**`save_memory` 根本不会执行**
            // ⇒ 图里留下一条**指向不存在记忆的边**（因为合并后的记忆从未落盘）。
            // 这正是 `add_external_edge` 花大力气用 `by_id` 防御的悬空边，
            // 却被写路径**自己制造**出来。
            //
            // ⇒ 顺序改为「先落盘记忆，再写图」：记忆一定存在，边不会悬空。
            //   实现上把这批边**收集起来**，在 `save_memory` 之后统一写。
            let mut pending_edges: Vec<(EdgeType, f32)> = Vec::new();
            if self.graph_store.read_recover().is_some() {
                let jaccard = self.compute_jaccard(&old_content, &merged.content);
                // 内容实质不同的合并 → Contradicts 边（需要后续解决）
                if jaccard < 0.9 {
                    // 相似但不等同 → 可能是矛盾或演进
                    pending_edges.push((EdgeType::Contradicts, jaccard));
                }
                // 内容更新 → Evolves 边
                pending_edges.push((EdgeType::Evolves, jaccard));
            }

            (merged, pending_edges)
        } else {
            // 无冲突，正常写入（无待写边）
            (memory, Vec::new())
        };
        let (mut result, pending_edges) = result;

        // 洛书编码 + 八卦分类（透明地附加到每条记忆）
        {
            // 锁外已按输入内容编码；仅当合并改写了内容时才在锁内重算
            let luoshu_vec = if result.content == encoded_content {
                luoshu_vec
            } else {
                self.luoshu_encoder.encode_text(&result.content)
            };
            let proj = mirror_project(&luoshu_vec);

            result.luoshu_vector = Some(luoshu_vec.values);
            result.bagua_index = Some(proj.best_index as u8);
            result.bagua_category = Some(proj.best_category.to_string());

            // 计算拓扑深度：中心值越高（越靠近太极），深度越小（越持久）
            // topological_depth = 1.0 - center_value（归一化到 0.0~1.0）
            let center_val = luoshu_vec.center_value();
            result.topological_depth = (1.0 - center_val).clamp(0.0, 1.0);
        }

        // 统一在编码和分类完成后持久化一次，避免单条写入重复重写整个 JSON。
        self.persistence.save_memory(&result)?;

        // ★★ 图边写入放在**记忆落盘之后**（2026-09-18 审查 G4 修复）
        //
        // **为什么不放在前面**：若先写边再落盘，一旦落盘失败（或中间的
        // 边写入失败并中断），图里就会留下**指向不存在记忆的边**——正是
        // `add_external_edge` 用 `by_id` 防御的悬空边。现在记忆一定已落盘，
        // 边不可能悬空。
        //
        // **失败策略**：显式告警、**不阻断**（图是增强能力；且此处记忆
        // 已经保存成功，再返回错误会让用户误以为"没记住"——那是更严重的误导）。
        if !pending_edges.is_empty() {
            if let Some(existing) = similar.as_ref() {
                if let Some(ref mut graph) = *self.graph_store.write_recover() {
                    for (etype, weight) in &pending_edges {
                        if let Err(e) =
                            graph.add_edge(&result.id, &existing.id, etype.clone(), *weight)
                        {
                            eprintln!(
                                "[LRC-GRAPH] ⚠ 记忆已保存，但写入 {:?} 边失败（该关系将缺失）：{}",
                                etype, e
                            );
                        }
                    }
                }
            }
        }
        if let Some(existing) = similar.as_ref() {
            self.replace_memory_in_index(existing, &result);
        } else {
            self.add_memory_to_index(&result);
        }

        // 语义向量：写入后**异步入队**编码（不阻塞写路径、不持锁编码）。
        // 这是"缓存随库增长"的唯一入口——没有它，语义索引只能靠回填追赶，
        // 而回填速率结构性追不上持续写入（历史缺陷的根因）。
        // v0.11：用 force 版本 —— `remember` 的相似合并会改写正文，
        // 普通 enqueue 因"已索引"早退会让语义检索永远停留在旧向量。
        #[cfg(feature = "ml")]
        crate::semantic_index::enqueue_force(&result.id, &result.content);

        // 记录指标：编码 + 1
        self.dao_metrics.record_encoding();

        // v0.5.4 合成触发移出关键路径：标记待合成，由后台运行
        // 洛书合成基于几何分类和门控融合，替代 Jaccard 文本相似度聚类
        // v0.8.48 P0 修复：原子写入，Release 语义确保此前的写操作对执行合成的线程可见
        self.synthesis_pending
            .store(true, std::sync::atomic::Ordering::Release);

        // 写入后**增量**同步缓存（upsert），而不是全量失效。
        //
        // ★ P3（2026-11-05）：原实现 `mark_cache_dirty_preserving_index()` 会把
        //   缓存标记为脏 ⇒ 下一次读（含下一次 `remember` 的相似检查）**从磁盘
        //   重载整库**，并清空**全部** recall 文本特征。7048 条实测每次约 50ms，
        //   且文本特征重建更贵。本方法已保证 `result` 已落盘、索引已增量维护，
        //   故直接并入/替换即可；只失效被改写那条的文本特征。
        self.cache
            .upsert(&result, self.persistence.source_fingerprint());

        // v0.6.0+ 参赛扩展：探索日志记录（remember 事件）
        self.exploration_logger.read_recover().log_remember(
            &mem_type_str,
            mem_importance,
            &mem_tags,
            started_at.elapsed().as_millis() as u64,
        );

        // LRC 内置道体状态机：新写入的记忆代表"当前语境"，以重要性激活，
        // 让后续检索能感知"用户刚刚在记什么"，形成跨调用的话题延续。
        self.memory_state_machine.write_recover().activate(
            &result.id,
            (result.importance.value() as f32 / 10.0).clamp(0.0, 1.0),
        );
        let _ = self
            .persistence
            .save_memory_state(&self.memory_state_machine.read_recover().snapshot());

        Ok(result)
    }

    /// 批量记忆注入（快速路径，LongMemEval 优化版）
    ///
    /// 一次性注入多条记忆，比逐条调用 remember 快 10-30 倍。
    ///
    /// 优化策略：
    /// 1. 跳过相似性检查（适用于每条记忆独立的场景，如 LongMemEval）
    /// 2. 直接追加写入（不触发 clear+re-save 全量重写）
    /// 3. 跳过洛书合成（合成对检索无直接帮助，且在大批量下是 O(N^2) 瓶颈）
    /// 4. 保留洛书编码（L2 层 trapezoid_focus_recall 几何检索仍可使用）
    ///
    /// 适用于 LongMemEval 等需要大量注入独立会话历史的场景。
    pub fn remember_batch(&self, memories: Vec<Memory>) -> Result<Vec<Memory>, PersistenceError> {
        if memories.is_empty() {
            return Ok(vec![]);
        }

        // 快速批量注入路径（LongMemEval 优化）：
        // 跳过相似性检查（每条会话独立唯一），直接编码并追加写入，
        // 避免 O(N*M) 的相似度比较和 clear+re-save 的昂贵全量重写。
        //
        // v0.9.10 吞吐优化：洛书编码由"逐条 encode_text"改为按
        // [`BAGUA_RECLASSIFY_ENCODE_CHUNK`] 分块调用 `encode_text_batch`
        // （单次批量前向 + 跨条目并行），把单条前向的固定开销摊薄——
        // 逐条编码下 200 条/块需 ~240s，逼近客户端单块 300s 超时。
        //
        // v0.9.12：编码与写入拆成两步（`encode_luoshu_batch` + `remember_batch_preencoded`），
        // 使调用方能**在存储锁之外**完成昂贵的编码阶段。此处保持"两步连调"，
        // 行为与拆分前逐位一致。
        // A+B+D：IDF 表已在构造期定型（见 init_encoder_idf），此处直接编码
        // v0.10.4（P3）：一次前向双产出——洛书 9 维 + 高维句向量。
        // 修前写入路径与语义索引各跑一遍 BERT 前向；合并后只跑一遍。
        #[cfg(feature = "ml")]
        {
            // 仅当**整批都是短文本**（≤ CHUNK_CHARS，语义索引走单窗口）时才走
            // 双产出路径：此时写入路径算出的句向量与语义索引后台编码结果同源，
            // 可直接复用。长文本需分窗（首/中/尾），句向量不可复用，
            // 走双产出反而多算一次全文本前向 —— 实测慢约 14%，故明确排除。
            let all_short = memories
                .iter()
                .all(|m| m.content.chars().count() <= crate::semantic_index::CHUNK_CHARS);
            if all_short {
                let texts: Vec<&str> = memories.iter().map(|m| m.content.as_str()).collect();
                let __p3_t0 = std::time::Instant::now();
                let pairs = self.luoshu_encoder.encode_both_batch(&texts);
                if std::env::var_os("LRC_TIMING").is_some() {
                    eprintln!(
                        "[LRC_TIMING] remember_batch encode_both_batch ok={} n={} elapsed={:.2}s",
                        pairs.is_some(),
                        texts.len(),
                        __p3_t0.elapsed().as_secs_f64()
                    );
                }
                if let Some(pairs) = pairs {
                    let mut luoshu_vecs = Vec::with_capacity(pairs.len());
                    let mut embeddings = Vec::with_capacity(pairs.len());
                    for (luoshu, emb) in pairs {
                        luoshu_vecs.push(luoshu);
                        embeddings.push(Some(emb));
                    }
                    return self.remember_batch_preencoded_with_embeddings(
                        memories,
                        luoshu_vecs,
                        embeddings,
                    );
                }
            }
        }
        // 非 ML 或双产出失败：回退既有路径（洛书批量编码 + 后台语义编码）
        let luoshu_vecs = encode_luoshu_batch(&self.luoshu_encoder, &memories);
        self.remember_batch_preencoded(memories, luoshu_vecs)
    }

    /// 编码器句柄（**供调用方在存储锁之外自行编码**）。
    ///
    /// 返回 `Arc` 克隆（模型不复制），成本可忽略。调用方拿到句柄后即可
    /// **释放存储锁**，在锁外执行 [`encode_luoshu_batch`]，再短暂持锁写入
    /// （见 [`Self::remember_batch_preencoded`]）。
    pub fn luoshu_encoder_handle(&self) -> Arc<HybridLuoShuEncoder> {
        Arc::clone(&self.luoshu_encoder)
    }

    /// 批量写入**已预先编码**的记忆（编码在锁外完成）。
    ///
    /// 与 [`Self::remember_batch`] 的后半段逐位等价：同样的 `bagua_from_luoshu`
    /// 投影、一次落盘、索引维护与待合成标记。拆分的唯一目的是让调用方能把最昂贵的
    /// 编码阶段挪到**不持锁**的时段——线上 1 核机器上，65~71 条分片的编码需 70~100 秒，
    /// 若全程持锁会饿死所有前台请求，使评测的「记忆注入」阶段恒为 0%。
    pub fn remember_batch_preencoded(
        &self,
        memories: Vec<Memory>,
        luoshu_vecs: Vec<LuoShuVector>,
    ) -> Result<Vec<Memory>, PersistenceError> {
        self.remember_batch_preencoded_inner(memories, luoshu_vecs, None)
    }

    /// 批量写入**已预先编码**的记忆，并携带**已算好的高维句向量**。
    ///
    /// v0.10.4（P3）：写入路径用 `encode_both_batch` 一次前向同时拿到
    /// 洛书 9 维与高维句向量；本入口把句向量直接交给语义索引，
    /// 省掉后台对同一段文本的第二次前向。
    ///
    /// **契约**：`embeddings[i]` 必须与 `memories[i]` 一一对应；`None` 表示
    /// 该条没有可用句向量（长文本或编码失败），回退到既有后台编码路径。
    pub fn remember_batch_preencoded_with_embeddings(
        &self,
        memories: Vec<Memory>,
        luoshu_vecs: Vec<LuoShuVector>,
        embeddings: Vec<Option<Vec<f32>>>,
    ) -> Result<Vec<Memory>, PersistenceError> {
        self.remember_batch_preencoded_inner(memories, luoshu_vecs, Some(embeddings))
    }

    fn remember_batch_preencoded_inner(
        &self,
        memories: Vec<Memory>,
        luoshu_vecs: Vec<LuoShuVector>,
        embeddings: Option<Vec<Option<Vec<f32>>>>,
    ) -> Result<Vec<Memory>, PersistenceError> {
        // 非 ML 构建不使用句向量（语义索引整体关闭），显式消费避免 unused 警告。
        #[cfg(not(feature = "ml"))]
        let _ = &embeddings;
        if memories.is_empty() {
            return Ok(vec![]);
        }
        // 写者互斥由外层 `RwLock` 写锁保证（`SharedStore` 层）。
        // 长度契约防御：绝不静默错位。
        if memories.len() != luoshu_vecs.len() {
            return Err(PersistenceError::Io(std::io::Error::other(format!(
                "预编码数量与记忆数量不一致（{} != {}）",
                luoshu_vecs.len(),
                memories.len()
            ))));
        }
        // 句向量长度契约：`embeddings[i]` 必须与 `memories[i]` 一一对应。
        // 若不校验，后续 `zip` 会**静默截断**——多出的记忆既不入语义索引、
        // 也不进回退队列，成为"写了但永远检索不到"的幽灵条目。
        if let Some(embs) = embeddings.as_ref() {
            if embs.len() != memories.len() {
                return Err(PersistenceError::Io(std::io::Error::other(format!(
                    "句向量数量与记忆数量不一致（{} != {}）",
                    embs.len(),
                    memories.len()
                ))));
            }
        }

        let mut results = Vec::with_capacity(memories.len());
        for (memory, luoshu_vec) in memories.into_iter().zip(luoshu_vecs) {
            let mut result = memory;

            // 洛书编码 + 八卦分类（保留 L2 层检索能力）
            let rec = Self::bagua_from_luoshu(&result, &luoshu_vec);
            result.luoshu_vector = Some(rec.new_values);
            result.bagua_index = Some(rec.new_index);
            result.bagua_category = Some(rec.new_category);
            result.topological_depth = rec.new_depth;

            // 先完成整批编码，持久化统一在循环结束后执行。
            results.push(result);
            self.dao_metrics.record_encoding();
        }

        // 批量写入只执行一次全量序列化和磁盘写入。
        // ★ 2026-10-28 分段计时（`LRC_TIMING=1`）：把落盘、索引维护、缓存并入分开量，
        //   用于回答"写入 17s 到底花在哪一段"（此前只有总数，没有分解）。
        let __wt_t0 = std::time::Instant::now();
        self.persistence.save_memories(&results)?;
        let __wt_persist = __wt_t0.elapsed().as_secs_f64();
        let __wt_t1 = std::time::Instant::now();
        // ★ S6（2026-11-02）：写路径负责让倒排索引保持可用。
        //   读路径刻意**不重建**（那会把 O(N) 分词塞进持锁的检索里），因此批量
        //   写入必须在 `append_new` 之前补一次整库重建——否则 `add_memory_to_index`
        //   会因索引脏而直接 no-op，索引将一直为空，候选裁剪永远退化成全量扫描。
        //   只在本进程已持有全量快照时重建：为了建索引触发整库 JSON 重解析
        //   （400MB 级、4~6 秒）正是 `append_new` 要消除的成本，此处不为它回退。
        if self.cache.index_is_dirty() && self.cache.is_loaded() {
            let snapshot = self.cache.snapshot();
            self.cache.rebuild_index_with_extra(&snapshot, &results);
        }
        for result in &results {
            self.add_memory_to_index(result);
        }
        // 语义向量：批量写入后编码。
        //
        // 中小批量**同步**编码并落盘（保证"写入返回即索引可用"——评测/导入
        // 的典型流程是注入后立即查询，异步编码会赶不上）；超大批量退回异步，
        // 避免长时间占用写路径。
        #[cfg(feature = "ml")]
        {
            // v0.10.4（P3）：写入路径若已带句向量（一次前向双产出），
            // 短文本直接插入索引，省掉后台对同一段文本的第二次前向；
            // 长文本（> CHUNK_CHARS，需分窗）与缺失项仍走既有编码路径。
            let mut precomputed: Vec<(String, Vec<f32>)> = Vec::new();
            let mut fallback: Vec<(String, String)> = Vec::new();
            match embeddings.as_ref() {
                Some(embs) => {
                    for (m, emb) in results.iter().zip(embs.iter()) {
                        match emb {
                            Some(v)
                                if m.content.chars().count()
                                    <= crate::semantic_index::CHUNK_CHARS =>
                            {
                                precomputed.push((m.id.clone(), v.clone()));
                            }
                            _ => fallback.push((m.id.clone(), m.content.clone())),
                        }
                    }
                }
                None => {
                    fallback = results
                        .iter()
                        .map(|m| (m.id.clone(), m.content.clone()))
                        .collect();
                }
            }
            if !precomputed.is_empty() {
                crate::semantic_index::insert_precomputed_sync(&precomputed);
            }
            if !fallback.is_empty() {
                if fallback.len() <= crate::semantic_index::SYNC_ENCODE_MAX {
                    crate::semantic_index::encode_batch_sync(&fallback);
                } else {
                    for (id, content) in &fallback {
                        crate::semantic_index::enqueue(id, content);
                    }
                }
            }
        }
        let __wt_index = __wt_t1.elapsed().as_secs_f64();

        // 注意：此处不在关键路径内执行合成（luoshu_synthesize），因为：
        // 1. 合成操作（簇发现、摘要生成）在大批量数据下耗时巨大（O(N^2) 级别）
        // 2. 合成会延后到健康检查（system_health/memory_stats）时通过 run_pending_synthesis 执行
        //
        // v0.6.x 参赛修复：与单条 remember 路径保持一致，批量注入后同样标记待合成，
        // 使"完整 LRC"实验组（full_lrc）能真实运行演化（合成）机制，而非静默跳过。
        // 该标记仅置位，实际合成仍由后台健康检查执行，不阻塞本调用。
        // v0.8.48 P0 修复：原子写入，Release 语义确保此前的写操作对执行合成的线程可见
        self.synthesis_pending
            .store(true, std::sync::atomic::Ordering::Release);

        // 批量写入后做**增量**缓存同步：把刚写入的条目并入缓存。
        //
        // ★ 2026-10-27（性能修复）：原实现是 `mark_cache_dirty_preserving_index()`，
        //   会把缓存标记为脏 ⇒ 紧随其后的 Phase 3（`total_count` / 合成摘要）
        //   触发**从磁盘重新解析 400MB+ JSON**，实测每次 Add 白付 4~6 秒。
        //   本批条目 ID 均为新建 UUID（见 `MemoryWriteInput::into_memory`），
        //   并入即等价于 upsert；倒排索引已在上面逐条增量维护，故不需要重建。
        self.cache
            .append_new(&results, self.persistence.source_fingerprint());

        if std::env::var("LRC_TIMING")
            .map(|v| v == "1")
            .unwrap_or(false)
        {
            eprintln!(
                "[LRC·计时] write 内部 n={} persist={:.3}s index={:.3}s append_new={:.3}s",
                results.len(),
                __wt_persist,
                __wt_index,
                __wt_t1.elapsed().as_secs_f64() - __wt_index
            );
        }

        Ok(results)
    }

    /// ★ P7：排序空间开关（**默认关** ⇒ 既有行为逐字节不变）。
    ///
    /// 实测依据（无标注判据，开发库 403 条双空间可用、取 300 条）：
    /// 以"词面近邻"为内容相近的真值，测各空间 top-5 能否把同一批近邻排进自己的 top-5：
    ///   · **9 维（原排序空间）**：8.07%（随机基线 1.67% → 4.82×）
    ///   · **384 维原始嵌入**  ：**40.87%**（24.44×）
    ///   · 384 维白化         ：39.87%（**白化无增益**，故不必白化）
    /// ⇒ 把 384 维语义嵌入投影成 9 维再排序，损失了约 4/5 的分辨力。
    ///
    /// 开启后：深度路的评分改用 **384 维句向量余弦**（复用
    /// [`Self::semantic_similarities_cached`]，缓存优先）。
    ///
    /// ## v0.9.12 安全化（两处硬约束，均由实测缺陷驱动）
    ///
    /// 1. **覆盖率门槛**：缓存覆盖率低于 `LRC_SENTENCE_RANKING_MIN_COVER`（默认 0.90）
    ///    ⇒ **整体回退 9 维**，绝不做"384 与 9 维逐条混用"。原因：两者**不同尺度**
    ///    （e5 相关文本通常 0.8~0.95），混用会让**有向量的记忆系统性压过没向量的**——
    ///    而线上仍在持续 Add、缓存天然落后 ⇒ 等于给"刚写入的记忆"（可能是答案）判死刑。
    /// 2. **缺失向量不再记 0 分**：门槛之内若仍有少数缺失位，填**池内已有值的均值**
    ///    （同尺度、中性）。旧实现记 0 ⇒ 该条直接沉底，属静默排序损坏。
    ///
    /// ⚠️ 仍然**只读**缓存：每次检索从侧车文件加载（O(库) JSON 解析）。
    ///    库大时会拖慢检索（线上 8000+ 条需另行做内存缓存/紧凑格式）；
    ///    排序阶段本身不触发现场编码（预算 200ms，缺向量者交给 backfill 补齐）。
    fn sentence_ranking_enabled() -> bool {
        std::env::var("LRC_SENTENCE_RANKING")
            .map(|v| v == "1")
            .unwrap_or(false)
    }

    /// P7 辅助：用 384 维句向量给候选打分。
    ///
    /// 返回 `None` ⇒ **调用方整体回退 9 维**。三种情形：无侧车目录 / 编码器不可用 /
    /// **缓存覆盖率低于门槛**（后者是 v0.9.12 新增的安全阀，详见上一条文档）。
    #[cfg(feature = "ml")]
    fn sentence_ranking_scores(&self, query: &str, memories: &[Memory]) -> Option<Vec<f32>> {
        // 无侧车目录的后端（如内存后端）⇒ 无法定位缓存，诚实回退 9 维
        let dir = self.persistence.data_dir_path()?;
        let mut cache = crate::state_matcher::load_semantic_cache(dir);
        let refs: Vec<&Memory> = memories.iter().collect();
        // 预算给小值：排序阶段不应触发大量现场编码（缺向量者交给 backfill 补齐）
        let (sims, _dirty, dim) = self.semantic_similarities_cached(
            query,
            &refs,
            &mut cache.vectors,
            false,
            None,
            std::time::Duration::from_millis(200),
        );
        if dim == 0 {
            return None;
        }
        let present = sims.iter().filter(|s| s.is_some()).count();
        if present == 0 {
            return None;
        }
        // ★ 覆盖率门槛：不达标 ⇒ **整体**回退（绝不逐条混用两种尺度）
        let min_cover: f32 = std::env::var("LRC_SENTENCE_RANKING_MIN_COVER")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| (0.0..=1.0).contains(v))
            .unwrap_or(0.90);
        if (present as f32 / sims.len() as f32) < min_cover {
            return None;
        }
        // 门槛内的少数缺失位：填**池内已有值的均值**（同尺度、中性），**不填 0**
        let mean = sims.iter().flatten().copied().sum::<f32>() / present as f32;
        Some(sims.into_iter().map(|s| s.unwrap_or(mean)).collect())
    }

    /// 梯形聚焦检索（Section 3.2 TrapezoidFocus）
    ///
    /// 使用洛书九宫格几何结构进行空间分区检索：
    /// 1. 将查询文本编码为洛书向量
    /// 2. 以查询向量的重心位置为中心创建 TrapezoidROI
    /// 3. 递归细分为 4^depth 个子区域
    /// 4. 仅检索落在密度最高子区域内的记忆
    ///
    /// 复杂度：O(N / 4^depth)，depth=2 时仅检索 ~6% 的记忆
    ///
    /// 参数：
    /// - `query`: 查询文本
    /// - `filter`: 召回过滤条件
    /// - `depth`: 梯形细分深度（0=全量，1=4分，2=16分）
    pub fn trapezoid_focus_recall(
        &self,
        query: &str,
        filter: &RecallFilter,
        depth: u32,
    ) -> Result<RecallResult, PersistenceError> {
        let result = self.trapezoid_focus_recall_with_cancel(query, filter, depth, None);
        // ★ 2026-11-05：`&self` 入口立即应用读路径累积的状态写回，
        //   保持"直接调用 recall 会更新状态机/生命周期"的既有语义。
        self.flush_recall_side_effects();
        result
    }

    pub fn trapezoid_focus_recall_with_cancel(
        &self,
        query: &str,
        filter: &RecallFilter,
        depth: u32,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<RecallResult, PersistenceError> {
        // 阶段D 可观测性：LRC_DEEP_TRACE=1 时输出审计行（候选/八卦剪除/词面域/top1 来源；默认关闭零开销）
        let deep_trace = std::env::var("LRC_DEEP_TRACE")
            .map(|v| v == "1")
            .unwrap_or(false);
        let mut trace_lex_max = 0.0f32;
        let mut trace_lex_fallback = false;

        // 1. 编码查询文本
        let query_vec = self.luoshu_encoder.encode_text(query);

        // 2. MirrorProject 分类查询向量（用于八卦预过滤）
        let query_proj = mirror_project(&query_vec);
        let query_bagua = query_proj.best_index as u8;

        // 阶段三 b2：预判元数据参与候选剪枝（**v0.9.8 起默认关闭**，
        // LRC_DAOTI_PREVIEW_PRUNE=1 显式开启）。
        //
        // **为什么改为默认关闭**：本剪枝的第二证据是 `daoti_preview_bagua`，
        // 其取值与 `bagua_index` 同源（均来自洛书编码器 + mirror_project）。
        // §3.37 已实测该编码**不读语义**——打乱字符顺序后分类 100% 不变
        // （根因：9 维特征仅含字符密度/字符熵/位置权重），且真实语料上
        // 最大单类占比 99~100%（`data_beir_eval` 3633 条全部落入同一卦）。
        // 用一个无语义判别力的标签去"修正跨域误剪"，实质是用噪声换噪声。
        //
        // 关闭后退化为 v0.8.50 回滚后行为：仅按 LRC 自分类卦做环形距离硬剪除。
        // 注意 LRC 自分类卦本身同样不读语义（同一根因），故该硬剪除的
        // 语义有效性同样存疑——但那属于**更上游**的编码器问题（须单独立项），
        // 不在本次门控翻转的范围内，此处不擅自改动既有剪除行为。
        // LRC_DAOTI_PREVIEW_PRUNE=1 可复现 v0.9.7 行为（对照实验用）。
        let daoti_prune_enabled = daoti_preview_prune_enabled();

        // 3. 以查询向量重心为中心创建 ROI
        let center = query_vec
            .values
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(i, _)| i)
            .unwrap_or(4);
        let roi = TrapezoidROI::centered(center, depth);

        let all_memories = self.load_cached()?;
        let total_count = all_memories.iter().filter(|m| !m.is_expired()).count();
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
            return Err(PersistenceError::Other("enrich_cancelled".to_string()));
        }

        // LRC 内置道体状态机·联想导航（deep 候选白名单）：
        // 活跃记忆无论卦象一律进入候选——它们代表"近期在想什么"，
        // 是联想扩散的锚点，不能被八卦硬剪除误丢（记忆丢失的深层原因）。
        let active_whitelist: std::collections::HashSet<String> =
            if crate::engine::memory_state_machine::state_bias_enabled() {
                self.memory_state_machine
                    .read()
                    .unwrap()
                    .active_ids(16)
                    .into_iter()
                    .collect()
            } else {
                std::collections::HashSet::new()
            };
        // 道体再次校验·回归证据收集（deep）：索引 → 证据标签，
        // 由下方校验段填充，随 RecallResult 返回供联想链输出可观测。
        let mut deep_evidence: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        // 4. 构建候选：(a) 先过基础过滤得到"合格池" eligible（不做八卦剪除），
        //    (b) 再施加八卦硬剪除得到 indexed。
        //    拆成两步是为支持「兜底回补」（见步骤 5b）：剪除+聚焦后候选过少时，
        //    可从合格池按环形距离就近回补，避免相关记忆被整体剪光。
        let eligible: Vec<(usize, Option<u8>)> = all_memories
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                if m.is_expired() {
                    return false;
                }
                if let Some(ref mt) = filter.memory_type {
                    if m.memory_type != *mt {
                        return false;
                    }
                }
                if let Some(ref proj) = filter.project {
                    if m.project.as_deref() != Some(proj.as_str()) {
                        return false;
                    }
                }
                if !filter.tags.is_empty() && !filter.tags.iter().any(|t| m.tags.contains(t)) {
                    return false;
                }
                if let Some(min_imp) = filter.min_importance {
                    if m.importance < min_imp {
                        return false;
                    }
                }
                if !is_visible(m, &filter.privacy_context) {
                    return false;
                }
                // 回补候选必须带洛书向量（评分与 ROI 聚焦都依赖它）
                m.luoshu_vector.is_some()
            })
            .map(|(i, m)| (i, m.bagua_index))
            .collect();

        // 门③「八卦硬剪除」已移除（2026-11-05 用户裁定 + 实验依据）。
        //
        // **为什么移除**：洛书的定位是"标签/组织/可视化/存储路由"，不是检索剪枝。
        // 实测（LongMemEval 带标注探针，6 实例/116 gold）：
        //   · 单独关 ③ 对 R_sim 的效应为 **0.0pp**（0.8879→0.8879）⇒ ③ 不买召回；
        //   · 而 ③ 的损失**物理不可恢复**（剪掉即不再被任何判据评估）。
        // 文档 §1.24/§1.25 进一步证明：64 卦硬剪枝只保留 8.3% 目标，软加权把
        // top1 从 0.633 打到 0.183 ⇒ 结构编码在检索路径上两种用法都不可行。
        //
        // **现在的语义**：环形距离只作为**排序优先级**（近卦优先占据预算前排），
        // 不再排除任何候选。`LRC_DEEP_BAGUA_PRUNE=1` 可复现旧的硬剪除行为（对照用）。
        let bagua_prune_on = std::env::var("LRC_DEEP_BAGUA_PRUNE")
            .map(|v| v == "1")
            .unwrap_or(false);
        let indexed: Vec<(usize, LuoShuVector)> = eligible
            .iter()
            .filter(|(i, mem_bagua)| {
                if !bagua_prune_on {
                    return true; // 默认：不剪枝，环形距离只影响排序
                }
                // 对照模式：复现旧硬剪除（环形距离 ≤1 保留）
                let m = &all_memories[*i];
                // 活跃记忆白名单：无论卦象一律保留（联想导航锚点，防记忆丢失）
                if active_whitelist.contains(&m.id) {
                    return true;
                }
                // 证据1：LRC 自分类卦（环形距离 ≤1 保留）
                let lrc_keep = match mem_bagua {
                    Some(mem_bagua) => bagua_ring_distance(*mem_bagua, query_bagua) <= 1,
                    None => true,
                };
                if lrc_keep {
                    true
                } else if daoti_prune_enabled {
                    // 证据2：道体预判卦（按名称映射，修正跨域污染）
                    match m
                        .daoti_preview_bagua
                        .as_deref()
                        .and_then(bagua_name_to_index)
                    {
                        Some(daoti_bagua) => bagua_ring_distance(daoti_bagua, query_bagua) <= 1,
                        None => false,
                    }
                } else {
                    false
                }
            })
            .filter_map(|(i, _)| {
                all_memories[*i]
                    .luoshu_vector
                    .map(|v| (*i, LuoShuVector { values: v }))
            })
            .collect();
        // 阶段D 审计：进入 ROI 前的候选规模
        let trace_candidates = indexed.len();

        // 4. 执行梯形聚焦检索
        //     ★ 诊断/消融开关（默认开 ⇒ 维持既有行为）：LRC_DEEP_ROI=0 关闭几何聚焦，
        //       把「八卦剪除后」的全部候选直通——用于量化门④（ROI）的独立与叠加代价。
        //       CSCD 分析指出门④的损失**物理不可恢复**（剪掉即不再被任何判据评估），
        //       故必须能单独量它，才能判断"该拆它还是该改它"。
        let roi_on = std::env::var("LRC_DEEP_ROI")
            .map(|v| v != "0")
            .unwrap_or(true);
        let vec_refs: Vec<(usize, &LuoShuVector)> = indexed.iter().map(|(i, v)| (*i, v)).collect();
        let matched_indices: Vec<usize> = if roi_on {
            roi.focused_recall(&vec_refs).matched_indices.clone()
        } else {
            vec_refs.iter().map(|(i, _)| *i).collect()
        };

        // 5. 从匹配索引还原记忆（★ v0.9.13 建议二：快照是共享 `Arc`，按下标取用）
        let __d0 = std::time::Instant::now();
        let all = all_memories;
        let mut memories: Vec<Memory> = matched_indices
            .iter()
            .filter_map(|&idx| all.get(idx).map(|m| m.as_ref().clone()))
            .collect();
        // 阶段D 审计：ROI 聚焦原始召回数（词面域过滤前）
        let trace_roi = memories.len();

        // 5b. 候选池预算回填（v0.9.12 门④；2026-11-05 门③ 同步改为只影响优先级）
        //
        // 旧语义（v0.9.10）：仅在候选被剪到 < 2 条时才回补近卦候选
        //   ⇒ ROI 聚焦掉的候选**物理不可恢复**（它在任何判据介入前就被删了）。
        // 新语义：预算 = `filter.top_k`（deep 路调用方传 top_k×2）；ROI 命中的仍在最前，
        //   未被 ROI 选中的合格候选按（环形距离就近、其次洛书余弦）**补足预算**。
        //
        // ★ 2026-11-05：门③ 已移除，回填**不再按环形距离排除**任何候选——
        //   环形距离只作排序键（近卦优先），远端跨卦候选仍可在预算未满时补入。
        //   依据：单独关 ③ 对 R_sim 的效应为 0.0pp（0.8879→0.8879），
        //   即 ③ 不构成召回收益，却造成物理不可恢复的损失。
        let budget = filter.top_k.max(MIN_DEEP_CANDIDATES);
        if memories.len() < budget {
            let present: std::collections::HashSet<usize> =
                matched_indices.iter().copied().collect();
            let mut backfill: Vec<(usize, u8, f32)> = eligible
                .iter()
                .filter(|(i, _)| !present.contains(i))
                .filter_map(|(i, mem_bagua)| {
                    let lv = all.get(*i)?.luoshu_vector?;
                    // 环形距离只作排序键：近卦优先，但**不排除**远端候选
                    let ring = mem_bagua.map(|b| bagua_ring_distance(b, query_bagua));
                    // 对照模式（显式开启旧硬剪除）下沿用旧语义：远端跨卦候选不得经回填回流，
                    // 否则 A/B 对照会因回填而失真。默认路径不做此排除。
                    if bagua_prune_on {
                        if let Some(r) = ring {
                            if r > DEEP_BACKFILL_MAX_RING {
                                return None;
                            }
                        }
                    }
                    // 无卦象者置于最末（u8::MAX），避免抢占近卦候选的预算名额。
                    let ring_key = ring.unwrap_or(u8::MAX);
                    let cos = LuoShuVector { values: lv }.cosine_similarity(&query_vec);
                    Some((*i, ring_key, cos))
                })
                .collect();
            backfill.sort_by(|a, b| {
                a.1.cmp(&b.1)
                    .then(b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
            });
            for (i, _, _) in backfill {
                if memories.len() >= budget {
                    break;
                }
                if let Some(m) = all.get(i) {
                    memories.push(m.as_ref().clone());
                }
            }
        }

        // 6. 计算分数（默认：纯洛书向量余弦；P7 开启时改用 384 维句向量余弦）
        //    v0.9.12：八卦不再硬剪除，而是以「环形距离就近」占据候选预算前排
        //    （见 5b 与 MIN_DEEP_CANDIDATES），评分本身仍为纯余弦、不做降权。
        let luoshu_scores = |ms: &[Memory]| -> Vec<f32> {
            ms.iter()
                .map(|m| match m.luoshu_vector {
                    Some(lv) => LuoShuVector { values: lv }.cosine_similarity(&query_vec),
                    None => 0.0,
                })
                .collect()
        };
        let mut scores: Vec<f32> = if Self::sentence_ranking_enabled() {
            #[cfg(feature = "ml")]
            {
                // 编码器不可用 ⇒ 诚实回退 9 维（不用不可比的分值）
                self.sentence_ranking_scores(query, &memories)
                    .unwrap_or_else(|| luoshu_scores(&memories))
            }
            #[cfg(not(feature = "ml"))]
            {
                luoshu_scores(&memories)
            }
        } else {
            luoshu_scores(&memories)
        };

        // ★ P5（判据同源）快照：这里的**纯语义余弦**是召回阶段自己的尺子，
        //   必须在下面被"词面域加分/活性偏置"改写之前留存。
        //   为什么不直接用改写后的 `scores`：那会把词面域加分**带回验收阶段**，
        //   等于判据又变回词面 —— 正是本次要修的错配（见 regression_recheck 的 P5 注释）。
        let semantic_sims: Vec<f32> = scores.clone();
        let __d_score = __d0.elapsed();

        // ========== 语义向量域过滤（词面域融合评分，v0.8.52） ==========
        // 洛书向量无词义：短 query 的余弦前排被与查询无关的长记忆抢占。
        // 以查询词面为语义域锚点：对候选池统计查询 token 的平滑 IDF，
        // 词面域重合分 = 命中 token 的 IDF 加权和，融合 final = 余弦 + 权重×(分/域内最大)；
        // 域外记忆（零重合）不加分，域内记忆按词面相关度提升，域排序由余弦主导。
        // 环境变量 LRC_DEEP_LEX_DOMAIN=0 可关闭本过滤（A/B 对照与回归用）；
        // LRC_DEEP_LEX_DOMAIN_WEIGHT 可覆盖权重（阶段 B scale 消融，默认 0.25）。
        let lex_domain_enabled = std::env::var("LRC_DEEP_LEX_DOMAIN")
            .map(|v| v != "0")
            .unwrap_or(true);
        let lex_domain_weight: f32 = std::env::var("LRC_DEEP_LEX_DOMAIN_WEIGHT")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(LEX_DOMAIN_WEIGHT);
        if lex_domain_enabled {
            let mut query_tokens = tokenize_query(query);
            // LRC 内置道体状态机·联想导航（deep 词面域锚点扩展）：
            // 把活跃记忆内容中的联想桥词并入词面域锚点，让"近期在想什么"
            // 的内容也能获得词面域加分——与 fast 路径的查询扩展对齐。
            if crate::engine::memory_state_machine::state_bias_enabled()
                && !active_whitelist.is_empty()
            {
                let all = self.load_cached().unwrap_or_default();
                let mut bridge_text = String::new();
                for m in all.iter() {
                    if active_whitelist.contains(&m.id) {
                        bridge_text.push_str(&m.content);
                        bridge_text.push(' ');
                    }
                }
                let mut seen: std::collections::HashSet<String> =
                    query_tokens.iter().cloned().collect();
                for w in tokenize_query(&bridge_text) {
                    if seen.insert(w.clone()) {
                        query_tokens.push(w);
                    }
                }
                if query_tokens.len() > 32 {
                    query_tokens.truncate(32);
                }
            }
            if !query_tokens.is_empty() && !memories.is_empty() {
                // 候选池内 DF：查询 token 在多少候选 content 中出现（词边界匹配，与 fast 路一致）
                //
                // ★ 2026-10-30（性能回归修复）：把「DF 统计」与下方「词面域重合分」
                //   合并为**同一趟**，并把逐词 `contains_word` 换成一次
                //   `count_word_occurrences`（同源判定，另有单测锁定）。
                //   修前是"每词全库扫一遍"再"每候选再扫全部词"：96k 候选上实测
                //   df=1.04s + lex=1.70s；合并后只剩一趟（约 1.0s）。
                //   语义不变：DF 只依赖候选集合，词面域分只依赖 DF 与命中与否。
                let n_words = query_tokens.len();
                let n_cand = memories.len();
                let mut counts: Vec<u32> = vec![0; n_cand * n_words];
                let mut doc_freq: Vec<usize> = vec![0; n_words];
                for (i, m) in memories.iter().enumerate() {
                    // v0.9.7 修复（GLOBAL_CODE_REVIEW_REPORT P1 并发「取消标志内存序不一致」）：
                    //   根因：同一 cancel 标志的其他 4 处检查点（:3047/:3510/:3631/:3917）均用 Acquire，
                    //         写入端为 Release（v1_api.rs:1812/:1953），唯此处用 Relaxed——
                    //         不构成 Release/Acquire 配对，理论上无法保证看到取消前的写入可见性，
                    //         在弱内存序平台（ARM）存在读到过期值的风险，导致取消响应延迟或失效。
                    //   修复：统一为 Acquire，与全仓其余检查点及写入端配对。
                    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
                        return Err(PersistenceError::Other("enrich_cancelled".to_string()));
                    }
                    let document = self.recall_document(m);
                    let base = i * n_words;
                    for (j, w) in query_tokens.iter().enumerate() {
                        let c = count_word_occurrences(&document.normalized_content, w);
                        if c > 0 {
                            counts[base + j] = c as u32;
                            doc_freq[j] += 1;
                        }
                    }
                }
                let __d_df = __d0.elapsed();
                let n_docs = n_cand as f32;
                // 词面域重合分：命中 token 的平滑 IDF 累加
                let lex_domain: Vec<f32> = (0..n_cand)
                    .map(|i| {
                        let base = i * n_words;
                        let mut sum = 0.0f32;
                        for j in 0..n_words {
                            if counts[base + j] > 0 {
                                let df = doc_freq[j] as f32;
                                sum += ((n_docs + 1.0) / (df + 1.0)).ln();
                            }
                        }
                        sum
                    })
                    .collect();
                let lex_max = lex_domain.iter().copied().fold(0.0f32, f32::max);
                // 临时分段诊断（LRC_TIMING=1）：定位深路剩余耗时归属
                if std::env::var("LRC_TIMING")
                    .map(|v| v == "1")
                    .unwrap_or(false)
                {
                    eprintln!(
                        "[LRC·计时] deep 明细 候选={} clone+score={:.3}s df={:.3}s lex={:.3}s",
                        memories.len(),
                        __d_score.as_secs_f64(),
                        __d_df.as_secs_f64(),
                        __d0.elapsed().as_secs_f64()
                    );
                }
                // 阶段D 审计：词面域是否回退纯余弦
                trace_lex_max = lex_max;
                // 融合：仅在有词面重合时生效；候选池与查询零重合（如纯英文 query 对中文库）回退纯余弦
                if lex_max > 0.0 {
                    for (s, lex) in scores.iter_mut().zip(lex_domain.iter()) {
                        *s += lex_domain_weight * (lex / lex_max);
                    }
                } else {
                    trace_lex_fallback = true;
                }
            }
        }

        // LRC 内置道体状态机·活性偏置（与 fast 路径一致）：
        // 即便查询措辞与活跃记忆无词面重叠，也按激活强度给加分，
        // 让"近期在想什么"对 deep 检索同样生效，保持双路径行为一致。
        if crate::engine::memory_state_machine::state_bias_enabled() && !memories.is_empty() {
            let active_map: std::collections::HashMap<String, f32> = self
                .memory_state_machine
                .read()
                .unwrap()
                .active_context(usize::MAX)
                .into_iter()
                .collect();
            for (m, s) in memories.iter().zip(scores.iter_mut()) {
                let activation = active_map.get(&m.id).copied().unwrap_or(0.0);
                if activation > 0.0 {
                    *s += (activation * 0.25).min(0.25);
                }
            }
        }

        // ★ 事件一致性加成（v0.9.12；`LRC_DEEP_COHERENCE=1` 开，**默认关**）
        //
        // ## 实测依据（LongMemEval oracle；库=306 / top_k=100；18 实例 / 354 条 gold）
        //
        // 分题型 R_sim：single-session-preference **0.227**（其余类型 0.55~0.76）
        // ——**低于随机基线 0.327**。逐例定位最差的一条（`07b6f563`，R_sim = 1/14）：
        //   · 问题「Can you suggest some useful accessories for my phone?」
        //   · 该例 14 条 gold **全部落在同一个 `event_id` 组**（组内 13 条，覆盖 13/14）；
        //   · 但返回的 top-5 是「沟通工作坊 / 明信片清单 / 台式配件 / 索尼相机」
        //     ⇒ 逐条相似度的尺子**看不见"这一簇整体相关"**，整簇被压到 100 名之外。
        //
        // ## 机理
        //
        // AML 的 gold 单位常常是**一次会话里的一簇证据**。簇内每一条单看都可能
        // 词面/语义都不够像，于是整簇一起沉底。相似度路径天生看不见"簇"。
        //
        // ## 做法（保守：只上浮、绝不删除；只抬到簇内已有水位）
        //
        // 1. 按 `event_id` 分组（无 `event_id` 者不参与）；
        // 2. 取组内**分数最高 3 条的均值**作为该簇的"目标水位"；
        // 3. 组内成员按 α 向目标水位抬升：`s += α · max(0, 水位 − s)`。
        //
        // ⇒ ① 只抬到簇内**已有成员**的水位、不越过（不凭空造高分）；
        //   限 `2..=32` 条以防火山式巨簇被整体抬飞。默认关 ⇒ 未启用时逐字节一致。
        //
        // ⚠️ 曾试过并**被实测否证**的加项（2026-10-10，勿再试）：
        //   按"该会话有多少成员进了候选池 ÷ 该会话全库长度"给整簇统一加成
        //   （`LRC_DEEP_COHERENCE_COVER`，γ）。实测同一批库：γ=0 → R_sim 0.7486，
        //   γ=0.15 → **0.6977**，γ=0.30 → **0.6638**（**单调变差**）。
        //   根因：deep 候选池是 `top_k×2=200` 而全库仅 306 ⇒ 26 个会话里
        //   **绝大多数都"近乎全覆盖"**，该分值几乎不携带区分度，只是把分数整体抬平、
        //   破坏了原本的排序 ⇒ 净损失。**就"池内成员数"这一路，到此为止。**
        let coherence_on = std::env::var("LRC_DEEP_COHERENCE")
            .map(|v| v == "1")
            .unwrap_or(false);
        if coherence_on && !memories.is_empty() {
            let alpha: f32 = std::env::var("LRC_DEEP_COHERENCE_ALPHA")
                .ok()
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| (0.0..=1.0).contains(v))
                .unwrap_or(0.6);
            let mut groups: std::collections::HashMap<&str, Vec<usize>> =
                std::collections::HashMap::new();
            for (i, m) in memories.iter().enumerate() {
                if let Some(eid) = m.event_id.as_deref() {
                    groups.entry(eid).or_default().push(i);
                }
            }
            for idxs in groups.into_values() {
                if idxs.len() < 2 || idxs.len() > 32 {
                    continue;
                }
                let mut tops: Vec<f32> = idxs.iter().map(|&i| scores[i]).collect();
                tops.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
                // 水位 = 组内分数最高 **3** 条的均值。（K 已标定：实测 K=1 → 0.7486、
                // K=3 → 0.7486、K=5 → 0.7401 ⇒ 取 3 已在最优；K=1 是最激进的
                // "簇完成"（整簇抬到簇内最好那条的水平），并未更好。）
                let take = tops.len().min(3);
                let target = tops.iter().take(take).sum::<f32>() / take as f32;
                for &i in &idxs {
                    let gap = target - scores[i];
                    if gap > 0.0 {
                        scores[i] += alpha * gap;
                    }
                }
            }
        }

        // 7. 按分数排序并截取 top_k
        let mut scored: Vec<(usize, f32)> = (0..memories.len()).map(|i| (i, scores[i])).collect();

        // P1-9（2026-10-30）：生命周期衰减（**默认关闭**，`LRC_LIFECYCLE_DECAY=1` 启用）。
        // 只乘 score、不改变候选集 ⇒ 与索引召回改造可分离、可单独 A/B。
        // 同一请求内共用一次 `now_ms`，保证排序确定（不随扫描过程中时间推进漂移）。
        if crate::lifecycle::decay_enabled() {
            let now = crate::lifecycle::now_ms();
            for (idx, score) in scored.iter_mut() {
                *score *= self
                    .lifecycle
                    .read()
                    .unwrap()
                    .decay_factor(&memories[*idx].id, now);
            }
        }

        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        // LRC 内置道体状态机·道体再次校验（deep 回归验证层）：
        // 与 fast 路径同语义——联想扩散（词面域锚点扩展）拉进候选的记忆，
        // 必须在输出前验证与原查询的共鸣。活跃记忆白名单是联想锚点本身，
        // 不参与校验（它们代表近期语境，保留是设计意图）。
        //
        // 门控放宽（与 fast 路口径对齐）：
        //   仅「存在活跃白名单」时校验，会让深路在无近期语境的普通检索中
        //   完全跳过校验。此时任何"同卦但零词面重合"的发散噪声（仅因洛书
        //   同卦被 ROI 选中的远端记忆）都会被深路注入，并借 RRF 名次加分
        //   压过 fast 路的真实命中。
        //   故当词面域确有锚点（`trace_lex_max > 0`：查询与候选池存在词面
        //   重合）时一并启用校验；查询与全池零词面重合（纯语义检索，
        //   `trace_lex_max == 0`）时保持关闭，以免误伤"词不相邻而义相邻"的召回。
        let recheck_active = !active_whitelist.is_empty() || trace_lex_max > 0.0;
        // ★ S6（2026-11-02）：再次校验 + 生命周期 + 去重合并为**一次有界遍历**。
        //   修前校验对深路候选池**全量**执行（20k 库实测单轮剔除 1.5 万条，
        //   每次要做「原查询词 + 桥词」次 `contains_word`），而最终只需要 top_k 条
        //   ⇒ 边过滤边收满 top_k 即停，输出与"全量过滤后取前 top_k"逐条一致。
        let original_tokens: Vec<String> = if recheck_active {
            tokenize_query(query)
        } else {
            Vec::new()
        };
        let bridge_words: Vec<String> = if recheck_active {
            let all = self.load_cached().unwrap_or_default();
            let mut bridge_text = String::new();
            for m in all.iter() {
                if active_whitelist.contains(&m.id) {
                    bridge_text.push_str(&m.content);
                    bridge_text.push(' ');
                }
            }
            tokenize_query(&bridge_text)
        } else {
            Vec::new()
        };
        let mut rejected: usize = 0;
        // 收集回归证据：索引 → 证据标签（供联想链输出可观测）
        let mut evidence_by_idx: std::collections::HashMap<usize, String> =
            std::collections::HashMap::new();
        let mut seen_content: std::collections::HashSet<String> = std::collections::HashSet::new();
        let top_k = filter.top_k.min(scored.len());
        let mut top_indices: Vec<usize> = Vec::with_capacity(top_k);
        for (i, _) in scored.iter() {
            let i = *i;
            // S3.5：被抑制/被取代的记忆**不得出现**在结果里（此前只做分数衰减）
            if !self.lifecycle_allows(&memories[i].id) {
                continue;
            }
            if recheck_active {
                use crate::engine::memory_state_machine::regression_recheck;
                let m = &memories[i];
                // 白名单活跃记忆：联想锚点，直接保留
                if active_whitelist.contains(&m.id) {
                    evidence_by_idx.insert(i, "活跃锚点".to_string());
                } else {
                    // ★ 2026-10-30（性能回归修复）：改用缓存正文，避免逐候选小写化分配
                    let content_lower = self.recall_document(m).normalized_content;
                    let original_overlap = original_tokens
                        .iter()
                        .filter(|w| contains_word(&content_lower, w))
                        .count();
                    let bridge_hits = bridge_words
                        .iter()
                        .filter(|w| contains_word(&content_lower, w))
                        .count();
                    let tag_hits = m
                        .tags
                        .iter()
                        .filter(|t| {
                            // 与快路同口径：只在含大写时才分配小写副本
                            let lowered;
                            let tag_text: &str = if t.chars().any(char::is_uppercase) {
                                lowered = t.to_lowercase();
                                lowered.as_str()
                            } else {
                                t.as_str()
                            };
                            original_tokens.iter().any(|w| tag_text.contains(w))
                        })
                        .count();
                    // P5（判据同源）：把召回阶段算出的**纯语义余弦**作为第五证据传入。
                    // 此前这里恒传 None ⇒ 验收只有词面判据，语义候选存活率被锁到 3~23%。
                    let verdict = regression_recheck(
                        original_overlap,
                        bridge_hits,
                        tag_hits,
                        None,
                        semantic_sims.get(i).copied(),
                    );
                    if !verdict.keep {
                        rejected += 1;
                        continue;
                    }
                    evidence_by_idx.insert(i, verdict.evidence.to_string());
                }
            }
            // v0.5.4 P2-12 修复：按 content 去重，保留匹配度最高的那条
            let content_key = memories[i].content.trim().to_lowercase();
            if !seen_content.insert(content_key) {
                continue;
            }
            top_indices.push(i);
            if top_indices.len() >= top_k {
                break;
            }
        }
        if rejected > 0 {
            eprintln!("[LRC-STATE] deep 道体再次校验剔除 {} 条发散噪声", rejected);
        }
        // 将证据映射到最终输出的记忆 id（只覆盖被返回的结果集）
        // 用 `extend` 而非重新赋值：初始为空表，语义等价，且避免"赋值后未读"警告。
        deep_evidence.extend(top_indices.iter().filter_map(|&i| {
            evidence_by_idx
                .get(&i)
                .map(|e| (memories[i].id.clone(), e.clone()))
        }));

        memories = top_indices.iter().map(|&i| memories[i].clone()).collect();
        scores = top_indices.iter().map(|&i| scores[i]).collect();

        // 8. 深度检索保持只读，不在搜索请求中更新访问时间或写回磁盘。
        // 这样可避免 ML 模式下全量清空并逐条重写 memories.json 导致请求超时。

        // 阶段D 可观测性：LRC_DEEP_TRACE=1 输出审计行（默认关闭，生产零开销）
        if deep_trace {
            let top1 = memories.first();
            eprintln!(
                "[LRC-DEEP-TRACE] {}",
                serde_json::json!({
                    "query": query.chars().take(60).collect::<String>(),
                    "query_bagua": query_bagua,
                    "depth": depth,
                    "top_k": filter.top_k,
                    "recall": {
                        "bagua_pruned_candidates": trace_candidates,
                        "roi_matched": trace_roi,
                        "lex_max": trace_lex_max,
                        "lex_fallback": trace_lex_fallback,
                        "lex_weight": lex_domain_weight,
                    },
                    "top1": top1.map(|m| {
                        serde_json::json!({
                            "id": m.id,
                            "source": m.source,
                            "project": m.project,
                            "bagua": m.bagua_index,
                            "preview_gua": m.daoti_preview_gua,
                            "score": scores.first().copied().unwrap_or(0.0),
                            "preview": m.content.chars().take(80).collect::<String>(),
                        })
                    }),
                })
            );
        }

        self.dao_metrics.record_recall();

        // 质量反馈闭环：记录合成记忆被检索命中的相关性
        for (mem, score) in memories.iter().zip(scores.iter()) {
            if mem.memory_type == MemoryType::Synthesis {
                self.synthesis_journal
                    .read()
                    .unwrap()
                    .record_hit(&mem.id, *score);
            }
        }

        // P7 主动发现（PREREG §3.1 D3）：只读检索不得写回任何状态，与快路径同款。
        // 深路径的写入面更广（指标、合成命中日志、状态机激活、合成预标记），
        // 被主动发现调用时会同时污染排序输入与后台任务调度，故必须同样提前返回。
        if filter.read_only {
            return Ok(RecallResult {
                memories,
                scores,
                total: total_count,
                regression_evidence: deep_evidence,
            });
        }

        // LRC 内置道体状态机：激活本次召回的记忆、记录联想轨迹并持久化。
        // 这样下一次检索可感知"近期在想什么"，让信息从"查询依赖"变为"上下文依赖"。
        // ★ 2026-11-05：读路径只入队，由调用方在释放读锁后 flush（见
        //   `pending_recall_effects` 的文档）。
        self.queue_activation(&memories, &scores);

        // 生命周期：记录本次命中（只改内存，不触发整库重写）。
        // 位于 read_only 提前返回之后，遵守"只读检索零状态写回"承诺。
        self.queue_lifecycle_hits(&memories);

        // v0.5.4 检索后合成标记移出关键路径：由后台运行
        if memories.len()
            >= self
                .synthesis_min_cluster
                .load(std::sync::atomic::Ordering::Acquire)
        {
            // v0.8.48 P0 修复：原子写入，Release 语义确保此前的写操作对执行合成的线程可见
            self.synthesis_pending
                .store(true, std::sync::atomic::Ordering::Release);
        }

        Ok(RecallResult {
            memories,
            scores,
            total: total_count,
            regression_evidence: deep_evidence,
        })
    }
    /// 将召回结果写入内置道体状态机的活性与联想轨迹。
    fn populate_state(&self, memories: &[(String, f32)]) -> Result<(), PersistenceError> {
        let mut previous = None;
        for (id, score) in memories.iter() {
            self.memory_state_machine
                .write()
                .unwrap()
                .transition(previous, id, *score, 1);
            previous = Some(id.as_str());
        }
        self.persistence
            .save_memory_state(&self.memory_state_machine.read_recover().snapshot())
    }

    /// LRC 内置道体状态机·激活快照：
    /// 激活本次召回的记忆、记录联想轨迹并持久化。
    /// 快照写入失败不阻塞检索："记忆活性"是增强项，不应影响主路径。
    fn bake_activation(&self, memories: &[(String, f32)]) {
        for (id, score) in memories.iter() {
            self.memory_state_machine
                .write()
                .unwrap()
                .activate(id, *score);
        }
        if !memories.is_empty() {
            let _ = self.populate_state(memories);
        }
    }

    /// 读路径：把"激活 + 转移"追加到待写回队列（**不触碰共享可变状态**）。
    ///
    /// 语义与 [`Self::bake_activation`] 完全一致，只是延后到
    /// [`Self::flush_recall_side_effects`] 在写锁下执行。
    fn queue_activation(&self, memories: &[Memory], scores: &[f32]) {
        if memories.is_empty() {
            return;
        }
        let batch: Vec<(String, f32)> = memories
            .iter()
            .zip(scores.iter())
            .map(|(m, s)| (m.id.clone(), *s))
            .collect();
        let mut queue = self.pending_recall_effects.lock_recover();
        // ★ 上限保护（审查 P2-3）：后台 flusher 用 `try_write`，长读持续时可能
        //   长期拿不到写锁 ⇒ 队列无界增长。满时丢弃**最旧**批次（激活是"最近"
        //   语义，旧批次价值最低），与 `pending_audit` 同口径。
        if queue.len() >= PENDING_RECALL_EFFECTS_CAP {
            queue.remove(0);
        }
        queue.push(RecallSideEffect::Activation { memories: batch });
    }

    /// 读路径：把生命周期命中追加到待写回队列（语义同 [`Self::record_lifecycle_hits`]）。
    fn queue_lifecycle_hits(&self, memories: &[Memory]) {
        if !crate::lifecycle::hits_enabled() || memories.is_empty() {
            return;
        }
        let ids: Vec<String> = memories.iter().map(|m| m.id.clone()).collect();
        let mut queue = self.pending_recall_effects.lock_recover();
        if queue.len() >= PENDING_RECALL_EFFECTS_CAP {
            queue.remove(0);
        }
        queue.push(RecallSideEffect::LifecycleHits { ids });
    }

    /// 应用读路径累积的状态写回。
    ///
    /// # 调用契约（审查 P1-1 修正）
    ///
    /// 本方法**可在读锁下调用**（`recall` / `trapezoid_focus_recall` 即如此），
    /// 因为：
    ///   · `pending_recall_effects` 用 `Mutex::take` 原子取走，同一批次不会被重复应用；
    ///   · `bake_activation` 内部对状态机是**读-改-写**（`write()` 串行），
    ///     并发读者不会互相覆盖；
    ///   · `save_memory_state` 写的是**完整快照**（非增量），后写胜出仍是完整状态。
    /// 代价：并发 flush 时 `trail` 的转移顺序由交错决定（"最近激活"语义可接受），
    /// 且可能重复写同一文件（性能浪费，非正确性问题）。
    ///
    /// 返回实际应用的批次数（0 表示无待写回，调用方可据此跳过写锁）。
    pub fn flush_recall_side_effects(&self) -> usize {
        let effects: Vec<RecallSideEffect> = {
            let mut queue = self.pending_recall_effects.lock_recover();
            if queue.is_empty() {
                return 0;
            }
            std::mem::take(&mut *queue)
        };
        let applied = effects.len();
        for effect in effects {
            match effect {
                RecallSideEffect::Activation { memories } => {
                    self.bake_activation(&memories);
                }
                RecallSideEffect::LifecycleHits { ids } => {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    let mut changed = false;
                    for id in &ids {
                        if self.lifecycle.write_recover().touch(id, now_ms) {
                            changed = true;
                        }
                    }
                    if changed {
                        self.lifecycle_dirty
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                }
                RecallSideEffect::GraphEdges { pending } => {
                    if let Some(graph) = self.graph_store.write_recover().as_mut() {
                        graph.add_edges_batch_deferred(&pending);
                    }
                }
            }
        }
        applied
    }

    /// 是否存在待写回的读路径副作用（供调用方决定是否需要取写锁）。
    pub fn has_pending_recall_effects(&self) -> bool {
        !self.pending_recall_effects.lock_recover().is_empty()
    }

    /// 读路径：把审计事件追加到待写队列（**不触碰 `audit_trail`**）。
    ///
    /// 语义与 `audit_trail.record` 一致，只是延后到
    /// [`Self::flush_pending_audit`] 在写锁下执行。
    pub fn queue_audit(
        &self,
        event_type: AuditEventType,
        description: String,
        reason: String,
        affected_memory_ids: Vec<String>,
        metadata: std::collections::HashMap<String, String>,
    ) {
        let mut queue = self.pending_audit.lock_recover();
        if queue.len() >= PENDING_AUDIT_CAP {
            // 防御：后台长期拿不到锁时不无限增长；丢弃最旧一条并告警。
            queue.remove(0);
            eprintln!(
                "[LRC·审计] 待写队列已达上限 {}，丢弃最旧一条（后台 flush 落后）",
                PENDING_AUDIT_CAP
            );
        }
        queue.push(PendingAuditEvent {
            event_type,
            description,
            reason,
            affected_memory_ids,
            metadata,
        });
    }

    /// 应用待写审计事件（**必须在写锁下调用**）。返回实际写入条数。
    pub fn flush_pending_audit(&self) -> usize {
        let events: Vec<PendingAuditEvent> = {
            let mut queue = self.pending_audit.lock_recover();
            if queue.is_empty() {
                return 0;
            }
            std::mem::take(&mut *queue)
        };
        let count = events.len();
        for event in events {
            self.audit_trail.write_recover().record(
                event.event_type,
                event.description,
                event.reason,
                event.affected_memory_ids,
                event.metadata,
            );
        }
        count
    }

    /// 是否存在待写审计事件。
    pub fn has_pending_audit(&self) -> bool {
        !self.pending_audit.lock_recover().is_empty()
    }

    /// 联想确认（v0.9.7：用户在联想探索中点击"就是这个"）。
    ///
    /// 用户确认某条记忆与当前意图相关：以最高激活强度（1.0）写入道体
    /// 状态机活跃锚点并持久化，下次联想/检索时该记忆优先呈现。
    /// 返回 Ok(true) 表示记忆存在且已确认；Ok(false) 表示记忆不存在。
    pub fn confirm_memory(&self, memory_id: &str) -> Result<bool, PersistenceError> {
        // 写者互斥由外层 `RwLock` 写锁保证（`SharedStore` 层）。
        let exists = self
            .load_cached()?
            .iter()
            .any(|m| m.id == memory_id && !m.is_expired());
        if !exists {
            return Ok(false);
        }
        // 用户显式确认 = 最高激活强度；轨迹记录一次确认转移并持久化快照
        self.memory_state_machine
            .write()
            .unwrap()
            .activate(memory_id, 1.0);
        self.memory_state_machine
            .write()
            .unwrap()
            .transition(None, memory_id, 1.0, 1);
        let _ = self
            .persistence
            .save_memory_state(&self.memory_state_machine.read_recover().snapshot());
        Ok(true)
    }

    /// 语义稠密检索（第三路）：对**全库合格候选**按 bge 句向量余弦排序。
    ///
    /// # 为什么必须是"全库"而不是"深路候选池内重排"
    ///
    /// 深路（`trapezoid_focus_recall`）的候选池先经八卦环形距离与 ROI 几何聚焦，
    /// 而这两道门**不读语义**（实测打乱字符顺序分类不变）。若语义只做池内重排，
    /// 正确记忆可能**从未进入候选池**——召回上限被几何门锁死，重排再准也无用。
    /// 故本通路独立于深路：只施加与 fast 路同源的**基础过滤**（过期/类型/项目/
    /// 标签/重要性/隐私），然后对全库已索引向量做余弦排序。
    ///
    /// # 诚实降级
    ///
    /// 服务未初始化 / ML 编码器不可用 / 索引为空 ⇒ 返回空结果（`total` 仍如实
    /// 报告合格候选数），调用方据此跳过第三路，行为与未引入本通路时一致。
    #[cfg(feature = "ml")]
    pub fn semantic_recall(
        &self,
        query: &str,
        filter: &RecallFilter,
        top_k: usize,
    ) -> Result<RecallResult, PersistenceError> {
        let Some(service) = crate::semantic_index::service() else {
            return Ok(RecallResult::basic(Vec::new(), Vec::new(), 0));
        };
        if !service.is_ready() || top_k == 0 {
            return Ok(RecallResult::basic(Vec::new(), Vec::new(), 0));
        }
        let all_memories = self.load_cached()?;
        let privacy_ctx = filter.privacy_context.clone();
        // 过滤口径与 `recall_with_cancel` 的候选过滤**逐条一致**（隐私红线同源）。
        let candidates: Vec<&Memory> = all_memories
            .iter()
            .map(|m| m.as_ref())
            .filter(|m| !m.is_expired())
            .filter(|m| {
                if let Some(ref mt) = filter.memory_type {
                    if m.memory_type != *mt {
                        return false;
                    }
                }
                if let Some(ref proj) = filter.project {
                    if m.project.as_deref() != Some(proj.as_str()) {
                        return false;
                    }
                }
                if !filter.tags.is_empty() && !filter.tags.iter().any(|t| m.tags.contains(t)) {
                    return false;
                }
                if let Some(min_imp) = filter.min_importance {
                    if m.importance < min_imp {
                        return false;
                    }
                }
                is_visible(m, &privacy_ctx)
            })
            .collect();
        let total = candidates.len();
        let Some(hits) = service.search(query, &candidates, top_k) else {
            return Ok(RecallResult::basic(Vec::new(), Vec::new(), total));
        };
        let by_id: std::collections::HashMap<&str, &Memory> =
            candidates.iter().map(|m| (m.id.as_str(), *m)).collect();
        let mut memories = Vec::with_capacity(hits.len());
        let mut scores = Vec::with_capacity(hits.len());
        for (id, score) in hits {
            if let Some(memory) = by_id.get(id.as_str()) {
                memories.push((*memory).clone());
                scores.push(score);
            }
        }
        Ok(RecallResult::basic(memories, scores, total))
    }

    /// 非 ml 构建：语义通路恒不可用（返回空结果，调用方回退两路融合）。
    #[cfg(not(feature = "ml"))]
    pub fn semantic_recall(
        &self,
        _query: &str,
        _filter: &RecallFilter,
        _top_k: usize,
    ) -> Result<RecallResult, PersistenceError> {
        Ok(RecallResult::basic(Vec::new(), Vec::new(), 0))
    }

    /// 道枢映射: 道枢·检索 — 记忆召回是系统的核心能力，如道枢之"环中"应对无穷
    /// 语义搜索记忆
    ///
    /// 当前使用文本匹配算法（关键词提取 + 子串匹配 + 词频评分）。
    /// 检索到的记忆会自动更新 `last_accessed` 字段，使衰减模型正确工作。
    pub fn recall(
        &self,
        query: &str,
        filter: &RecallFilter,
    ) -> Result<RecallResult, PersistenceError> {
        let result = self.recall_with_cancel(query, filter, None);
        // ★ 2026-11-05：`&self` 入口立即应用读路径累积的状态写回。
        self.flush_recall_side_effects();
        result
    }

    pub fn recall_with_cancel(
        &self,
        query: &str,
        filter: &RecallFilter,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<RecallResult, PersistenceError> {
        // v0.6.0+ 参赛扩展：探索日志埋点（recall 事件）
        let recall_start = std::time::Instant::now();
        let recall_top_k = filter.top_k;

        let all_memories = self.load_cached()?;
        let total_count = all_memories.iter().filter(|m| !m.is_expired()).count();
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
            return Err(PersistenceError::Other("enrich_cancelled".to_string()));
        }

        // v0.5.4 P1-9 修复：使用智能分词替代 split_whitespace()
        // 对中文文本使用 bigram 分词，解决中文检索精度问题
        let query_lower = query.to_lowercase();
        // 偏好问法：命中时只做类型加分（+0.25），不硬过滤。
        let preference_intent = is_preference_query(&query_lower);
        let query_words: Vec<String> = tokenize_query(query);

        // LRC 内置道体状态机·联想导航（查询扩展）：
        // 把"近期活跃记忆"的内容作为联想桥并入查询词。这样即使本次查询与
        // 目标记忆无词面重叠（如"今天晚饭吃什么" vs "粤菜餐厅牛肉丸"），
        // 活跃记忆中的高频实词也能把相关记忆拉回候选——解决"记忆丢失"。
        // 回归约束：扩展词仅在候选与原查询零词重叠时以封顶加分生效，
        // 且权重低于原查询词，避免发散跑偏。开关 LRC_STATE_BIAS=0 关闭。
        // v0.9.7 精确度修复：explore_pure（联想探索）模式下不做查询扩展，
        // 探索语义完全由原查询主导。
        let (query_words, expansion_boost) =
            if crate::engine::memory_state_machine::state_bias_enabled() && !filter.explore_pure {
                let active_ids = self.memory_state_machine.read_recover().active_ids(8);
                if active_ids.is_empty() {
                    (query_words, Vec::<(String, f32)>::new())
                } else {
                    // 从活跃记忆内容抽取联想桥词（复用全库缓存，避免额外 I/O）
                    let all = self.load_cached().unwrap_or_default();
                    let id_set: std::collections::HashSet<&str> =
                        active_ids.iter().map(|s| s.as_str()).collect();
                    let mut bridge_text = String::new();
                    for m in all.iter() {
                        if id_set.contains(m.id.as_str()) {
                            bridge_text.push_str(&m.content);
                            bridge_text.push(' ');
                        }
                    }
                    let bridge_words: Vec<String> = tokenize_query(&bridge_text);
                    // 扩展词去重（排除已属于原查询的词）
                    let mut seen: std::collections::HashSet<String> =
                        query_words.iter().cloned().collect();
                    let mut expansion_boost: Vec<(String, f32)> = Vec::new();
                    for w in bridge_words {
                        if seen.insert(w.clone()) {
                            expansion_boost.push((w, 0.20));
                        }
                    }
                    // 联想桥词上限：防长活跃记忆稀释原查询主导地位
                    if expansion_boost.len() > 16 {
                        expansion_boost.truncate(16);
                    }
                    let mut merged = query_words;
                    merged.extend(expansion_boost.iter().map(|(w, _)| w.clone()));
                    (merged, expansion_boost)
                }
            } else {
                (query_words, Vec::<(String, f32)>::new())
            };
        let query_word_refs: Vec<&str> = query_words.iter().map(|s| s.as_str()).collect();
        // 原查询词（不含联想桥扩展词）——用于"零词重叠"判断：只有与原查询
        // 完全无重叠的记忆才有资格获得联想桥扩展分，否则仍以原查询分主导。
        // v0.9.7：联想探索设置 regression_query 后，回归校验锚定到该查询
        //（起点记忆主题）而非当前 recall 查询（父记忆内容），
        // 防止多跳扩散的语义随父内容漂移到无关领域。
        let recheck_query: &str = filter.regression_query.as_deref().unwrap_or(query);
        let original_query_words: Vec<String> = tokenize_query(recheck_query);
        let original_query_refs: Vec<&str> =
            original_query_words.iter().map(|s| s.as_str()).collect();

        // 道体再次校验·回归证据收集（memory_id → 证据标签）：
        // 函数级声明，由 scored 块内校验段填充，随 RecallResult 返回
        // 供联想链输出可观测。
        let mut regression_evidence: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        // 用不可变引用评分和排序（只读：不在热路径更新 last_accessed 或同步重写文件）
        let mut __pre_s: f64 = 0.0;
        let mut __prep_s: f64 = 0.0;
        let mut __am_s: f64 = 0.0;
        let mut __loop_s: f64 = 0.0;
        let (memories, scores) = {
            // 过滤记忆
            let privacy_ctx = filter.privacy_context.clone();
            let candidates: Vec<&Memory> = all_memories
                .iter()
                .filter(|m| !m.is_expired())
                .filter(|m| {
                    // 类型过滤
                    if let Some(ref mt) = filter.memory_type {
                        if m.memory_type != *mt {
                            return false;
                        }
                    }
                    // 项目过滤
                    if let Some(ref proj) = filter.project {
                        if m.project.as_deref() != Some(proj.as_str()) {
                            return false;
                        }
                    }
                    // 标签过滤
                    if !filter.tags.is_empty() && !filter.tags.iter().any(|t| m.tags.contains(t)) {
                        return false;
                    }
                    // 重要性过滤
                    if let Some(min_imp) = filter.min_importance {
                        if m.importance < min_imp {
                            return false;
                        }
                    }
                    // 隐私权限过滤（Section 3.3）
                    if !is_visible(m, &privacy_ctx) {
                        return false;
                    }
                    true
                })
                .map(|m| m.as_ref())
                .collect();

            // 计算匹配分数（使用 TF-IDF 加权，替代简单的关键词匹配）
            // TF-IDF 能更好地区分相关和无关记忆，尤其是对于长文本记忆
            // 参考: LongMemEval 基准测试验证了 TF-IDF 在长对话记忆检索中的有效性
            // v0.5.4 P1-9 修复：使用 query_word_refs 替代 query_words，支持 CJK bigram
            // v0.5.5 修复二：使用 contains_word 替代 contains，避免 "cat" 匹配 "category"
            let mut scored: Vec<(f32, &Memory)> = {
                // ========== 第一遍：文本特征（DF / TF / 文档长度 / 整句命中）==========
                //
                // ★ 2026-10-30（性能回归修复，快路 8.5s → 目标 ~3s）：
                //   修前每个候选要为正则化正文做 **"1 次整句匹配 + 原查询词数 + 查询词数"
                //   次全串扫描，且命中后还要再扫一次数词频**（46.7 万条 × 约十余次
                //   ≈ 数十 GB 的字符串扫描）。现改为两遍：
                //     · 第一遍：每条候选只取一次缓存正文，把**词频一次性算出来**并就地
                //       累计 DF、整句命中、文档长度（`counts` 是 N×W 的扁平缓冲，
                //       46.7 万 × 10 × 4B ≈ 19MB，可忽略）；
                //     · 第二遍：只用 `counts` 做算术，**完全不碰正文**。
                //   `count_word_occurrences > 0` 与 `contains_word` 判定同源
                //   （二者都是"CJK 子串 / 英文词边界"），有单测锁定。
                let __t_prep = std::time::Instant::now();
                // 词表 = 查询词 ∪ 原查询词（仅当 regression_query 与 query 不同时才可能多出来）
                let mut count_words: Vec<&str> = query_word_refs.clone();
                let mut orig_slots: Vec<usize> = Vec::with_capacity(original_query_refs.len());
                for w in &original_query_refs {
                    let slot = match count_words.iter().position(|x| x == w) {
                        Some(pos) => pos,
                        None => {
                            count_words.push(w);
                            count_words.len() - 1
                        }
                    };
                    orig_slots.push(slot);
                }
                let n_words = count_words.len();
                let n_cand = candidates.len();

                // ========== S6：候选生成索引化（默认关闭，`LRC_FAST_CANDIDATE_INDEX=1` 启用）==========
                //
                // **为什么**：本循环的成本是"每条候选 × 每个查询词"的全串扫描，实测
                // N=20k 时占 enrich 总耗时 58%（N 从 1k→20k 增长 69×）。库里已有一份由
                // 写路径维护的 `BigramIndex`（term → ids），这里取查询词的 postings 并集
                // 作为**评分候选集**，把全文扫描收缩到"确实含查询词"的记忆上。
                //
                // 裁剪条件与回退语义集中在 [`Self::fast_candidate_slots`]；返回 `None`
                // 时 `active` 即全量候选，统计口径与改造前完全一致。
                //
                // ⚠ 分数的**等价性**要求 BM25 的两个全局统计量（`n_docs`、`avgdl`）
                // 仍按**全量候选**计算——它们不是"候选集内统计"，而是语料统计。
                // 若按裁剪集算，所有候选的 IDF 与长度归一都会漂移，top-k 边界于是
                // 改变（实测 20k 库上结果集合平均 Jaccard 只有 0.88，最小的仅 0.72）。
                // 因此这里的三处口径固定为：
                //   · `doc_freq` 在裁剪集上统计——**等价于全量**：被裁掉的候选对
                //     每个查询词的命中数恒为 0（索引是打分口径的超集，见
                //     `MemoryStoreCache::recall_reachable_terms`）；
                //   · `n_docs` 与 `avgdl` 仍取全量（avgdl 只多取一次缓存的文档长度）；
                //   · 打分循环仍遍历**全部候选**（元数据分/零命中填充不能被裁掉），
                //     只是未命中者的词频恒为 0，省掉的是全文扫描而不是候选本身。
                let active: Option<Vec<usize>> = self.fast_candidate_slots(
                    &candidates,
                    &count_words,
                    query_word_refs.len(),
                    filter.top_k,
                );
                let pruned = active.is_some();
                let n_active = active.as_ref().map_or(n_cand, |slots| slots.len());
                // 裁剪时建立"候选下标 → 分数槽位"的反查表；未裁剪时槽位就是下标
                let slot_of: Option<Vec<usize>> = active.as_ref().map(|slots| {
                    let mut map = vec![usize::MAX; n_cand];
                    for (slot, &candidate_index) in slots.iter().enumerate() {
                        map[candidate_index] = slot;
                    }
                    map
                });
                let mut counts: Vec<u32> = vec![0; n_active * n_words];
                let mut token_counts: Vec<u32> = vec![0; n_cand];
                let mut exact: Vec<bool> = vec![false; n_active];
                let mut doc_freq: Vec<usize> = vec![0; n_words];
                let mut total_tokens: usize = 0;
                // (1) 裁剪时先补齐**全量**文档长度（avgdl 的分母必须与全量同源）。
                //     命中文本特征缓存时这是 O(1)；未命中才会分词——而全量路径本来
                //     也要为每条候选分词一次，故不构成新的成本。
                if pruned {
                    for (i, m) in candidates.iter().enumerate() {
                        if cancel
                            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
                        {
                            return Err(PersistenceError::Other("enrich_cancelled".to_string()));
                        }
                        let token_count = self.recall_document(m).token_count;
                        total_tokens += token_count;
                        token_counts[i] = token_count as u32;
                    }
                }
                // (2) 内容统计只扫需要打分的候选（未裁剪时即全量）
                let scan_len = n_active;
                for slot in 0..scan_len {
                    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
                        return Err(PersistenceError::Other("enrich_cancelled".to_string()));
                    }
                    let candidate_index = active.as_ref().map_or(slot, |slots| slots[slot]);
                    let m = candidates[candidate_index];
                    let document = self.recall_document(m);
                    if !pruned {
                        total_tokens += document.token_count;
                        token_counts[candidate_index] = document.token_count as u32;
                    }
                    let content_lower = &document.normalized_content;
                    exact[slot] = content_lower.contains(&query_lower);
                    let base = slot * n_words;
                    for (j, word) in count_words.iter().enumerate() {
                        // v0.5.5 修复二：词边界计数替代子串匹配
                        let c = count_word_occurrences(content_lower, word);
                        if c > 0 {
                            counts[base + j] = c as u32;
                            doc_freq[j] += 1;
                        }
                    }
                }

                // 计算 IDF（逆文档频率）: 稀有词获得更高权重
                //
                // S6：`doc_freq` 在裁剪集上统计，但因被裁候选的词频恒为 0，
                // 其值**等于**全量统计；`n_docs` 保持全量口径（见上方注释）。
                let n_docs = n_cand.max(1) as f32;
                let idf: Vec<f32> = doc_freq.iter().map(|df| bm25_idf(n_docs, *df)).collect();

                // v0.8.50 BM25 检索质量修复：候选集合平均文档长度（token 数），
                // 供 BM25 饱和归一使用。复用第一遍统计的总 token 数（结果逐位相同）。
                // S6：分母恒为**全量候选数**（avgdl 是语料统计，不是裁剪集统计）。
                let avgdl: f32 = total_tokens as f32 / n_cand.max(1) as f32;

                // 桥词权重（按词表槽位）：非扩展词为 1.0
                let word_weights: Vec<f32> = count_words
                    .iter()
                    .map(|w| {
                        expansion_boost
                            .iter()
                            .find(|(bw, _)| bw.as_str() == *w)
                            .map(|(_, wt)| *wt)
                            .unwrap_or(1.0)
                    })
                    .collect();

                if std::env::var("LRC_TIMING")
                    .map(|v| v == "1")
                    .unwrap_or(false)
                {
                    eprintln!(
                        "[LRC·计时] recall 预处理 候选={} 评分候选={} 裁剪={} 词数={} 前置={:.3}s 合计={:.3}s",
                        n_cand,
                        n_active,
                        pruned as u8,
                        query_word_refs.len(),
                        __t_prep.duration_since(recall_start).as_secs_f64(),
                        __t_prep.elapsed().as_secs_f64()
                    );
                }
                __pre_s = __t_prep.duration_since(recall_start).as_secs_f64();
                __prep_s = __t_prep.elapsed().as_secs_f64();

                // LRC 内置道体状态机·活性偏置：
                // 将"近期活跃记忆"预构建为 id->激活强度 映射，供后续逐候选 O(1) 查询，
                // 避免在 N×M 打分循环中反复构造活跃列表。
                // ★ S6 实测根因（2026-11-02）：`state_bias_enabled()` 内部是
                //   `std::env::var`（Windows 上每次要遍历整个环境块，实测约 30µs）。
                //   它原先写在**逐候选**的分支条件里 ⇒ 20k 库上每轮检索白付
                //   0.6~0.8s（占快路的 85%）。环境变量在进程生命周期内不变，
                //   必须在循环外取值一次。
                let state_bias_on = crate::engine::memory_state_machine::state_bias_enabled()
                    && !filter.explore_pure;
                let __t_am = std::time::Instant::now();
                let active_map: std::collections::HashMap<String, f32> = self
                    .memory_state_machine
                    .read()
                    .unwrap()
                    .active_context(usize::MAX)
                    .into_iter()
                    .collect();
                __am_s = __t_am.elapsed().as_secs_f64();
                let __t_loop = std::time::Instant::now();

                let scored_inner: Vec<(f32, &Memory)> = candidates
                    .iter()
                    .enumerate()
                    .map(|(candidate_index, m)| {
                        let m = *m;
                        if cancel
                            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
                        {
                            return (0.0, m);
                        }
                        // ★ 2026-10-30：正文扫描已在第一遍完成，这里只做算术。
                        // S6：未命中任何查询词的候选仍参与打分（元数据分/零命中填充），
                        // 它们的词频恒为 0，故只需把槽位指向"无内容统计"。
                        let content_slot = slot_of
                            .as_ref()
                            .map_or(candidate_index, |map| map[candidate_index]);
                        let content_hit = content_slot != usize::MAX;
                        let base = if content_hit {
                            content_slot * n_words
                        } else {
                            0
                        };
                        let mut score: f32 = 0.0;

                        // 完全匹配加分（精确匹配整句查询时额外加分）
                        if content_hit && exact[content_slot] {
                            score += 0.4;
                        }
                        // TF-IDF 词匹配加分（替代原 0.1/词的固定权重）
                        // 对每个查询词，计算其在当前记忆中的词频（TF），乘以 IDF
                        // 归一化 TF：除以文档长度（token 数），避免长文本获得不合理的
                        // 高分。短文档中关键词密度更高，应获得加权。
                        // v0.5.4 P1-9 修复：使用 doc_token_count 替代 split_whitespace().count()
                        // 对 CJK 文本基于 bigram 数量计算文档长度
                        // v0.5.5 修复二：使用 contains_word + count_word_occurrences
                        // 替代 contains + matches().count()，避免子串误匹配
                        let doc_len = token_counts[candidate_index] as f32;
                        // 原查询词重叠计数：>0 表示该记忆本就与查询直接相关，
                        // 此时扩展词不应加分（原查询主导，防发散稀释）。
                        let original_overlap: usize = if content_hit {
                            orig_slots
                                .iter()
                                .filter(|&&word_slot| counts[base + word_slot] > 0)
                                .count()
                        } else {
                            0
                        };
                        for (j, _word) in query_word_refs.iter().enumerate() {
                            let tf = if content_hit {
                                counts[base + j] as f32
                            } else {
                                0.0
                            };
                            if tf > 0.0 {
                                // 联想桥扩展词的权重（0.20）；原查询词权重为 1.0。
                                // 回归约束：仅当该记忆与原查询零重叠时才给扩展分——
                                // 扩展词只负责把"孤立但相关"的记忆拉进候选，
                                // 已经与原查询直接匹配的记忆不需要联想桥。
                                let expansion_weight = word_weights[j];
                                if expansion_weight < 1.0 && original_overlap > 0 {
                                    continue;
                                }
                                let idf_val = idf[j];
                                // v0.8.50 BM25 检索质量修复：以 BM25 TF 饱和项替代线性
                                // (词频/文档长度) 归一。长文档不再因 doc_len 线性放大而稀释
                                // 精确短语命中，短文档关键词密度收益保留；参数取 Lucene/ES
                                // 默认 k1=1.2、b=0.75。
                                score += expansion_weight * idf_val * tf * (BM25_K1 + 1.0)
                                    / (tf + BM25_K1 * (1.0 - BM25_B + BM25_B * doc_len / avgdl));
                            }
                        }

                        // 标签匹配加分（标签是用户主动标注的元数据，具有高信息量）
                        // v0.5.4 P1-9 修复：使用 query_word_refs 支持中文标签匹配
                        //
                        // ★ S6 实测根因（2026-11-02）：修前每次都 `tag.to_lowercase()`
                        //   ⇒ 每条记忆的每个标签都要分配一个新 String。真实库实测
                        //   标签均值 **77.7 个/条**（最大 5512），20k 候选 × 78 标签 ×
                        //   4~6 个查询词 ≈ 780 万次分配，单轮检索白付 0.5~0.8s。
                        //   这里只在标签**含大写字符**时才分配；否则直接借用原串。
                        //   语义与 `tag.to_lowercase().contains(word)` 完全一致
                        //   （中文不受小写化影响，只有 ASCII 大写需要改写）。
                        for tag in &m.tags {
                            let lowered;
                            let tag_text: &str = if tag.chars().any(char::is_uppercase) {
                                lowered = tag.to_lowercase();
                                lowered.as_str()
                            } else {
                                tag.as_str()
                            };
                            for word in &query_word_refs {
                                if tag_text.contains(word) {
                                    score += 0.15;
                                }
                            }
                        }

                        // 重要性加权（含衰减因子，使用可配置衰减曲线）
                        score += m
                            .decayed_importance_with_config(&self.decay_config.read_recover())
                            * 0.01;

                        // LRC 内置道体状态机·活性偏置：
                        // 仅当该记忆当前处于活跃状态（近期被召回）时，才依据其
                        // 激活强度加一小分。这样"近期在想什么"能温和地影响下一次
                        // 检索，但不会把不相关的高活性记忆顶到前面（因为基础分
                        // 仍是内容匹配主导）。默认开关 LRC_STATE_BIAS=1 启用，
                        // 设 0 可精确回退到旧行为。
                        // v0.9.7：explore_pure（联想探索）模式下跳过，探索排序
                        // 不受"近期语境"牵引。
                        if state_bias_on {
                            let activation = active_map.get(&m.id).copied().unwrap_or(0.0);
                            if activation > 0.0 {
                                // 活性偏置上限 0.25，避免盖过内容匹配主导地位。
                                score += (activation * 0.25).min(0.25);
                            }
                        }

                        // 类型匹配加权
                        //
                        // 偏好问法只做**软加权**，且必须要求该记忆与原查询有词面
                        // 重叠（`original_overlap > 0`）：否则零命中的 preference
                        // 记忆会被整体抬升，挤掉真正相关的条目。
                        if preference_intent
                            && original_overlap > 0
                            && m.memory_type == MemoryType::Preference
                        {
                            score += 0.25;
                        }
                        if (query_lower.contains("决定")
                            || query_lower.contains("选择")
                            || query_lower.contains("decision"))
                            && original_overlap > 0
                            && m.memory_type == MemoryType::Decision
                        {
                            score += 0.2;
                        }

                        // 合成记忆优先返回（置信度加权）
                        if m.memory_type == MemoryType::Synthesis {
                            let confidence_boost = m.confidence.unwrap_or(0.5) * 0.3;
                            score += confidence_boost;
                        }

                        // 洛书几何距离加权（M.T.R. TrapezoidFocus 增强）
                        if let Some(ref luoshu_values) = m.luoshu_vector {
                            let mem_vec = LuoShuVector {
                                values: *luoshu_values,
                            };
                            let center_boost = mem_vec.center_value() * 0.1;
                            score += center_boost;
                        }

                        // 八卦分类匹配加权（同类别记忆额外加分）
                        if let Some(ref bagua) = m.bagua_category {
                            if (query_lower.contains("配置") || query_lower.contains("基础"))
                                && bagua == "承载基础"
                            {
                                score += 0.15;
                            } // 坤
                            if (query_lower.contains("规则") || query_lower.contains("架构"))
                                && bagua == "刚性法则"
                            {
                                score += 0.15;
                            } // 乾
                            if (query_lower.contains("依赖") || query_lower.contains("关联"))
                                && bagua == "依附关联"
                            {
                                score += 0.15;
                            } // 离
                            if (query_lower.contains("偏好") || query_lower.contains("交互"))
                                && bagua == "愉悦表达"
                            {
                                score += 0.15;
                            } // 兑
                            if (query_lower.contains("错误")
                                || query_lower.contains("bug")
                                || query_lower.contains("修复"))
                                && bagua == "陷溺困境"
                            {
                                score += 0.15;
                            } // 坎
                        }

                        (score, m)
                    })
                    .collect();
                __loop_s = __t_loop.elapsed().as_secs_f64();
                scored_inner
            };

            // P1-9（2026-10-30）：生命周期衰减（**默认关闭**，`LRC_LIFECYCLE_DECAY=1` 启用）。
            // 与 deep 路径同语义：只乘分数、不改候选集，默认关闭时行为与改造前一致。
            if crate::lifecycle::decay_enabled() {
                let now = crate::lifecycle::now_ms();
                for (score, memory) in scored.iter_mut() {
                    *score *= self.lifecycle.read_recover().decay_factor(&memory.id, now);
                }
            }

            // 按分数降序排序
            let __t_sort = std::time::Instant::now();
            scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            let __sort_s = __t_sort.elapsed().as_secs_f64();
            let __score_s =
                __t_sort.duration_since(recall_start).as_secs_f64() - __pre_s - __prep_s - __sort_s;
            let __t_post = std::time::Instant::now();

            // ══ 道体再次校验 + 生命周期过滤 + 内容去重：**一次有界遍历** ══
            //
            // ★ S6 实测根因（2026-11-02，20k 库）：修前这三步各自遍历**全部**候选，
            // 其中"道体再次校验"要对每条正文做「原查询词 + 桥词(≤16)」次
            // `contains_word`（≈20 次全串扫描 × 20k 条），实测 0.5~0.7s，
            // 占快路总耗时的 **85%**——而 BM25 预处理（含 4~6 个查询词的全串计数）
            // 只有 0.03~0.05s。即真正的瓶颈是"对全量候选做后置校验"，
            // 不是"候选生成"。
            //
            // 为什么可以只做有界遍历：最终只需要 `top_k` 条，且这三个过滤都是
            // **保序**的逐条判定 ⇒ "全量过滤后取前 top_k" 与 "边过滤边收满 top_k
            // 即停"逐条一致。被丢弃候选的校验结果没有任何消费方
            // （`regression_evidence` 只有被返回的记忆才被上游读取）。
            //
            // 判据（先写后做）：同参数同库下，返回的 id 序列与修前**逐条一致**；
            // 20k 库 top_k=100 的快路耗时降到预处理量级（≤0.1s）。
            let skip_pure_recheck = filter.explore_pure && filter.regression_query.is_none();
            let do_recheck =
                !expansion_boost.is_empty() || (filter.explore_pure && !skip_pure_recheck);
            let bridge_words: Vec<&str> = expansion_boost.iter().map(|(w, _)| w.as_str()).collect();
            let top_k = filter.top_k.min(scored.len());
            let mut kept: Vec<(f32, &Memory)> = Vec::with_capacity(top_k);
            let mut seen_content: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut rejected: usize = 0;
            let mut evidence: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            for (score, m) in scored.into_iter() {
                // S3.5：被抑制/被取代的记忆**不得出现**在结果里（此前只做分数衰减）
                if !self.lifecycle_allows(&m.id) {
                    continue;
                }
                if do_recheck {
                    use crate::engine::memory_state_machine::regression_recheck;
                    let content_lower = self.recall_document(m).normalized_content;
                    // 证据1：原查询词面命中数
                    let original_overlap = original_query_refs
                        .iter()
                        .filter(|w| contains_word(&content_lower, w))
                        .count();
                    // 证据2：联想桥词命中数（活跃记忆专属词）
                    let bridge_hits = bridge_words
                        .iter()
                        .filter(|w| contains_word(&content_lower, w))
                        .count();
                    // 证据3：标签与原查询词共鸣
                    let tag_hits = m
                        .tags
                        .iter()
                        .filter(|t| {
                            original_query_refs
                                .iter()
                                .any(|w| t.to_lowercase().contains(w))
                        })
                        .count();
                    let verdict =
                        regression_recheck(original_overlap, bridge_hits, tag_hits, None, None);
                    if !verdict.keep {
                        // 记录证据标签：联想桥强关联是联想导航的产物，
                        // 标注它让调用方看到"这条记忆为何被联想回来"
                        rejected += 1;
                        continue;
                    }
                    evidence.insert(m.id.clone(), verdict.evidence.to_string());
                }
                // v0.5.4 P2-12 修复：按 content 去重，保留匹配度最高的那条。
                // 使用规范化内容（trim + lowercase）作为去重键，捕获大小写/空白差异的重复。
                if !seen_content.insert(m.content.trim().to_lowercase()) {
                    continue;
                }
                kept.push((score, m));
                if kept.len() >= top_k {
                    break;
                }
            }
            if rejected > 0 {
                eprintln!(
                    "[LRC-STATE] 道体再次校验剔除 {} 条发散噪声（联想桥拉回但无共鸣信号）",
                    rejected
                );
            }
            if do_recheck {
                // 校验证据随结果返回（只需覆盖被返回的结果集）
                regression_evidence = evidence;
            }
            scored = kept;
            if std::env::var("LRC_TIMING")
                .map(|v| v == "1")
                .unwrap_or(false)
            {
                eprintln!(
                    "[LRC·计时] recall 后置 前置={:.3}s 评分={:.3}s (活跃表={:.3}s 循环={:.3}s) 排序={:.3}s 过滤={:.3}s 校验={} 输出={} 剔除={}",
                    __pre_s,
                    __score_s,
                    __am_s,
                    __loop_s,
                    __sort_s,
                    __t_post.elapsed().as_secs_f64(),
                    do_recheck as u8,
                    scored.len(),
                    rejected
                );
            }

            if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
                return Err(PersistenceError::Other("enrich_cancelled".to_string()));
            }
            let memories: Vec<Memory> = scored.iter().map(|(_, m)| (*m).clone()).collect();
            let scores: Vec<f32> = scored.iter().map(|(s, _)| *s).collect();

            (memories, scores)
        };
        // 块作用域结束，candidates 和 scored 的不可变引用均已释放

        // 搜索是只读热路径：不在请求内更新 last_accessed 或同步重写记忆文件。
        // 访问时间由后台维护，避免每次搜索都序列化全量记忆并阻塞全局 store 锁。

        // P7 主动发现（PREREG §3.1 D3 零伤害承诺）：read_only 检索是"第二通道"，
        // 必须在**任何**状态写回之前返回——不写状态机、不写探索日志、不写指标。
        // 这三个写入都会改变用户查询路径上的后续排序输入（活性偏置 + 联想桥词），
        // 一旦发生，D3 的"逐字节一致"即在机制上不可能成立。
        if filter.read_only {
            return Ok(RecallResult {
                memories,
                scores,
                total: total_count,
                regression_evidence,
            });
        }

        // 记录指标：检索 + 1
        self.dao_metrics.record_recall();

        // v0.6.0+ 参赛扩展：探索日志记录（recall 事件）
        let recall_result_count = memories.len();
        self.exploration_logger.read_recover().log_recall(
            query,
            recall_top_k,
            recall_result_count,
            recall_start.elapsed().as_millis() as u64,
        );

        // LRC 内置道体状态机：激活本次召回的记忆、记录联想轨迹并持久化。
        // 与 deep 路径 (trapezoid_focus_recall) 保持一致。
        // ★ 2026-11-05：读路径只入队，由调用方在释放读锁后 flush。
        self.queue_activation(&memories, &scores);

        // 生命周期：记录本次命中（只改内存，不触发整库重写）。
        self.queue_lifecycle_hits(&memories);

        Ok(RecallResult {
            memories,
            scores,
            total: total_count,
            regression_evidence,
        })
    }

    /// 生命周期表只读视图（供检索降权与诊断使用）。
    pub fn lifecycle(&self) -> std::sync::RwLockReadGuard<'_, crate::lifecycle::LifecycleTable> {
        self.lifecycle.read_recover()
    }

    /// 标记旧记忆被新记忆取代（`superseded`）。返回 `true` 表示状态确有变化。
    pub fn mark_lifecycle_superseded(&self, old_id: &str, new_id: &str, now_ms: u64) -> bool {
        let changed = self
            .lifecycle
            .write()
            .unwrap()
            .mark_superseded(old_id, new_id, now_ms);
        if changed {
            self.lifecycle_dirty
                .store(true, std::sync::atomic::Ordering::Release);
        }
        changed
    }

    /// 标记一条记忆被抑制（`suppressed`）。
    pub fn mark_lifecycle_suppressed(&self, memory_id: &str, now_ms: u64) -> bool {
        let changed = self
            .lifecycle
            .write()
            .unwrap()
            .mark_suppressed(memory_id, now_ms);
        if changed {
            self.lifecycle_dirty
                .store(true, std::sync::atomic::Ordering::Release);
        }
        changed
    }

    /// 按「遗忘指令」的目标文本抑制匹配的记忆（S3.5 后半，2026-11-03）。
    ///
    /// # 为什么需要
    ///
    /// 检索侧的硬过滤（[`Self::lifecycle_allows`]）只解决"标记了就不返回"，
    /// 但此前**没有任何通路**把用户说的"请忘记 X"变成标记 ⇒ 旧记忆原样保留。
    /// 本方法补上这条通路：写入路径识别出指令后，按目标文本找到旧记忆并抑制。
    ///
    /// # 语义
    ///
    /// * **抑制而非硬删**：抑制可逆（`clear_lifecycle`），且不触发整库重写；
    /// * **匹配口径**：正文**包含**目标文本（大小写不敏感），不做语义推断；
    /// * **作用域**：`user_id` 是隔离边界，必须**完全一致**（含"都为 None"）；
    ///   `project` 只在指令带项目时收窄（记忆无项目视为同域）；
    /// * **幂等**：已排除（抑制/取代）的记忆跳过，不重复计数。
    ///
    /// 返回本次**新增**抑制的条数。
    pub fn suppress_matching_memories(
        &self,
        target: &str,
        scope_user: Option<&str>,
        scope_project: Option<&str>,
        now_ms: u64,
    ) -> usize {
        let needle = target.trim().to_lowercase();
        if needle.chars().count() < 2 {
            return 0;
        }
        let all = match self.load_cached() {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[LRC-S3.5] 遗忘指令：读取记忆失败，跳过抑制: {}", e);
                return 0;
            }
        };
        let mut matched: Vec<String> = Vec::new();
        for m in all.iter() {
            if !self.lifecycle_allows(&m.id) {
                continue;
            }
            if m.user_id.as_deref() != scope_user {
                continue;
            }
            if let Some(p) = scope_project {
                if m.project.as_deref().is_some_and(|mp| mp != p) {
                    continue;
                }
            }
            if m.content.to_lowercase().contains(&needle) {
                matched.push(m.id.clone());
            }
        }
        let mut suppressed = 0usize;
        for id in matched {
            if self.mark_lifecycle_suppressed(&id, now_ms) {
                suppressed += 1;
            }
        }
        suppressed
    }

    /// 该记忆是否允许出现在检索结果中（S3.5，2026-11-01）。
    ///
    /// # 为什么需要（文本赛道 D3「删除/遗忘/抑制」仅 5.00 分）
    ///
    /// 根因在代码层：`Suppressed` / `Superseded` 此前**只参与分数衰减**
    /// （`lifecycle.rs::decay_factor` 对抑制额外 ×0.5），**从不过滤结果**。
    /// 于是"被抑制/被取代的记忆"仍会出现在 top_k 里，只是分数低一些——
    /// 对"不得再出现"这类判据而言等于完全失效。
    ///
    /// # 语义（严格沿用 `LifecycleTable` 既有定义）
    ///
    /// * 无记录 ⇒ 视为 Active（不惩罚未知，与 `decay_factor` 一致）；
    /// * `Active` ⇒ 保留；
    /// * `Superseded` / `Suppressed` ⇒ 排除。
    ///
    /// 只读判定，不改状态；调用方在**去重与截取 top_k 之前**用它过滤，
    /// 这样被排除的记忆不会占用名额。
    fn lifecycle_allows(&self, memory_id: &str) -> bool {
        match self
            .lifecycle
            .read()
            .unwrap()
            .get(memory_id)
            .map(|e| e.state)
        {
            Some(crate::lifecycle::LifecycleState::Active) | None => true,
            Some(_) => false,
        }
    }

    /// 清除一条记忆的寿命记录（恢复为 Active 且不再衰减）。
    pub fn clear_lifecycle(&self, memory_id: &str) -> bool {
        let changed = self.lifecycle.write_recover().clear_entry(memory_id);
        if changed {
            self.lifecycle_dirty
                .store(true, std::sync::atomic::Ordering::Release);
        }
        changed
    }

    /// 按节流间隔把生命周期表落盘（`force=true` 时忽略间隔，用于退出/测试）。
    ///
    /// 返回 `true` 表示本次确实写了盘。
    pub fn flush_lifecycle_if_due(&self, force: bool) -> Result<bool, PersistenceError> {
        if !self
            .lifecycle_dirty
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(false);
        }
        if !force
            && self
                .lifecycle_flushed_at
                .lock()
                .unwrap()
                .elapsed()
                .as_millis()
                < crate::lifecycle::DEFAULT_HIT_FLUSH_INTERVAL_MS as u128
        {
            return Ok(false);
        }
        self.persistence
            .save_lifecycle(&self.lifecycle.read_recover())?;
        self.lifecycle_dirty
            .store(false, std::sync::atomic::Ordering::Release);
        *self.lifecycle_flushed_at.lock_recover() = std::time::Instant::now();
        Ok(true)
    }

    /// 按 ID 取一条**对当前 scope 可见**的记忆。
    ///
    /// 为什么需要：`forget` / `correct` 是按 ID 操作的高危入口。没有这个查询，
    /// 多租户域下调用方可凭任意 ID 删除/改写其他租户的记忆（v0.11 CLI 暴露后放大）。
    /// 返回 `None` 时调用方应统一按「不存在」处理，避免通过响应差异探测他人 ID。
    pub fn get_visible_memory(
        &self,
        id: &str,
        context: &Option<PrivacyScope>,
    ) -> Result<Option<Memory>, PersistenceError> {
        let snapshot = self.load_cached()?;
        match snapshot.iter().find(|memory| memory.id == id) {
            // v0.11：过期记忆在 recall / list 中已不可见，按 ID 操作也必须一致，
            // 否则会出现「检索看不到、却能按 ID 删除/修正」的缝隙。
            Some(memory) if !memory.is_expired() && is_visible(memory, context) => {
                Ok(Some((**memory).clone()))
            }
            _ => Ok(None),
        }
    }

    /// 按 ID 取一条对当前 scope 可见的记忆，**包含已过期**。
    ///
    /// 为什么单独存在：`forget` 是清理动作，过期记忆必须能被用户删除；
    /// 而 correct / unfold / lifecycle 等「操作内容」的入口应拒绝过期记忆。
    pub fn get_visible_memory_including_expired(
        &self,
        id: &str,
        context: &Option<PrivacyScope>,
    ) -> Result<Option<Memory>, PersistenceError> {
        let snapshot = self.load_cached()?;
        match snapshot.iter().find(|memory| memory.id == id) {
            Some(memory) if is_visible(memory, context) => Ok(Some((**memory).clone())),
            _ => Ok(None),
        }
    }

    /// 删除一条记忆
    pub fn forget(&self, id: &str) -> Result<bool, PersistenceError> {
        // 写者互斥由外层 `RwLock` 写锁保证（`SharedStore` 层）。
        let old = self
            .load_cached()?
            .iter()
            .find(|memory| memory.id == id)
            .cloned();
        let result = self.persistence.delete_memory(id)?;
        if result {
            if let Some(old) = old.as_ref() {
                self.remove_memory_from_index(old);
            }
            // ★ 2026-11-05（压测根因）：改为**增量**缓存删除。
            //   修前 `mark_cache_dirty_preserving_index()` 会把缓存标脏 ⇒ 下一次
            //   `load_cached()` 整库重解析；16 并发删除时每次删除都触发一次全库重载，
            //   使删除 P50 撞满 6s 锁等待（151/268 失败）。
            //   持久化侧本就是 O(1) 追加墓碑，此处把内存侧也对齐。
            self.cache.remove(id, self.persistence.source_fingerprint());
            // ═══ ★清理该记忆在图上的边（2026-09-18 审查 G3 修复）═══
            //
            // **修的是什么**：图此前**只增不减**——`remove_edge` / `clear`
            // 定义存在但**零生产调用**，而 forget 也不触碰图 ⇒ 已删除记忆的边
            // **永久残留**为"悬空边"。消费侧只能靠 `by_id.get()` 查不到而跳过，
            // 即每轮检索都为死边付出一次遍历+判空，成本随生命期单调增长。
            //
            // **为什么放这里（而非让调用方自己清）**：删除记忆是**唯一**使边
            // 失效的事件，把它与"清理其边"放在同一处，才不会漏（承
            // 「生命周期事件与其清理必须同处」）。
            //
            // **失败策略：显式告警但不阻断**（与 `expand_associations` 写图的
            // 静默策略一致——图是增强能力，删记忆这个主操作不该因图失败而失败）。
            // 但**不能静默**：残留边会持续占用遍历成本，用户需要知道。
            if let Some(ref mut graph) = *self.graph_store.write_recover() {
                match graph.remove_edges_of_memory(id) {
                    Ok(n) if n > 0 => {
                        eprintln!("[LRC-GRAPH] 已随记忆删除清理 {} 条关联边（id={}）", n, id);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        // 不阻断：记忆本体已删除成功；但必须发声
                        eprintln!(
                            "[LRC-GRAPH] ⚠ 记忆已删除，但其关联边清理失败（将残留为悬空边）: {}",
                            e
                        );
                    }
                }
            }
        }
        Ok(result)
    }

    /// 更新记忆内容
    ///
    /// 如果记忆存在则更新并返回旧版本，否则返回 None。
    ///
    /// 写盘走 `update_memories` 单端点（单次序列化 + tmp+rename 原子写），
    /// 不再使用 clear_memories + save_memories 两端点——避免 clear 成功、
    /// save 前崩溃导致磁盘全库丢失的间隙窗口（持久化评估 C05）。
    pub fn update_memory(
        &self,
        id: &str,
        new_content: &str,
        new_importance: Option<Importance>,
    ) -> Result<Option<Memory>, PersistenceError> {
        // 写者互斥由外层 `RwLock` 写锁保证（`SharedStore` 层）。
        let all = self.load_cached()?;
        let mut found: Option<Memory> = None;

        let updated: Vec<Memory> = all
            .iter()
            .map(|m| m.as_ref().clone())
            .map(|mut m| {
                if m.id == id {
                    let old = m.clone();
                    m.update_content(new_content.to_string());
                    if let Some(imp) = new_importance {
                        m.update_importance(imp);
                    }
                    found = Some(old);
                    m
                } else {
                    m
                }
            })
            .collect();

        // 单端点原子写全量：update_memories 内部单次序列化 + tmp+rename，
        // 消除旧 clear_memories+save_memories 两端点在 save 前崩溃丢全库的窗口（C05）。
        self.persistence.update_memories(&updated)?;
        if let Some(new_memory) = updated.iter().find(|memory| memory.id == id) {
            if let Some(old_memory) = found.as_ref() {
                self.replace_memory_in_index(old_memory, new_memory);
            }
        }
        // v0.11：正文已变更 ⇒ 强制重编码，避免语义检索继续用旧向量。
        #[cfg(feature = "ml")]
        crate::semantic_index::enqueue_force(id, new_content);
        // 更新后仅刷新记忆快照，保留已完成的增量索引。
        self.mark_cache_dirty_preserving_index();

        Ok(found)
    }

    // ════════════════════════════════════════════════════════════════
    // v0.11.7 多模态：文本 → 图片混合检索（BM25 + CLIP 余弦）
    // ════════════════════════════════════════════════════════════════

    /// 多模态检索候选：只包含**图片记忆**（`asset_hash` 非空）。
    ///
    /// 返回 `(id, asset_hash, content, caption, clip_vector)` 的只读快照，
    /// 供 API 层在锁外做 CLIP 文本编码与排序（避免长时间持锁）。
    pub fn multimodal_candidates(
        &self,
        project: Option<&str>,
    ) -> Result<Vec<Memory>, PersistenceError> {
        let all = self.load_cached()?;
        Ok(all
            .iter()
            .map(|m| m.as_ref())
            .filter(|m| m.is_image())
            // 与文本检索同一可见性口径：过期记忆与被抑制/取代的记忆不得进入
            // 候选集，否则图片会在"已过期/已遗忘"后仍被搜出来。
            // 隐私级别不在此过滤：LocalTrusted 部署下所有记忆本就同域可见，
            // 过滤条件必须与主检索一致，不能只在多模态路径上另造一套语义。
            .filter(|m| !m.is_expired())
            .filter(|m| self.lifecycle_allows(&m.id))
            .filter(|m| match project {
                Some(p) => m.project.as_deref() == Some(p),
                None => true,
            })
            .cloned()
            .collect())
    }

    /// 文本 → 图片混合检索。
    ///
    /// ## 评分
    /// - `text_score`：对 `content + caption` 做 BM25（与主检索同一 IDF 公式），
    ///   再按候选内最大值归一化；
    /// - `clip_score`：查询文本向量与图片向量的余弦（CLIP 未加载时为 `None`），
    ///   按候选内最大值归一化；
    /// - `final = text_weight * text_norm + clip_weight * clip_norm`。
    ///
    /// **为什么必须保留文本分**：CLIP ViT-B/32 的文本塔以英文为主，
    /// 中文查询的跨模态分数不可靠；caption 是确定性的中文通道。
    pub fn multimodal_search(
        &self,
        query: &str,
        query_vec: Option<&[f32]>,
        top_k: usize,
        project: Option<&str>,
        text_weight: f32,
        clip_weight: f32,
    ) -> Result<Vec<MultimodalHit>, PersistenceError> {
        let candidates = self.multimodal_candidates(project)?;
        if candidates.is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }

        // ── BM25（仅候选集）──
        let query_tokens: Vec<String> = {
            let mut seen = std::collections::HashSet::new();
            tokenize_query(query)
                .into_iter()
                .filter(|t| !t.is_empty() && seen.insert(t.clone()))
                .collect()
        };
        let docs: Vec<(String, Vec<String>)> = candidates
            .iter()
            .map(|m| {
                let text = match m.caption.as_deref() {
                    Some(caption) if !caption.trim().is_empty() => {
                        format!("{} {}", m.content, caption)
                    }
                    _ => m.content.clone(),
                };
                (text.clone(), tokenize_query(&text))
            })
            .collect();
        let n_docs = docs.len() as f32;
        let avgdl = docs
            .iter()
            .map(|(_, tokens)| tokens.len() as f32)
            .sum::<f32>()
            / n_docs.max(1.0);

        let mut idf: HashMap<&str, f32> = HashMap::new();
        for token in &query_tokens {
            let df = docs
                .iter()
                .filter(|(_, tokens)| tokens.iter().any(|t| t == token))
                .count();
            idf.insert(token.as_str(), bm25_idf(n_docs, df));
        }

        let mut text_scores: Vec<f32> = Vec::with_capacity(docs.len());
        for (_, tokens) in &docs {
            let doc_len = tokens.len() as f32;
            let mut score = 0.0f32;
            for token in &query_tokens {
                let tf = tokens.iter().filter(|t| *t == token).count() as f32;
                if tf == 0.0 {
                    continue;
                }
                let idf_val = idf.get(token.as_str()).copied().unwrap_or(0.0);
                score += idf_val * tf * (BM25_K1 + 1.0)
                    / (tf + BM25_K1 * (1.0 - BM25_B + BM25_B * doc_len / avgdl.max(1.0)));
            }
            text_scores.push(score);
        }
        let max_text = text_scores.iter().cloned().fold(0.0f32, f32::max);

        // ── CLIP 余弦（仅图片向量齐全时）──
        let clip_scores: Vec<Option<f32>> = match query_vec {
            Some(qv) => candidates
                .iter()
                .map(|m| {
                    m.clip_vector
                        .as_deref()
                        .map(|v| crate::vector_math::cosine(qv, v))
                })
                .collect(),
            None => vec![None; candidates.len()],
        };
        let max_clip = clip_scores.iter().flatten().cloned().fold(0.0f32, f32::max);

        let text_w = text_weight.clamp(0.0, 1.0);
        let clip_w = clip_weight.clamp(0.0, 1.0);
        let mut hits: Vec<MultimodalHit> = candidates
            .into_iter()
            .enumerate()
            .map(|(i, memory)| {
                let text_score = if max_text > 0.0 {
                    text_scores[i] / max_text
                } else {
                    0.0
                };
                let clip_score = clip_scores[i];
                let clip_norm = clip_score.map(|s| {
                    if max_clip > 0.0 {
                        s.max(0.0) / max_clip
                    } else {
                        0.0
                    }
                });
                let final_score = match clip_norm {
                    Some(c) => text_w * text_score + clip_w * c,
                    // 无向量候选必须走**同一权重口径**：否则未补算的图片
                    // 等价于 text_w=1，会系统性压过已补算的图片，
                    // 导致"补算前后同一张图排序翻转"。
                    None => text_w * text_score,
                };
                MultimodalHit {
                    memory,
                    clip_score,
                    text_score,
                    final_score,
                }
            })
            .collect();
        // 0 分候选不返回：否则「完全无关的查询」会列出全部图片，
        // 让用户误以为检索命中了。
        hits.retain(|hit| hit.final_score > 1e-6);
        hits.sort_by(|a, b| {
            b.final_score
                .partial_cmp(&a.final_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(top_k);
        Ok(hits)
    }

    /// 列出缺少 CLIP 向量的图片记忆（供下载模型后补算）。
    pub fn image_memories_without_clip(&self) -> Result<Vec<(String, String)>, PersistenceError> {
        let all = self.load_cached()?;
        Ok(all
            .iter()
            .map(|m| m.as_ref())
            .filter(|m| m.is_image() && m.clip_vector.is_none())
            .filter_map(|m| {
                m.asset_hash
                    .as_ref()
                    .map(|hash| (m.id.clone(), hash.clone()))
            })
            .collect())
    }

    /// 批量写入 CLIP 向量（一次全量落盘，避免逐条重写整库）。
    ///
    /// 只改 `clip_vector`，不动正文/版本号；返回实际更新条数。
    pub fn backfill_clip_vectors(
        &self,
        updates: &[(String, Vec<f32>)],
    ) -> Result<usize, PersistenceError> {
        if updates.is_empty() {
            return Ok(0);
        }
        let by_id: HashMap<&str, &Vec<f32>> = updates
            .iter()
            .map(|(id, vector)| (id.as_str(), vector))
            .collect();
        let all = self.load_cached()?;
        // 只回写**真正变更**的条目：
        // `update_memories` 在 Postgres 上默认实现是逐条 upsert，传全库会让
        // 大库的补算长时间占住写锁；JSON 后端虽仍是整文件重写，但至少不再
        // 深拷贝全库。
        let mut changed_memories: Vec<Memory> = Vec::with_capacity(updates.len());
        for memory in all.iter() {
            if let Some(vector) = by_id.get(memory.id.as_str()) {
                let mut m = memory.as_ref().clone();
                m.clip_vector = Some((*vector).clone());
                changed_memories.push(m);
            }
        }
        if changed_memories.is_empty() {
            return Ok(0);
        }
        let changed = changed_memories.len();
        self.persistence.update_memories(&changed_memories)?;
        self.mark_cache_dirty_preserving_index();
        Ok(changed)
    }

    /// 列出记忆（支持分页、过滤、排序）
    pub fn list_memories(
        &self,
        filter: &ListFilter,
    ) -> Result<(Vec<Memory>, usize), PersistenceError> {
        // ★ v0.9.13（建议二）：过滤/排序需要可变所有权，显式克隆一次（与修前同价）；
        //   本接口是管理面，不在 enrich 热路径上。
        let mut all: Vec<Memory> = self
            .load_cached()?
            .iter()
            .map(|m| m.as_ref().clone())
            .collect();
        let privacy_ctx = filter.privacy_context.clone();

        // 过滤
        all.retain(|m| {
            if let Some(ref mt) = filter.memory_type {
                if m.memory_type != *mt {
                    return false;
                }
            }
            if let Some(ref proj) = filter.project {
                if m.project.as_deref() != Some(proj.as_str()) {
                    return false;
                }
            }
            if !filter.tags.is_empty() && !filter.tags.iter().any(|t| m.tags.contains(t)) {
                return false;
            }
            // v0.11：过期记忆默认不出现在列表；导出 / 清理场景可显式 include_expired。
            if !filter.include_expired && m.is_expired() {
                return false;
            }
            // 隐私权限过滤（Section 3.3）
            if !is_visible(m, &privacy_ctx) {
                return false;
            }
            true
        });

        let total = all.len();

        // 排序
        all.sort_by(|a, b| {
            let cmp = match filter.sort_by {
                SortBy::CreatedAt => a.created_at.cmp(&b.created_at),
                SortBy::Importance => a.importance.value().cmp(&b.importance.value()),
                SortBy::LastAccessed => a.last_accessed.cmp(&b.last_accessed),
            };
            match filter.order {
                SortOrder::Desc => cmp.reverse(),
                SortOrder::Asc => cmp,
            }
        });

        // 分页
        let paged: Vec<Memory> = all
            .into_iter()
            .skip(filter.offset)
            .take(filter.limit)
            .collect();

        Ok((paged, total))
    }

    /// 由洛书向量推导单条记忆的洛书/八卦派生字段（纯计算，不触发编码）。
    ///
    /// 抽取目的：批量路径先一次性得到整批洛书向量，再对每条调用本函数，
    /// 保证与写入路径（`remember`/`remember_batch`）**同一套投影口径**。
    fn bagua_from_luoshu(m: &Memory, luoshu_vec: &LuoShuVector) -> BaguaRecompute {
        let proj = mirror_project(luoshu_vec);
        let new_index = proj.best_index as u8;
        let new_category = proj.best_category.to_string();
        let new_values = luoshu_vec.values;
        let new_depth = (1.0 - luoshu_vec.center_value()).clamp(0.0, 1.0);
        let field_changed = m.bagua_index != Some(new_index)
            || m.bagua_category.as_deref() != Some(new_category.as_str())
            || m.luoshu_vector != Some(new_values)
            || (m.topological_depth - new_depth).abs() > f32::EPSILON;
        BaguaRecompute {
            new_index,
            new_category,
            new_values,
            new_depth,
            field_changed,
        }
    }

    /// 批量重算一组记忆的洛书/八卦派生字段（内部 helper）。
    ///
    /// v0.9.10 吞吐优化：按 [`BAGUA_RECLASSIFY_ENCODE_CHUNK`] 分块调用
    /// `HybridLuoShuEncoder::encode_text_batch`（单次 BERT 批量前向），
    /// 把逐条编码的固定开销摊薄；随后逐条走同一投影链路
    /// [`Self::bagua_from_luoshu`]，与单条路径结果逐位一致。
    ///
    /// **长度契约防御**：若批量编码返回条数与分块条数不等（理论上不应发生），
    /// 打印告警并退化为逐条 `encode_text`，绝不静默错位。
    fn recompute_bagua_fields_batch(&self, mems: &[&Memory]) -> Vec<BaguaRecompute> {
        let mut out: Vec<BaguaRecompute> = Vec::with_capacity(mems.len());
        for chunk in mems.chunks(BAGUA_RECLASSIFY_ENCODE_CHUNK) {
            let texts: Vec<&str> = chunk.iter().map(|m| m.content.as_str()).collect();
            let vecs = self.luoshu_encoder.encode_text_batch(&texts);
            if vecs.len() == chunk.len() {
                for (m, v) in chunk.iter().zip(vecs.iter()) {
                    out.push(Self::bagua_from_luoshu(m, v));
                }
            } else {
                eprintln!(
                    "[LRC·重分类] 批量编码返回 {} 条，期望 {} 条；本块逐条回退",
                    vecs.len(),
                    chunk.len()
                );
                for m in chunk.iter() {
                    let v = self.luoshu_encoder.encode_text(&m.content);
                    out.push(Self::bagua_from_luoshu(m, &v));
                }
            }
        }
        out
    }

    /// 用**当前**编码器重算存量记忆的洛书/八卦派生字段（历史重分类）
    ///
    /// **为什么需要它**：`bagua_index` 在 `remember`/`remember_batch` 时由当时
    /// 的编码器计算并持久化（写时冻结）。一旦编码器被修正（如 v0.9.10 移除
    /// 量纲失配的编码先验），**存量记忆不会自动跟随**——它们仍停留在旧的
    /// 错误分类下（实测真实库 95%+ 落同一卦「离」）。此前全仓库没有任何
    /// 重分类入口，导致"编码器已修好、但历史数据依旧塔缩"。
    ///
    /// **本方法做什么**：逐条用当前 `luoshu_encoder` 重算
    /// `luoshu_vector` / `bagua_index` / `bagua_category` / `topological_depth`
    /// 四个派生字段，并在有实际改动时批量落盘（单次序列化 + 单次原子写）。
    ///
    /// **不做什么**：不改 `content` 及任何用户可见字段；不重建倒排索引
    /// （内容未变、词项未变，只需失效快照缓存）。
    ///
    /// **幂等性**：编码器确定性 + JSON f32 无损 round-trip ⇒ 对已重分类过的
    /// 记忆再次调用不会产生任何改动，`changed == 0` 且不写盘。
    ///
    /// - `limit`：本轮最多处理的条数；`0` 表示处理全部（用于一次性全量重建，
    ///   对真实大盘库建议分批传入较小 `limit` 以控制单次持锁时长）。
    pub fn reclassify_bagua(
        &self,
        limit: usize,
    ) -> Result<BaguaReclassifyReport, PersistenceError> {
        let all = self.load_cached()?;
        let scanned = all.len();

        // 重分类前分布：仅统计有效的八卦下标（0..8）
        let mut before = [0usize; 8];
        for m in all.iter() {
            if let Some(idx) = m.bagua_index {
                let i = idx as usize;
                if i < 8 {
                    before[i] += 1;
                }
            }
        }

        let take = if limit == 0 {
            scanned
        } else {
            limit.min(scanned)
        };

        // 后分布以旧分布为基底：未处理部分沿用旧值，已处理部分做"旧桶 −1 / 新桶 +1"
        let mut after = before;
        let mut changed = 0usize;
        let mut modified_any = false;
        let mut updated: Vec<Memory> = Vec::with_capacity(take);

        // v0.9.10：先对切片做分块批量编码（单次前向摊薄开销），再逐条投影与统计
        let slice: Vec<&Memory> = all.iter().take(take).map(|m| m.as_ref()).collect();
        let results = self.recompute_bagua_fields_batch(&slice);
        for (m, r) in slice.iter().zip(results) {
            let m: &Memory = m;
            let old_index = m.bagua_index;

            // 调整后分布：旧桶 −1 / 新桶 +1
            if let Some(idx) = old_index {
                let i = idx as usize;
                if i < 8 {
                    after[i] = after[i].saturating_sub(1);
                }
            }
            let ni = r.new_index as usize;
            if ni < 8 {
                after[ni] += 1;
            }

            if old_index != Some(r.new_index) {
                changed += 1;
            }

            // 任一派生字段变化即视为需要落盘
            if r.field_changed {
                modified_any = true;
                let mut copy = m.clone();
                copy.luoshu_vector = Some(r.new_values);
                copy.bagua_index = Some(r.new_index);
                copy.bagua_category = Some(r.new_category);
                copy.topological_depth = r.new_depth;
                updated.push(copy);
            }
        }

        if modified_any {
            // json 后端 save_memories 为"按 id 合并"语义：只传被改动的子集
            // 不会清除其余记忆（已核实 json.rs 实现）。
            self.persistence.save_memories(&updated)?;
            // 仅元数据（编码派生字段）变化、词面内容未变 ⇒ 保留已建好的倒排索引，
            // 只失效快照与文档缓存（与 correct_memory 同款范式）。
            self.mark_cache_dirty_preserving_index();
        }

        Ok(BaguaReclassifyReport {
            scanned,
            processed: take,
            skipped: scanned - take,
            changed,
            before,
            after,
            entropy_before: crate::engine::dao_metrics::compute_bagua_entropy(&before),
            entropy_after: crate::engine::dao_metrics::compute_bagua_entropy(&after),
        })
    }

    /// 统计全库当前的 `bagua_index` 分布快照。
    ///
    /// 返回 `(总数, [index0..index7 的计数])`。仅统计有效下标（0..8）；
    /// `bagua_index == None` 的记忆计入总数但不落入任何桶。
    ///
    /// 用途：异步重分类任务在**启动瞬间**捕获 `before` 基线，之后靠
    /// `reclassify_bagua_batch` 的增量分布累加得到 `after`，无需二次全量扫描。
    pub fn bagua_distribution(&self) -> Result<(usize, [usize; 8]), PersistenceError> {
        let all = self.load_cached()?;
        let mut dist = [0usize; 8];
        for m in all.iter() {
            if let Some(idx) = m.bagua_index {
                let i = idx as usize;
                if i < 8 {
                    dist[i] += 1;
                }
            }
        }
        Ok((all.len(), dist))
    }

    /// 分批重分类：对按 `(created_at, id)` 稳定排序后的切片 `[offset, offset+limit)` 重算并落盘。
    ///
    /// **为什么要稳定排序**：异步任务跨批以 `offset` 步进，若列表顺序在两次
    /// `load_cached` 间不稳定（HashMap 迭代序、并发写入导致重排），会出现
    /// "某些记忆被处理两次、某些被跳过"。按 `(created_at, id)` 给出**确定性**全序
    /// ⇒ 只要库内条目集合不变，offset 切片即不重不漏。
    ///
    /// 分布以 `old_counts`/`new_counts` 增量返回，由调用方跨批累加即可得到全库
    /// 进度；每条记忆的新分类**独立于处理顺序**，故累加结果与单次全量重分类一致。
    ///
    /// - `offset`：起始下标（超出总数时会被夹到 `total`）；
    /// - `limit`：本批最多处理条数；`0` 表示处理到末尾。
    ///
    /// 仅在存在实际字段改动时落盘（幂等，与 `reclassify_bagua` 同款）。
    pub fn reclassify_bagua_batch(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<BaguaReclassifyBatch, PersistenceError> {
        // ★ v0.9.13（建议二）：只对下标排序（按创建时间 + id 全序），
        //   避免为了取一个分块而对整库做深拷贝；`snapshot` 是共享 `Arc`。
        let snapshot = self.load_cached()?;
        let mut order: Vec<usize> = (0..snapshot.len()).collect();
        order.sort_by(|&a, &b| {
            snapshot[a]
                .created_at
                .cmp(&snapshot[b].created_at)
                .then_with(|| snapshot[a].id.cmp(&snapshot[b].id))
        });
        let total = order.len();
        let start = offset.min(total);
        let end = if limit == 0 {
            total
        } else {
            offset.saturating_add(limit).min(total)
        };
        // offset 越界时 end 可能小于 start ⇒ 夹取保证 end >= start（processed 非负）
        let end = end.max(start);

        let mut old_counts = [0usize; 8];
        let mut new_counts = [0usize; 8];
        let mut changed = 0usize;
        let mut modified_any = false;
        let mut updated: Vec<Memory> = Vec::with_capacity(end - start);

        // v0.9.10：先对切片做分块批量编码（单次前向摊薄开销），再逐条投影与统计
        // ★ v0.9.13（建议二）：按排好的下标切片，不再需要整库可变副本
        let slice: Vec<&Memory> = order[start..end]
            .iter()
            .map(|&i| snapshot[i].as_ref())
            .collect();
        let results = self.recompute_bagua_fields_batch(&slice);
        for (m, r) in slice.iter().zip(results) {
            let m: &Memory = m;
            let old_index = m.bagua_index;
            if let Some(idx) = old_index {
                let i = idx as usize;
                if i < 8 {
                    old_counts[i] += 1;
                }
            }

            let ni = r.new_index as usize;
            if ni < 8 {
                new_counts[ni] += 1;
            }
            if old_index != Some(r.new_index) {
                changed += 1;
            }
            if r.field_changed {
                modified_any = true;
                let mut copy = m.clone();
                copy.luoshu_vector = Some(r.new_values);
                copy.bagua_index = Some(r.new_index);
                copy.bagua_category = Some(r.new_category);
                copy.topological_depth = r.new_depth;
                updated.push(copy);
            }
        }

        if modified_any {
            // 同 reclassify_bagua：按 id 合并语义，只传改动子集不清除其余记忆
            self.persistence.save_memories(&updated)?;
            self.mark_cache_dirty_preserving_index();
        }

        Ok(BaguaReclassifyBatch {
            total,
            offset: start,
            processed: end - start,
            changed,
            old_counts,
            new_counts,
        })
    }

    /// 按事件 ID 反查「同一次经历」产生的其他记忆
    ///
    /// **记录层 → 关联的推导**：不冗余存储"共同经历"列表，
    /// 而是以 `event_id` 为键即时分组。这样避免了冗余字段与主体不一致的风险。
    ///
    /// 返回该 event_id 下的全部记忆（含起点自身，按 created_at 升序），
    /// 便于上层判断"先后顺序"。`exclude_id` 用于排除起点。
    pub fn memories_by_event(
        &self,
        event_id: &str,
        exclude_id: Option<&str>,
    ) -> Result<Vec<Memory>, PersistenceError> {
        let all = self.load_cached()?;
        let mut hits: Vec<Memory> = all
            .iter()
            .filter(|m| m.event_id.as_deref() == Some(event_id))
            .filter(|m| exclude_id != Some(m.id.as_str()))
            .map(|m| m.as_ref().clone())
            .collect();
        hits.sort_by_key(|m| m.created_at);
        Ok(hits)
    }

    /// 列出全部事件及其记忆数（按记忆数降序）
    ///
    /// 用于观测"经历"维度的覆盖情况：有多少条记忆带 event_id、
    /// 形成了多少个经历簇、簇的规模分布如何。
    pub fn event_index(&self) -> Result<Vec<(String, usize)>, PersistenceError> {
        let all = self.load_cached()?;
        let mut cnt: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for m in all.iter() {
            if let Some(ref e) = m.event_id {
                *cnt.entry(e.clone()).or_insert(0) += 1;
            }
        }
        let mut out: Vec<(String, usize)> = cnt.into_iter().collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(out)
    }

    /// 按实体名反查共享该实体的记忆
    ///
    /// 与 `memories_by_event` 互补：event_id 管"同一次经历"，
    /// entities 管"跨经历的同一对象"（如两条不同记忆都提到"爸爸"）。
    pub fn memories_by_entity(
        &self,
        name: &str,
        kind: Option<EntityKind>,
        exclude_id: Option<&str>,
    ) -> Result<Vec<Memory>, PersistenceError> {
        let all = self.load_cached()?;
        let mut hits: Vec<Memory> = all
            .iter()
            .filter(|m| {
                m.entities
                    .iter()
                    .any(|e| e.name == name && kind.map(|k| e.kind == k).unwrap_or(true))
            })
            .filter(|m| exclude_id != Some(m.id.as_str()))
            .map(|m| m.as_ref().clone())
            .collect();
        hits.sort_by_key(|m| std::cmp::Reverse(m.created_at));
        Ok(hits)
    }

    /// 统计实体的文档频率（df = 出现在多少条记忆里），**按项目分组**
    ///
    /// 键为 `(项目, 实体名, 实体类型)`；项目取自 `Memory.project`，
    /// 无 project 者归入 `_global_`（与 `list`/`stats` 的项目口径一致）。
    ///
    /// **为什么必须按项目分组**（§3.49 修正）：全库占比会被**其他项目稀释**，
    /// 导致项目内高度泛化的实体（如 LRC 的 `app.js`，项目内 43.8%）被判为"不泛化"。
    ///
    /// 与 `associations` 的匹配口径（name + kind 均相同）**严格一致**。
    /// 同一条记忆内重复出现的同一实体只计 1 次（df 语义是"文档数"而非"出现次数"）。
    fn entity_df_map(
        &self,
        all: &[Arc<Memory>],
    ) -> std::collections::HashMap<((String, String), EntityKind), usize> {
        let mut df: std::collections::HashMap<((String, String), EntityKind), usize> =
            std::collections::HashMap::new();
        for m in all {
            let proj = m.project.as_deref().unwrap_or("_global_").to_string();
            // 去重：同一条记忆里同一实体只算一次
            let mut seen_in_doc: std::collections::HashSet<(String, EntityKind)> =
                std::collections::HashSet::new();
            for e in &m.entities {
                if seen_in_doc.insert((e.name.clone(), e.kind)) {
                    *df.entry(((proj.clone(), e.name.clone()), e.kind))
                        .or_insert(0) += 1;
                }
            }
        }
        df
    }

    /// 计算 hub 实体集合（按项目口径判定）
    ///
    /// 返回 `(实体名, 类型) -> (df, 该项目总记忆数)`——
    /// 保留命中时的**项目分母**，使调用方能如实展示"在哪个项目里泛化"。
    ///
    /// 判定规则：**任一项目内**满足 `df >= HUB_ENTITY_MIN_DF` 且
    /// `df / 该项目记忆数 >= HUB_ENTITY_DF_RATIO` 即视为 hub。
    fn hub_entity_set(
        &self,
        all: &[Arc<Memory>],
    ) -> std::collections::HashMap<(String, EntityKind), (usize, usize)> {
        use std::collections::HashMap;
        // 各项目的记忆总数（分母）
        let mut proj_total: HashMap<String, usize> = HashMap::new();
        for m in all {
            *proj_total
                .entry(m.project.as_deref().unwrap_or("_global_").to_string())
                .or_insert(0) += 1;
        }
        let df = self.entity_df_map(all);

        let mut out: HashMap<(String, EntityKind), (usize, usize)> = HashMap::new();
        for (((proj, name), kind), c) in df {
            let total = proj_total.get(&proj).copied().unwrap_or(0);
            if is_hub_entity(c, total) {
                // 同一实体可能命中多个项目：保留 df 最大（最泛化）的那次
                let entry = out.entry((name.clone(), kind)).or_insert((c, total));
                if c > entry.0 {
                    *entry = (c, total);
                }
            }
        }
        out
    }

    /// 列出被判为 hub 的实体及其频次（**让过滤可见，而非静默**）
    ///
    /// **为什么必须提供此查询**：hub 过滤会**丢弃**部分关联。若用户不知道
    /// "哪些关联被丢了、为什么丢"，就会把过滤后的稀疏结果误读为"没有关联"——
    /// 这与此前 §3.42.5 批评过的"静默丢字段"是同一类失败。
    /// 因此过滤规则必须**可查询、可解释**。
    ///
    /// 返回 `(实体名, 类型, df, 所属项目内的记忆数)`，按 df 降序。
    /// **注意第 4 项分母是"该项目内的记忆数"**，不是全库总数（§3.49 修正）。
    pub fn hub_entities(
        &self,
    ) -> Result<Vec<(String, EntityKind, usize, usize)>, PersistenceError> {
        let all = self.load_cached()?;
        let mut out: Vec<(String, EntityKind, usize, usize)> = self
            .hub_entity_set(&all)
            .into_iter()
            .map(|((name, kind), (c, total))| (name, kind, c, total))
            .collect();
        out.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        Ok(out)
    }

    /// 取（或按数据版本重建）全库联想统计表的缓存（v0.9.13）
    ///
    /// # 前置条件（调用方必须满足）
    ///
    /// `all` 必须是 [`Self::load_cached`] 刚取出的全量快照。本方法用
    /// [`crate::memory_store_cache::MemoryStoreCache::data_version`] 判断缓存的表是否
    /// 与该快照同源：版本相等 ⇒ 中间没有任何写入 ⇒ 表的内容与"基于 `all` 重建"
    /// **逐字节一致**（三张表都是 `all` 的纯函数）。
    ///
    /// # 为什么返回 `Arc`
    ///
    /// 调用点需要同时持有三张表的引用；直接返回 `Ref<'_, AssocTables>` 会让
    /// 「借出期间再次取表」自锁。`Arc` 克隆是常数成本，且允许在持表期间继续写缓存。
    fn assoc_tables(&self, all: &[Arc<Memory>]) -> std::sync::Arc<AssocTables> {
        let version = self.cache.data_version();
        if let Some(cached) = self.assoc_tables_cache.lock_recover().as_ref() {
            if cached.version == version {
                return std::sync::Arc::clone(cached);
            }
        }
        let built = std::sync::Arc::new({
            let hub_set = self.hub_entity_set(all);
            // 实体索引 / 反向谱系索引：单次全库遍历，下标自然按 `all` 顺序升序
            // ⇒ 与"逐起点全库扫描"的产出顺序逐条一致（确定性不变）。
            // hub 实体不入实体索引：`associations_in` 本就会跳过它们。
            let mut entity_index: std::collections::HashMap<(String, EntityKind), Vec<usize>> =
                std::collections::HashMap::new();
            let mut source_index: std::collections::HashMap<String, Vec<usize>> =
                std::collections::HashMap::new();
            let mut event_index: std::collections::HashMap<String, Vec<usize>> =
                std::collections::HashMap::new();
            for (i, m) in all.iter().enumerate() {
                for e in &m.entities {
                    if hub_set.contains_key(&(e.name.clone(), e.kind)) {
                        continue;
                    }
                    entity_index
                        .entry((e.name.clone(), e.kind))
                        .or_default()
                        .push(i);
                }
                for sid in &m.source_ids {
                    source_index.entry(sid.clone()).or_default().push(i);
                }
                if let Some(ref ev) = m.event_id {
                    event_index.entry(ev.clone()).or_default().push(i);
                }
            }
            AssocTables {
                version,
                hub_set,
                auto_event_map: Self::auto_event_map(all),
                event_index,
                source_index,
                entity_index,
                artifact_tabs: self.artifact_tables(all),
            }
        });
        *self.assoc_tables_cache.lock_recover() = Some(std::sync::Arc::clone(&built));
        built
    }

    /// 取（或重建）artifact 两张表，并复用按正文指纹缓存的抽取结果
    ///
    /// 与 [`build_artifact_tables`] 的区别仅在于"缓存由谁持有"：
    /// 抽取结果挂在 `MemoryStore::artifact_cache` 上，跨检索/跨写入存活，
    /// 只有正文真正变化的那几条会重新抽取。
    fn artifact_tables(&self, all: &[Arc<Memory>]) -> ArtifactTables {
        let started = std::time::Instant::now();
        let mut cache = self.artifact_cache.lock_recover();
        let (tables, hits) = build_artifact_tables(all, &mut cache);
        if std::env::var("LRC_TIMING")
            .map(|v| v == "1")
            .unwrap_or(false)
        {
            eprintln!(
                "[LRC·计时] artifact_tables 库={} 复用={} 重算={} 耗时={:.3}s",
                all.len(),
                hits,
                all.len().saturating_sub(hits),
                started.elapsed().as_secs_f64()
            );
        }
        tables
    }

    /// 记忆的关联图谱：以一条记忆为起点，推导它的多类型关联
    ///
    /// 返回 **结构化关联**（非排序列表）：每条关联带 `relation` 类型与 `why` 解释。
    /// 这是"联想"的载体——不同类型的关联并存，而非单一相似度排序。
    ///
    /// 关系类型：
    /// - `same_event` — 来自同一次经历（依据：相同 event_id）
    /// - `shared_entity` — 共享实体（依据：实体名+类型相同）
    /// - `derived_from` — 谱系衍生（依据：source_ids 互指）
    ///
    /// **hub 实体过滤（v0.9.7，PREREG §3.45.5）**：
    /// 过于泛化的实体（如项目名，出现在 70% 的记忆里）其"共享"近乎恒真，
    /// 会产生海量**零区分度的假关联**（实测 95.7% 的 shared_entity 来自两个项目名）。
    /// 此类实体在本方法中被**跳过**，其判定规则见 [`Self::hub_entities`]。
    ///
    /// **为什么过滤而非降权**：假关联比无关联更糟——它会污染用户对系统的信任
    /// （§3.45.5）。而降权只是把噪声排后，用户仍会看到它们。
    /// 被过滤的实体可通过 [`Self::hub_entities`] 显式查询（保证过滤**可见**，非静默）。
    pub fn associations(
        &self,
        memory_id: &str,
    ) -> Result<Vec<MemoryAssociation>, PersistenceError> {
        let all = self.load_cached()?;

        // 三张全库统计表走**按数据版本失效**的缓存（v0.9.13）：
        // 数据未变时不再每次重建（449k 条库上建表需 17s），且内容逐字节一致。
        let tables = self.assoc_tables(&all);
        // id → 记忆 的一次性索引（`associations_in` 内三处 id 查找原为 O(N)
        // 线性扫描，其中两处在循环体内 ⇒ 逐候选 × 库规模。详见其文档。）
        let by_id: std::collections::HashMap<&str, &Memory> =
            all.iter().map(|m| (m.id.as_str(), m.as_ref())).collect();

        Ok(Self::associations_in(&all, &by_id, memory_id, &tables))
    }

    /// **带可见性过滤**的关联查询（v0.9.11 / G3 / CR-03）。
    ///
    /// ## 为什么需要
    /// [`Self::associations`] 是**存储层**语义：它不做任何可见性判断。HTTP/MCP 出口若直接
    /// 暴露，会把**其他 user / session** 的记忆以 `content_preview` 形式泄漏出去 —— 这正是
    /// CR-03（审计发现 `/v1/memories/associations` 与 `association-graph` 此前**连归属参数
    /// 都没有**，恒以"全可见"返回）。
    ///
    /// ## 契约（**fail-closed**）
    /// - `scope = None` ⇒ 全可见（本地可信域行为不变，与 [`is_visible`] 一致）
    /// - anchor 自身不可见 ⇒ 返回**空**（否则"越权锚点"本身即构成信息泄漏）
    /// - peer 记忆**查不到** 或 `!is_visible(peer)` ⇒ **剔除**（而非放行）
    pub fn associations_scoped(
        &self,
        memory_id: &str,
        scope: &Option<PrivacyScope>,
    ) -> Result<Vec<MemoryAssociation>, PersistenceError> {
        let all = self.associations(memory_id)?;
        let memories = self.load_cached()?;
        let by_id: std::collections::HashMap<&str, &Memory> = memories
            .iter()
            .map(|m| (m.id.as_str(), m.as_ref()))
            .collect();
        // v0.11：过期记忆与不可见记忆同等处理（与 recall / list / stored-edges 一致）。
        let visible = |m: &Memory| !m.is_expired() && is_visible(m, scope);
        // anchor 不可见（或不存在、或已过期）⇒ 空结果
        match by_id.get(memory_id) {
            Some(anchor) if visible(anchor) => {}
            _ => return Ok(Vec::new()),
        }
        Ok(all
            .into_iter()
            .filter(|a| {
                by_id
                    .get(a.memory_id.as_str())
                    .map(|m| visible(m))
                    .unwrap_or(false) // 查不到 ⇒ 不可见（fail-closed）
            })
            .collect())
    }

    /// **带可见性过滤**的关联图（v0.9.11 / G3 / CR-03）。契约同 [`Self::associations_scoped`]。
    ///
    /// 除过滤 nodes/edges 外，还**重算** `direct_count` / `indirect_count` —— 否则计数本身会
    /// 泄漏"存在多少不可见邻居"。只要发生过滤即置 `truncated = true`，
    /// 避免调用方把"被裁剪的图"误当完整图。
    pub fn association_graph_scoped(
        &self,
        memory_id: &str,
        max_nodes: usize,
        scope: &Option<PrivacyScope>,
    ) -> Result<AssociationGraph, PersistenceError> {
        let graph = self.association_graph(memory_id, max_nodes)?;
        let memories = self.load_cached()?;
        let by_id: std::collections::HashMap<&str, &Memory> = memories
            .iter()
            .map(|m| (m.id.as_str(), m.as_ref()))
            .collect();
        // v0.11：过期记忆与不可见记忆同等处理。
        let is_live_visible = |m: &Memory| !m.is_expired() && is_visible(m, scope);
        if !by_id
            .get(memory_id)
            .map(|m| is_live_visible(m))
            .unwrap_or(false)
        {
            // anchor 不可见 ⇒ 空图（保留 root 便于调用方定位）
            return Ok(AssociationGraph {
                root: graph.root.clone(),
                nodes: Vec::new(),
                edges: Vec::new(),
                direct_count: 0,
                indirect_count: 0,
                truncated: false,
            });
        }
        let visible =
            |id: &str| -> bool { by_id.get(id).map(|m| is_live_visible(m)).unwrap_or(false) };
        let total_nodes = graph.nodes.len();
        let total_edges = graph.edges.len();
        let nodes: Vec<crate::memory_store_types::GraphNode> = graph
            .nodes
            .into_iter()
            .filter(|n| visible(&n.memory_id))
            .collect();
        let edges: Vec<GraphEdge> = graph
            .edges
            .into_iter()
            .filter(|e| visible(&e.from) && visible(&e.to))
            .collect();
        let direct_count = edges.iter().filter(|e| e.hops == 1).count();
        let indirect_count = edges.iter().filter(|e| e.hops >= 2).count();
        // 被裁剪过的图**不是**完整图：如实标记，避免下游误判
        let filtered_any = nodes.len() != total_nodes || edges.len() != total_edges;
        Ok(AssociationGraph {
            root: graph.root,
            nodes,
            edges,
            direct_count,
            indirect_count,
            truncated: graph.truncated || filtered_any,
        })
    }

    /// 计算**自动事件**分组（v0.9.8）：`memory_id -> 同一次自动经历的其他记忆`
    ///
    /// **为什么需要它**：`event_id` 实测填写率 0%（§3.51），记录层联想因此
    /// 产出恒为 0。本函数用**客观事实**（同项目 + 同小时写入）推断"同一次经历"，
    /// 零填写负担，实测覆盖 70.7%（global）/ 90.4%（dev）。
    ///
    /// **必须做成"一次算全库"而非"逐条算"**：分组需要先按 (项目, 小时桶)
    /// 聚合并算时间跨度——逐条计算会退化为 O(N²)。故本函数一次遍历建表，
    /// 供 [`Self::associations_in`] 以 O(1) 查表。
    ///
    /// ★2026-09-18 修正悬空引用：原文指向 `Self::associations_in_with_auto`，
    /// 但该函数**全仓不存在**（已合并进 `associations_in` 的 `auto_events` 参数）
    /// ⇒ 读者按图索骥会找不到实现。改为实际消费方 `associations_in`。
    ///
    /// **⭐ 批量写入必须排斥**（见 [`AUTO_EVENT_MIN_SECS_PER_MEMORY`]）：
    /// 实测坏桶（脚本导入/测试注入）的时间戳**集中在几秒内**，桶内内容
    /// 互相无关；若纳入会产生海量假关联。
    ///
    /// **仅对 `memory_type == Experience` 生效**吗？——不。
    /// 实测候选以 `decision`(69%) / `fact`(30%) 为主（§3.51.3 抽样显示
    /// 它们确像"某次工作会话产出的结论"），故**不按类型限制**，
    /// 否则会把绝大多数真实候选排除在外。类型由调用方的 filter 决定。
    fn auto_event_map(
        all: &[Arc<Memory>],
    ) -> std::collections::HashMap<String, Vec<(String, i64, String)>> {
        use std::collections::HashMap;
        /// 自动事件 ID 前缀：与手填 `event_id` **显式区分**
        ///（用户可能在 `why` 中看到，必须能分辨这是系统推断而非人工填写）
        const AUTO_PREFIX: &str = "auto:";

        // 分桶键 = (项目, 小时窗口序号)。用时间戳整除窗口得到**稳定序号**，
        // 避免依赖字符串格式化（跨时区/格式差异会导致同组被拆散）。
        let mut buckets: HashMap<(String, i64), Vec<(&Memory, i64)>> = HashMap::new();
        for m in all {
            let Some(ts) = m.created_at.timestamp_nanos_opt() else {
                continue;
            };
            let secs = ts / 1_000_000_000;
            let proj = m.project.as_deref().unwrap_or("_global_").to_string();
            let slot = secs.div_euclid(AUTO_EVENT_WINDOW_SECS);
            buckets.entry((proj, slot)).or_default().push((m, secs));
        }

        let mut out: HashMap<String, Vec<(String, i64, String)>> = HashMap::new();
        for ((proj, slot), members) in buckets {
            let count = members.len();
            if count < 2 {
                continue; // 单条构不成"共同经历"
            }
            let min_t = members.iter().map(|(_, t)| *t).min().unwrap_or(0);
            let max_t = members.iter().map(|(_, t)| *t).max().unwrap_or(0);
            let span = max_t - min_t;
            if !is_auto_event_cluster(count, span) {
                // 批量写入（脚本导入/测试注入）：时间过度集中 ⇒ 不是一次经历
                continue;
            }
            // 事件 ID 含项目与窗口序号：稳定、可复现、与真实 event_id 不冲突
            let auto_id = format!("{}{}-{}", AUTO_PREFIX, proj, slot);
            for (m, _t) in &members {
                // 记录 (对方 id, 时间戳, 自动事件 ID)，供关联推导与 why 生成
                out.entry(m.id.clone()).or_default().extend(
                    members
                        .iter()
                        .filter(|(o, _)| o.id != m.id)
                        .map(|(o, ot)| (o.id.clone(), *ot, auto_id.clone())),
                );
            }
        }
        out
    }

    /// 在**已加载的全量记忆**上推导关联（纯函数：不触 I/O、不重算 hub）
    ///
    /// **为什么要抽出来**（v0.9.8）：检索主路径需要对若干条已入选记忆批量展开
    /// 关联。若逐条调用 [`Self::associations`]，每条都会 `load_cached()` +
    /// 全库重算 hub 实体 + 全库重建自动事件表（3 次 O(N) 扫描），
    /// 在检索热路径上不可接受。抽出后主路径**只加载/统计一次**，
    /// 再对 k 条记忆复用。
    ///
    /// **为什么不是"在主路径里重新实现一遍规则"**：检索时用的关联
    /// 必须与详情页看到的关联**完全同源**，否则两处漂移——
    /// 用户会发现"检索说有关联、点进去却没有"。故主路径复用本函数。
    ///
    /// **为什么 `auto_events` 必须由调用方传入**（而非本函数内自建）：
    /// 自动事件分组是**全库统计量**（需先按 (项目,窗口) 聚合再算跨度），
    /// 放在本函数内会把 O(N) 建表塞进"每起点一次"的循环里。
    ///
    /// **为什么 `artifact_tabs` 也必须由调用方传入**（v0.9.8 同款理由）：
    /// artifact 的占比表与倒排表都是**全库统计量**（需遍历全库抽取 + 按项目聚合），
    /// 同理不能放进"每起点一次"的循环。
    ///
    /// # 为什么要传 `by_id`（2026-10-14）
    ///
    /// 本函数内部有**三处"按 id 取记忆"**，原写作 `all.iter().find(...)`
    /// ⇒ O(N) 线性扫描，其中两处**位于循环体内**，单次调用退化为
    /// `O(候选数 × 库规模)`：
    ///
    /// | 位置 | 原写法 | 复杂度 |
    /// |---|---|---|
    /// | 锚点 | `all.iter().find(m.id == memory_id)` | O(N) |
    /// | ④ 自动事件 peer | `all.iter().find(...)`（**逐 peer**） | **O(peers × N)** |
    /// | ⑥ 产物成员 | `all.iter().find(...)`（**逐成员**） | **O(members × N)** |
    ///
    /// 改为查表后三处均为 **O(1)**，且**结果逐字节一致**（id 唯一 ⇒ "首个匹配"
    /// 与"表命中"必然同一条）。`by_id` 由调用方**一次性**构建，不在本函数内重建
    /// （否则每次调用都要重建一次全库哈希表）。
    ///
    /// ⚠️ **如实留档（避免后人误判优先级）**：在 6,000 条预演库上，
    /// 本次改动**没有**带来可测的收益——逐种子耗时改动前后均为 `0.131~0.143s`。
    /// 也就是说，此处虽然**复杂度确实更差**，但在该数据规模下**不是**瓶颈
    /// （真实库中 `auto_events` 的 peers 与其产物成员数都不大）。
    /// 同一轮实测定位到的真正大头在**调用方**：`:expand_associations` 的分组排序
    /// 在**比较器内重算** `content_words`（见该处注释，单一改动即 9×）。
    /// 本改动**保留**是因为它是严格的复杂度改进，且在候选数增长时才会显形。
    fn associations_in(
        all: &[Arc<Memory>],
        by_id: &std::collections::HashMap<&str, &Memory>,
        memory_id: &str,
        tables: &AssocTables,
    ) -> Vec<MemoryAssociation> {
        // 全库统计表 + 三张反向索引统一从 `tables` 取用（参数过多会触发
        // clippy::too_many_arguments，且这些表本就同源、同版本、同生命周期）。
        let hub_set = &tables.hub_set;
        let auto_events = &tables.auto_event_map;
        let artifact_tabs = &tables.artifact_tabs;
        let source_index = &tables.source_index;
        let entity_index = &tables.entity_index;
        let event_index = &tables.event_index;
        let Some(anchor) = by_id.get(memory_id).copied() else {
            return Vec::new();
        };

        // 临时分段诊断（LRC_TIMING=1）：用于定位「逐种子」剩余 0.19s/种子的归属。
        let __t_ai = std::time::Instant::now();
        let mut __dbg_peers: usize = 0;
        let mut __dbg_art_members: usize = 0;

        let mut out: Vec<MemoryAssociation> = Vec::new();

        // ① 共同经历（event_id 相同）
        //
        // ★ 2026-10-30：改走 `event_index`（原为每种子全库扫描 ≈ 0.18s/种子）。
        if let Some(ref ev) = anchor.event_id {
            if let Some(idxs) = event_index.get(ev.as_str()) {
                for &idx in idxs {
                    let m = &all[idx];
                    if m.id != anchor.id {
                        out.push(MemoryAssociation {
                            memory_id: m.id.clone(),
                            relation: "same_event".to_string(),
                            why: format!("同一次经历（event_id={}）", ev),
                            content_preview: m.content.chars().take(120).collect(),
                        });
                    }
                }
            }
        }

        // ② 共享实体（名称+类型均相同），跳过 hub 实体
        for e in &anchor.entities {
            if hub_set.contains_key(&(e.name.clone(), e.kind)) {
                continue; // 过于泛化：共享近乎恒真，关联无区分度
            }
            // ★ 2026-10-30：改走 `entity_index`（原为每实体全库扫描）。
            let Some(member_idxs) = entity_index.get(&(e.name.clone(), e.kind)) else {
                continue;
            };
            for &idx in member_idxs {
                let m = &all[idx];
                if m.id == anchor.id {
                    continue;
                }
                // 去重：同一目标记忆若已由"共同经历"关联，则不再重复加入
                if out
                    .iter()
                    .any(|a| a.memory_id == m.id && a.relation == "shared_entity")
                {
                    continue;
                }
                out.push(MemoryAssociation {
                    memory_id: m.id.clone(),
                    relation: "shared_entity".to_string(),
                    why: format!(
                        "{}「{}」（{}）",
                        relation_label("shared_entity"),
                        e.name,
                        e.kind.as_str()
                    ),
                    content_preview: m.content.chars().take(120).collect(),
                });
            }
        }

        // ③ 谱系关联（source_ids）—— **双向**（v0.9.8 §3.55）
        //
        // 此前只做**单向**：仅当锚点自己有 `source_ids` 时才产出关联
        //（即只有"结晶产物"能联想到"它的来源"）。
        // 但记录本身是**双向可读**的：来源记忆同样能联想到"我被结晶成了什么"。
        // **实测定标**（`temp/multidim-input-measure.py`，global 4485 条）：
        // 单向覆盖 93 条（2.07%）→ 双向 383 条（**8.54%**，**4.1×**）。
        //
        // **为什么不复用同一个 relation 名**：方向语义不同。
        // `derived_from` = "我由它衍生"；反向 = "它被结晶成了我"。
        // 用同一个名字会让前端画成同向边（`GraphEdge.symmetric` 判定依赖
        // relation），用户会误读"谁来自谁"——承 §3.53「证据要可区分」的原则。
        if !anchor.source_ids.is_empty() {
            // ★ 2026-10-30：改走 id 直取 + 下标排序（原为全库扫描 ≈ 0.18s/种子）。
            //   `by_id` 只是哈希表，取不到下标；这里用"指针在 `all` 数组内的偏移"
            //   还原下标（纯整数运算，不解引用、不越界），再升序排序
            //   ⇒ 产出顺序与原「按 `all` 顺序过滤」逐条一致。
            // ★ 2026-11-05（读并发改造）：`all` 元素已由 `Memory` 改为 `Arc<Memory>`，
            //   原"指针偏移 / size_of::<Memory>()"的下标还原失效（`by_id` 存的是
            //   `&Memory`，指向 Arc 内部堆地址，不在 `all` 数组内）。
            //   改用 id 线性查找还原下标：`source_ids` 通常 <10 条，O(N×k) 可接受。
            let mut idxs: Vec<usize> = anchor
                .source_ids
                .iter()
                .filter_map(|sid| all.iter().position(|m| m.id == *sid))
                .collect();
            idxs.sort_unstable();
            for idx in idxs {
                let m = &all[idx];
                out.push(MemoryAssociation {
                    memory_id: m.id.clone(),
                    relation: "derived_from".to_string(),
                    why: format!("由来源「{}」衍生", m.id),
                    content_preview: m.content.chars().take(120).collect(),
                });
            }
        }
        // ★ 2026-10-30（性能回归修复）：去重集合化。
        //   原实现对**每个候选**都 `out.iter().any(...)` 线性扫一遍已产出集合，
        //   自动事件通道的同项目同小时桶在 46.7 万条库上可达数千条 ⇒ O(n²)
        //   字符串比较，线上实测占「逐种子」段 2.9s 的绝大部分。
        //   改成一次快照的 HashSet 后为 O(1) 查表，**产出顺序与集合内容不变**
        //   （只用于"是否已存在"的布尔判定）。
        if let Some(referrers) = source_index.get(&anchor.id) {
            let mut seen_ids: std::collections::HashSet<String> =
                out.iter().map(|a| a.memory_id.clone()).collect();
            for &idx in referrers {
                let m = &all[idx];
                if m.id == anchor.id || seen_ids.contains(&m.id) {
                    continue;
                }
                seen_ids.insert(m.id.clone());
                out.push(MemoryAssociation {
                    memory_id: m.id.clone(),
                    relation: "crystallized_into".to_string(),
                    why: format!(
                        "被结晶为合成记忆（该记忆由 {} 条来源融合而成）",
                        m.source_ids.len()
                    ),
                    content_preview: m.content.chars().take(120).collect(),
                });
            }
        }

        // ④ 自动事件（v0.9.8）：系统按「同项目 + 同窗口」推断的「同一次经历」
        //
        // 与 ① 的**关键区别**：① 依据 `event_id` 是**知情者的断言**，
        // 本规则依据写入时间是**系统的事实统计**。二者可信度不同，
        // 故**必须分类型标注**，让用户自己判断依据强度（承 §3.53 原则）。
        if let Some(peers) = auto_events.get(&anchor.id) {
            __dbg_peers = peers.len();
            // ★ 2026-10-30：去重集合快照（原为逐 peer 线性扫 `out`，同小时大桶下 O(n²)）。
            //   只收 `same_event` 类型的 id，与原判据 `relation == "same_event"` 等价；
            //   本段自己产出的是 `same_event_auto`，不参与该判据 ⇒ 快照即可。
            let same_event_ids: std::collections::HashSet<String> = out
                .iter()
                .filter(|a| a.relation == "same_event")
                .map(|a| a.memory_id.clone())
                .collect();
            let anchor_ts = anchor
                .created_at
                .timestamp_nanos_opt()
                .map(|n| n / 1_000_000_000)
                .unwrap_or(0);
            for (peer_id, peer_ts, auto_id) in peers {
                // 去重：同一目标若已由 ①（更强依据）关联，则不再重复加入
                if same_event_ids.contains(peer_id.as_str()) {
                    continue;
                }
                let Some(peer) = by_id.get(peer_id.as_str()).copied() else {
                    continue;
                };
                // 时间间隔写进 why：这是用户**唯一能自行复核**的客观量
                //（"相隔 12 分钟"比"同一小时"信息量大得多）
                //
                // **必须区分分钟/秒**：实测一个桶内可能既有间隔数十分钟的
                // 记录，也有**同一秒**写入的两条。若统一按分钟取整，
                // 后者会显示"相隔约 0 分钟"——不仅无信息量，还掩盖了
                // "这两条可能是批量写入"这一用户本该看到的线索。
                let gap_secs = (anchor_ts - *peer_ts).abs();
                let gap_desc = if gap_secs >= 60 {
                    format!("相隔约 {} 分钟", gap_secs / 60)
                } else {
                    format!("相隔 {} 秒", gap_secs)
                };
                out.push(MemoryAssociation {
                    memory_id: peer_id.clone(),
                    relation: "same_event_auto".to_string(),
                    why: format!(
                        "{}（{}，{}）",
                        relation_label("same_event_auto"),
                        auto_id,
                        gap_desc
                    ),
                    content_preview: peer.content.chars().take(120).collect(),
                });
            }
        }

        // ⑤ 演进（v0.9.8 §3.55）：依据 `version_history`——**同一件事被更新过**
        //
        // **为什么这条规则不需要新的输入**：`version_history` 是每次修正
        // 记忆时**系统自动**存档的旧内容，不依赖用户填写、不依赖相似度猜测。
        // 它是"这条记忆确实被替换过"的**直接证据**。
        //
        // ⚠ **本轮同时修了一个根因**：写入路径合并相似记忆时，
        // 旧内容被直接覆盖、从不存档（实测 96.8% 的更新未留痕）。
        // 若不修，本条规则只在极少数"手动修正"的记忆上生效（全库 15 条）。
        //
        // **为什么不用"新旧内容相似度"判演进**：相似 ≠ 同一件事被更新。
        // "我爱吃苹果"与"我爱吃苹果派"高度相似，但并非演进关系。
        // 相似度只能产生**猜测**，而版本历史是**事实**（承 §3.53 的原则）。
        //
        // **为什么只在 `why` 中给出旧版本、不产出独立节点**：
        // 旧版本内容**不是另一条记忆**（没有自己的 ID，也不该被检索到）。
        // 若伪造一个 ID 塞进 `memory_id`，下游的"排除已在结果中""可见性过滤"
        // 都会因为查不到该 ID 而静默丢弃它——产出一条用不了的关系。
        // 故演进信息**附在锚点自身的 why 里**，由前端在展开时展示。
        if !anchor.version_history.is_empty() {
            let mut versions: Vec<String> = anchor
                .version_history
                .iter()
                .map(|v| {
                    format!(
                        "第 {} 版（{}）",
                        v.version,
                        v.updated_at.format("%Y-%m-%d %H:%M")
                    )
                })
                .collect();
            versions.sort();
            out.push(MemoryAssociation {
                memory_id: anchor.id.clone(), // 自指：表示"这是关于自身的演变线索"
                relation: "evolved_from".to_string(),
                why: format!(
                    "这条记忆被更新过 {} 次：{}",
                    versions.len(),
                    versions.join("、")
                ),
                content_preview: anchor
                    .version_history
                    .last()
                    .map(|v| v.content.chars().take(120).collect())
                    .unwrap_or_default(),
            });
        }

        // ⑥ 共享产物标识符（v0.9.8，PREREG_MEMORY_ASSOCIATION.md）
        //
        // **为什么需要这条规则**：② `shared_entity` 依赖人工填 `entities`，
        // 实测填写率 **0.00%** ⇒ 在真实库上**产出恒为 0**。本规则是它的
        // **零填写负担客观替代路径**（§3.54.8 方法论 110 的规范要求）。
        //
        // **与 ② 的关系**：**同一关系语义**（跨经历引用同一具体对象），
        // 但**证据来源不同** —— ② 是**知情者断言**（人填），
        // 本条是**系统形态检出**（从正文识别产物标识符）。
        // 依 §3.53「证据要可区分」原则，**必须独立命名**，让用户判断依据强度
        //（与 `same_event` / `same_event_auto` 的拆分同构）。
        //
        // **为什么它是"形态检出"而非"语义推断"**：见 [`HUB_ARTIFACT_DF_RATIO`]
        // 的文档——「`app.js` 是文件名」只由字符本身决定，不需要"对世界做判断"，
        // 属 §3.44.5 明文允许的「格式化/校验」类。
        //
        // **不回写 `entities` 字段**：本维度**只产出关联、不修改记忆**——
        // 一旦回写，用户就无法分辨"哪些实体是 AI 填的、哪些是系统检出的"，
        // 知情者断言的证据强度会被系统检出污染（这是本轮刻意守住的红线）。
        // ★ 2026-10-30：共享实体 id 集合快照（原为逐成员线性扫 `out`；
        //   产物成员可达数百 ⇒ O(n²)）。判据集合 = `shared_entity`，与原文一致；
        //   本段产出的是 `shared_artifact`，不参与该判据 ⇒ 快照即可。
        let shared_entity_ids: std::collections::HashSet<String> = out
            .iter()
            .filter(|a| a.relation == "shared_entity")
            .map(|a| a.memory_id.clone())
            .collect();
        for art in extract_artifacts(&anchor.content) {
            if artifact_tabs.is_skipped(&art) {
                // hub（过泛化 ⇒ 共享近乎恒真 ⇒ 零区分度）
                // 或成员不足 2 条（无关联对可言）
                continue;
            }
            let Some(ids) = artifact_tabs.members.get(&art) else {
                continue;
            };
            __dbg_art_members += ids.len();
            let (df, total) = artifact_tabs.ratio.get(&art).copied().unwrap_or((0, 0));
            for other in ids {
                if other == &anchor.id {
                    continue;
                }
                let Some(peer) = by_id.get(other.as_str()).copied() else {
                    continue;
                };
                // 去重：同一目标若已由更强的"人工实体"关联（②），不再重复加入
                if shared_entity_ids.contains(other.as_str()) {
                    continue;
                }
                out.push(MemoryAssociation {
                    memory_id: other.clone(),
                    relation: "shared_artifact".to_string(),
                    // `why` 必须含**具体产物名**（承方法论 105：解释要解释到
                    // 可核验的具体对象），并按 §3.53 标注**证据来源**
                    //（"系统识别" 而非"你填的"），让用户能自行判断可信度。
                    // 括号内给出该产物在库中的覆盖度（df/项目内总数），
                    // 这是用户**唯一能自行复核"它是否过于泛化"**的客观量。
                    why: format!(
                        "{}（系统识别「{}」，库内 {} 条出现过 / 该项目共 {} 条）",
                        relation_label("shared_artifact"),
                        art,
                        df,
                        total
                    ),
                    content_preview: peer.content.chars().take(120).collect(),
                });
            }
        }

        if std::env::var("LRC_TIMING")
            .map(|v| v == "1")
            .unwrap_or(false)
        {
            let elapsed = __t_ai.elapsed().as_secs_f64();
            if elapsed > 0.02 {
                eprintln!(
                    "[LRC·计时] associations_in peers={} artifact_members={} out={} 耗时={:.3}s",
                    __dbg_peers,
                    __dbg_art_members,
                    out.len(),
                    elapsed
                );
            }
        }

        out
    }

    /// 为**一批检索结果**计算「为什么这条会出现」的可复核理由（v0.9.8）
    ///
    /// # 为什么需要它（用户裁定 + 实测）
    ///
    /// 用户对道体的定位裁定（逐字）：「道体不是检索器、不是排序器、不是分类器，
    /// 是**关系与规则的推理引擎**」「道体要做的不是"匹配"，是**解释关联**」。
    /// 实测（`temp/assoc-gua-necessity7.py`）：元数据作**召回器**时相对 BGE 冗余
    /// （关系对落 BGE top-20 的比例 16.0~44.0%，随机仅 1.6%），作**解释器**时
    /// 覆盖率 60.8% vs 随机 8.1%（**7.5×**）⇒ 价值在解释，不在召回。
    ///
    /// 但生产上**主检索结果从不带理由**：搜索结果卡片只显示通路标签
    /// （"快速 + 深度 · 贡献 0.0164"），而 [`Self::associations_in`] 里
    /// 精心写好的 `why`（含具体产物名、覆盖度、时间间隔）只在详情页/联想分区出现。
    /// 本方法把记录层理由接到**检索出口**。
    ///
    /// # 判据来源（已实测，避免造出低价值机制）
    ///
    /// **不用「对查询的理由」**：实测（`temp/assoc-why-hitrate.py`，真实库 1294 条）
    /// 真实短查询的实词 token 中位仅 **2 个**，87% 的结果都是"词面命中查询词"
    /// ⇒ 显示"这条含你搜的词"是**同义反复**（用户本来就知道），零重合（纯语义）
    /// 仅占 0~2.6% ⇒ 该口径**不足以支撑功能**。
    ///
    /// **用「与结果集内兄弟的关系」**：实测（`temp/assoc-sibling-coverage.py`）
    /// 结果集内至少有一条兄弟关系的结果占 **68.1%（关键词型）/ 59.3%（短查询）**
    /// ⇒ 可挂在多数卡片上。且这正是用户举例的原话
    /// （「"同项目"、"共享 memory_store.rs"、"同标签 daoti 且间隔3小时"」）。
    ///
    /// # 边界（刻意守住的红线）
    ///
    /// 1. **只产出理由，不改排序**：返回 `id -> why` 映射供展示，
    ///    调用方不得据此调分（与 §3.48「联想不并入排序」同纪律）。
    /// 2. **不做自动推断**：理由**全部来自已有记录**（`project` / 正文形态 /
    ///    时间 / `event_id` / `source_ids`），不引入任何新的语义判断
    ///    （承 §3.44.5 与六钥匙判据：形态问题可自动，语义问题留知情者）。
    /// 3. **证据强度必须可区分**：不同来源的理由前缀不同
    ///    （「同项目」vs「系统识别」vs「同一次经历」），用户据此判断可信度
    ///    （承 §3.53）。
    /// 4. **不静默**：无理由的记忆不出现在返回映射中，调用方据此展示空态；
    ///    绝不编造一个"弱理由"填满每个位置。
    ///
    /// # 参数
    /// - `results`：本次检索的结果集（**顺序即展示顺序**，理由按此顺序取最优）
    /// - 返回：`记忆 ID -> 人类可读理由`（仅含**确有理由**的条目）
    pub fn result_reasons(
        &self,
        results: &[Memory],
    ) -> Result<std::collections::HashMap<String, String>, PersistenceError> {
        if results.len() < 2 {
            // 单条结果没有"兄弟关系"可言（同一次经历也需要至少两条才算共同经历）
            return Ok(std::collections::HashMap::new());
        }
        let mut out: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let artifacts: Vec<Vec<String>> = results
            .iter()
            .map(|m| extract_artifacts(&m.content))
            .collect();

        for (i, anchor) in results.iter().enumerate() {
            let mut best: Option<(u8, String)> = None;
            for (j, peer) in results.iter().enumerate() {
                if i == j {
                    continue;
                }
                if let Some((prio, why)) =
                    Self::pair_reason(anchor, peer, &artifacts[i], &artifacts[j])
                {
                    // 取**证据最强**（prio 最小）的一条作为卡片理由
                    match &best {
                        Some((bp, _)) if *bp <= prio => {}
                        _ => best = Some((prio, why)),
                    }
                }
            }
            if let Some((_, why)) = best {
                out.insert(anchor.id.clone(), why);
            }
        }
        Ok(out)
    }

    /// 判定**两条记忆之间**的记录层理由（供 [`Self::result_reasons`] 调用）
    ///
    /// 返回 `(优先级, 人类可读理由)`；无理由返回 `None`。
    /// 优先级口径与 [`Self::relation_priority`] 同源（数字越小证据越强），
    /// **不新造一套分级**——否则两处漂移后用户看到的强弱顺序会自相矛盾。
    fn pair_reason(
        a: &Memory,
        b: &Memory,
        art_a: &[String],
        art_b: &[String],
    ) -> Option<(u8, String)> {
        // ① 同一次经历（知情者断言，证据最强）
        if let (Some(ea), Some(eb)) = (a.event_id.as_deref(), b.event_id.as_deref()) {
            if !ea.is_empty() && ea == eb {
                return Some((0, format!("与结果内另一条同属一次经历（event_id={ea}）")));
            }
        }
        // ② 谱系互指（source_ids 是直接证据，非推断）
        if a.source_ids.contains(&b.id) {
            return Some((1, "结果内另一条是它的结晶来源".to_string()));
        }
        if b.source_ids.contains(&a.id) {
            return Some((1, "结果内另一条由它结晶而来".to_string()));
        }
        // ③ 共享具体产物（形态检出：由字符本身决定，不涉及语义判断）
        //    必须给出**具体产物名**——只写"共享产物"不可复核（承方法论 105）
        if let Some(shared) = art_a.iter().find(|x| art_b.contains(x)) {
            return Some((
                3,
                format!("与结果内另一条共享「{shared}」（系统从正文识别）"),
            ));
        }
        // ④ 同项目 + 同一时段（统计推断，证据最弱 ⇒ 必须标明这是系统推断）
        if let (Some(pa), Some(pb)) = (a.project.as_deref(), b.project.as_deref()) {
            if !pa.is_empty() && pa == pb {
                if let (Some(ta), Some(tb)) = (
                    a.created_at.timestamp_nanos_opt(),
                    b.created_at.timestamp_nanos_opt(),
                ) {
                    let gap = (ta - tb).abs() / 1_000_000_000;
                    if gap < AUTO_EVENT_WINDOW_SECS {
                        let desc = if gap >= 60 {
                            format!("相隔约 {} 分钟", gap / 60)
                        } else {
                            format!("相隔 {gap} 秒")
                        };
                        return Some((
                            4,
                            format!("与结果内另一条同属「{pa}」的同一时段（{desc}）"),
                        ));
                    }
                }
                return Some((5, format!("与结果内另一条同属项目「{pa}」")));
            }
        }
        None
    }

    /// 由检索结果**联想补全**：找出「本次没召回、但由记录层必然关联」的记忆（v0.9.8）
    ///
    /// # 这一步补的是什么（为什么它是"真正的联想"）
    ///
    /// 在此之前，本项目所有检索通路（fast / deep / RRF）**全部是相似度驱动的**——
    /// 它们只能在"语义相近"的记忆里找。而用户要的能力是：
    /// 查「游西湖」时，把同一次杭州之行的「吃楼外楼」也带出来，
    /// 哪怕两句话**没有一个共同词、语义也不相似**。
    /// 这类连接**不可能**由相似度产生，只能由**记录**（`event_id` / `entities`）
    /// 推导——这就是记录层存在的意义，也是本方法存在的意义。
    ///
    /// **在此之前关联推导已经实现，但只挂在详情页接口上**：
    /// 用户必须"先点开某条记忆"才看得到关联，检索结果本身从不带联想。
    /// 本方法把同一套记录层规则（复用 [`Self::associations_in`]，不重新实现）
    /// 接入检索出口。
    ///
    /// # 设计约束（每条都有理由）
    ///
    /// 1. **不并入排序，单独分区返回**：联想结果的证据性质不同
    ///    （记录必然成立 vs 相似度打分），混排会让调用方误以为二者可比。
    ///    且现有 fast/deep/RRF 的排序质量有大量 A/B 证据支撑，
    ///    不应被一个新通道改变（PREREG §3.48 同理）。
    /// 2. **★必须复用候选可见性规则**：联想是"绕过查询词"直接取记忆，
    ///    若不做隐私/项目/类型过滤，就会成为**绕过权限的后门**——
    ///    这是安全红线，不是体验问题。故本方法显式复用与检索
    ///    相同的过滤谓词（`is_visible` + 类型/项目/标签/重要性）。
    /// 3. **只对已召回的记忆展开**（不扩张检索根集）：联想的价值是
    ///    "把没召回到的补上"，而非"再检一遍"。以已召回的 top-k 为起点，
    ///    既保证联想与本次查询**语义相关**（起点回应了查询），
    ///    又把展开成本限定在 k 次关联查询。
    /// 4. **`read_only` 检索不展开**：P7 主动发现的"零伤害承诺"
    ///    （PREREG §3.1 D3）要求只读检索与基线逐字节一致，
    ///    任何额外产出都必须跳过。
    /// 5. **每条补入记忆附带 `via_*` 溯源**：用户必须能看到
    ///    "它是因为哪条记忆被带上来的"，否则无法判断这个联想是否合理
    ///    （承方法论 105：解释必须解释到具体对象）。
    ///
    /// # 参数
    /// - `seed_ids`：已召回记忆的 ID（联想起点）
    /// - `exclude`：需要排除的"已在结果中"的 ID 集合
    /// - `filter`：**复用检索的过滤条件**（隐私/项目/类型/标签/重要性）
    /// - `max_out`：补入上限（防大簇把输出撑爆）
    ///
    /// # 为什么是 `&self`（v0.9.8 改，2026-11-05 读并发后确认）
    ///
    /// 本方法产出的记录层关系会**延后**写入图存储（见函数尾部），
    /// 因此可在 `&self`（读锁）下执行；实际写图由
    /// [`Self::flush_recall_side_effects`] 在写锁下统一应用。
    pub fn expand_associations(
        &self,
        seed_ids: &[String],
        filter: &RecallFilter,
        max_out: usize,
    ) -> Result<Vec<AssociatedMemory>, PersistenceError> {
        if seed_ids.is_empty() || max_out == 0 {
            return Ok(Vec::new());
        }
        // P7 只读检索必须与基线逐字节一致 ⇒ 不做任何联想补全
        if filter.read_only {
            return Ok(Vec::new());
        }

        let all = self.load_cached()?;

        // 已在结果中的记忆：不再作为联想补入（否则是重复，不是联想）
        let exclude: std::collections::HashSet<&str> =
            seed_ids.iter().map(|s| s.as_str()).collect();

        // ═══ ★★ 为符号层边**预留席位**（2026-09-18 审查 G5a 修复）★★ ═══
        //
        // ## 实测结论（2026-09-18 真实库副本测量，11 组样本；结论已内联于下）
        //
        // 配额（`max_out`，默认 3）原先的分配顺序是：
        //   记录层 1 跳 → 记录层 2 跳 → **符号层落盘边**（最后）。
        //
        // 真实库副本实测（11 组样本）：
        //
        //   | 记录层 1 跳产出 | 样本 | 符号层读回 | 读回率 |
        //   |---|---|---|---|
        //   | ≥3 条（配额吃满） | 10 | 0 | **0%** |
        //   | <3 条（配额有余） | 1 | 1 | **100%** |
        //
        // ⇒ **完美分离**（排除"边没加载/可见性/种子不匹配"等替代解释），
        //   且**记录层 ≥3 条的概率 = 10/11 = 91%**
        // ⇒ 符号层边在真实 recall 中**可读回率 ≈ 0%**，即"接了等于没接"。
        //
        // ## 原注释的假设被实测否定
        //
        // `memory_store.rs` 原注释称「只有配额有余（**真实 recall 的常见情形**）
        // 才出现 2 跳」——实测"有余"仅 **9%**（1/11），与"常见"相反。
        //
        // ## 修法：条件式预留（关键在"条件式"）
        //
        // 若种子节点在图上**确有**可读的边（记录层或符号层），
        // 则把**记录层**可用配额压到 `max_out - 1`，给落盘边留 ≥1 席。
        //
        // ## 修法：为符号层边预留席位（关键在"条件式"）
        //
        // 若种子节点在图上**确有符号层边**，则把**记录层**可用配额压到
        // `max_out - 1`，给那些边留 ≥1 席。
        //
        // **为什么必须"确有边"才预留**：若无收益而仍压缩记录层配额，
        // 就是**白白少产出 1 条**——拿既有能力换一个空的承诺。
        // 故只在真有待读的边时才压缩，其余情形与改动前**逐字节一致**
        // ⇒ 既有配额/轮转/2 跳测试不受影响。
        //
        // ## ★★ 为什么只看**符号层**边（而非"记录层 ∪ 符号层"）
        //
        // 这一点由 `test_symbolic_edges_get_reserved_seat_under_quota_pressure`
        // 实测逼出：初版把"记录层类型"也算作"有待读的边"，结果
        // **并入段把 `same_event` 从图里又读回来一条**，反而挤掉了符号层边。
        //
        // 根因是一个**冗余**：
        //   · 图里的**记录层边**全部是 `expand_associations` 自己写的
        //     （S3 修复后，外部写入已只允许符号层类型）
        //   · 而 `associations_in` **每次都从记忆数据重新算出**同样的关系
        //   ⇒ 把记录层边从图里读回来，是**纯冗余**（同一关系出现两次来源）
        //
        // 而符号层边是**唯一**记录层产出不了的（`cause`/`temporal`/
        // `constraint`/`facilitate`/`coordinate` 由结构算子推导，
        // 由图外的道体服务经 `/external-edge` 写入）
        // ⇒ 并入段只需负责读这一类。
        // ═══ ★预留判据执行位置：见下方 `visible` 闭包**之后** ═══
        //
        // （2026-09-18 审查修复：原实现在此处计算 `has_symbolic_edges`，
        //  但此处 `by_id` / `visible` 尚未就绪 ⇒ 判据只能看出"一端是种子
        //  且是符号层边"，比并入段实际的门槛**宽**，会造成"预留了席位却
        //  并入 0 条"⇒ 净损失 1 条记录层联想。现移到判据可复用的位置。）

        // ★ 分段计时（默认关闭，`LRC_TIMING=1` 时开启）：把"一次性建表"与
        //   "逐种子关联"分开，用于定位本函数在 Full 量级下的成本归属。
        let __a_t0 = std::time::Instant::now();
        // 三张全库统计表走**按数据版本失效**的缓存（v0.9.13）：
        //   命中时这一段从 17.0s 降到 ~0（449k 条库实测），内容与重建逐字节一致。
        //   失效口径见 [`Self::assoc_tables`]：任何写入都会让版本递增 ⇒ 自动重建。
        let __tables = self.assoc_tables(&all);
        // 起点记忆索引（用于填 via_* 溯源字段，同时供 `associations_in` 做 O(1) id 查找）
        let by_id: std::collections::HashMap<&str, &Memory> =
            all.iter().map(|m| (m.id.as_str(), m.as_ref())).collect();
        let __a_tables = __a_t0.elapsed();

        // ★ 可见性判定：与检索路径**同一套规则**（复用谓词，非另写一份）
        // 顺序与 RecallFilter 字段一一对应，便于核对是否漏项。
        let visible = |m: &Memory| -> bool {
            if m.is_expired() {
                return false;
            }
            if let Some(ref mt) = filter.memory_type {
                if m.memory_type != *mt {
                    return false;
                }
            }
            if let Some(ref proj) = filter.project {
                if m.project.as_deref() != Some(proj.as_str()) {
                    return false;
                }
            }
            if !filter.tags.is_empty() && !filter.tags.iter().any(|t| m.tags.contains(t)) {
                return false;
            }
            if let Some(min_imp) = filter.min_importance {
                if m.importance < min_imp {
                    return false;
                }
            }
            // ★隐私：联想不得成为绕过权限的后门
            if !is_visible(m, &filter.privacy_context) {
                return false;
            }
            true
        };

        // ═══ ★★ 符号层落盘边的席位：**后置让位**（2026-09-18 审查修复）★★ ═══
        //
        // ## 为什么不预压缩记录层配额（前两版都错在这里）
        //
        // v1（原始）：判据只要求"一端是种子 ∧ 符号层类型" ⇒ 比并入段实际门槛宽
        //   ⇒ 会出现"预留了席位却并入 0 条"⇒ 净损失 1 条记录层联想。
        // v2（本审查初版）：试图让预留判据复用并入段的四道门槛
        //   （`exclude` / `seen` / `by_id` / `visible`）。
        //   **实测失败**（由 `test_unreadable_symbolic_edge_must_not_reserve_seat`
        //   当场抓出）：其中 **`seen` 在预留决策时根本不存在**——它是记录层
        //   边跑边填的集合，而预留发生在记录层**之前** ⇒ 逻辑上不可能复用
        //   （循环依赖）。于是"对端会被记录层先取走"这一破绽无法预先排除。
        //
        // ## 修法：把决策**推到事后**（后置让位）
        //
        // 不再预先压缩配额，改为：
        //   ① 记录层按 `max_out` 正常产出（行为与改动前**逐字节一致**）
        //   ② 并入段把可读的符号层边收进**独立缓冲** `sym_merged`
        //   ③ 全部并入完成后，才按 `max_out` 上限让位：每并入 1 条，
        //      从 `out` **尾部**弹掉 1 条（此时 `out` 只含记录层条目
        //      ⇒ 弹掉的一定是记录层条目）
        //
        // ## 为什么这版三条不变量同时成立
        //
        //   · **无收益必无损失**：并入 0 条 ⇒ 让位 0 次 ⇒ 记录层拿满配额
        //     （不再有"空的承诺"）
        //   · **有收益才让位**：`seen`/`by_id`/`visible` 的真实结果在并入时
        //     已知，无需预估 ⇒ 不会空占席位
        //   · **不饿死记录层**：`max_out == 1` 时记录层照常产出 1 条
        //     （v1 的 `record_cap = 0` 饿死问题连带消失）
        //
        // ## 附带收益：去掉一次 O(E) 全图扫描
        //
        // 旧实现在函数开头无条件扫全图判断 `has_symbolic_edges`，
        // 而探索路径会按节点重复调用本方法（深度≤4 × 宽度≤3）
        // ⇒ 放大为 O(深度 × 宽度 × E)。后置让位不需要这次预扫描。

        let mut out: Vec<AssociatedMemory> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

        // ★ 多维度交错取用（v0.9.8 §3.55）
        //
        // # 解决两个**不同**的"某一来源刷满"问题
        //
        // **问题一（上一轮已修）**：单个**起点**吃光配额。
        // 真实库实测：联想输出 100% 是自动事件、单桶占比 88%——
        // 第一个种子的同小时桶把 max_out 全占了，其余种子一条不露。
        //
        // **问题二（本轮修）**：单个**关系类型**吃光配额。
        // 即使按起点均分，若某起点只有 `same_event_auto` 一种候选
        //（实测这正是常态：该类型覆盖 70%，其余类型覆盖个位数百分比），
        // 那么输出仍然是"一种关系的堆砌"，用户看不到"联想可以从不同
        // 角度发生"——而多维度正是本次要交付的能力。
        //
        // # 做法：把"通道"定义为 (起点, 关系类型)，在通道间轮转
        //
        // 这样**同时**保证两件事：
        // - 每轮每个起点都会推进 ⇒ per-seed 公平（上一轮的保证不退化）
        // - 每轮每个关系的每种类型都会推进 ⇒ **多维度覆盖**
        //
        // **通道内按「意外性优先」排序**（v0.9.8，本轮核心）——
        // 不是按证据强度。实测（`temp/assoc-bge-giveup.py`）发现：
        // 联想产出的对，**BGE 排名中位仅 0.0685（top 6.9%）**，
        // 即**大部分联想对 BGE 本来就能找到**，那部分没有增量。
        // 而用户对联想的价值判据（§3.43.9 逐字）是
        // 「**产出的关联图中，有多少条是 BGE 给不出的**」。
        //
        // ⇒ 把「BGE 给不出」的候选排在通道前面。判据用实词 Jaccard 代理
        //（见 [`content_words`] 文档：AUC 0.9275 识别"给不出"，且与 BGE
        // 低相似对的**重叠仅 0.081** ⇒ 是独立信息，非 BGE 的粗粒度版）。
        //
        // **为什么不是"过滤掉 BGE 能给的"**：那会丢弃 85% 产出
        //（实测 proxy<0.02 只留 386/2615 对）。本设计只改**顺序**，配额仍由
        // 轮转决定 ⇒ "先给意外、后给常规"，不减少总量，也不引入新阈值
        //（承 §3.49.5：无断层则不设阈值）。
        //
        // **轮转的代价已实测**（`temp/assoc-quota-calibrate.py`，真实库 251 桶）：
        // 每起点取 K 条时，联想总量保留 K=1→43% / K=2→68% / **K=3→81%**。
        // 本实现用"轮转"而非固定 K：等价于 K = max_out/通道数（动态），
        // 因此**不需要新阈值**——配额天然按通道数均分。
        let __a_s0 = std::time::Instant::now();
        // 逐种子阶段再拆两段：①`associations_in` 的候选生成；②分组+意外性排序。
        // （累加器用 `Cell`：闭包以 `&` 捕获，不需要 `&mut`。）
        let __acc_assoc = std::cell::Cell::new(0.0f64);
        let __acc_sort = std::cell::Cell::new(0.0f64);
        let per_seed: Vec<(String, String, Vec<Vec<MemoryAssociation>>)> = seed_ids
            .iter()
            .filter_map(|seed| {
                let seed_mem = by_id.get(seed.as_str())?;
                let __s1 = std::time::Instant::now();
                let assocs = Self::associations_in(&all, &by_id, seed, &__tables);
                __acc_assoc.set(__acc_assoc.get() + __s1.elapsed().as_secs_f64());
                let __s2 = std::time::Instant::now();
                // 按关系类型分组成通道
                let seed_words = content_words(&seed_mem.content);
                let mut by_rel: Vec<(u8, String, Vec<MemoryAssociation>)> = Vec::new();
                for a in assocs {
                    let prio = Self::relation_priority(&a.relation);
                    match by_rel.iter_mut().find(|(_, r, _)| *r == a.relation) {
                        Some((_, _, v)) => v.push(a),
                        None => by_rel.push((prio, a.relation.clone(), vec![a])),
                    }
                }
                // 组内按"意外性"降序（代理相似度越低 ⇒ 越意外 ⇒ 越靠前）。
                // 用 `total_cmp` 保证全序（`partial_cmp` 对 NaN 会退化为 Equal，
                // 使排序结果依赖输入顺序 ⇒ 不可复现）。
                //
                // ★★ 装饰—排序—还原（2026-10-14 Full 量级预演实测）★★
                // 原实现在**比较器内**重算两条 `content_words`（CJK bigram 全量
                // 分词 + `to_lowercase` + 多个 HashSet 构建）⇒ 单通道代价 =
                // **O(n log n) 次昂贵重算**。自动事件通道在真实数据里可达**数百**
                // 候选（同项目同小时窗口），实测成为关联段的唯一大头：
                // 6,000 条库、16 种子下 **0.131s/种子**（合计 2.1s）。
                // 改为先算好键再排序 ⇒ O(n) 次重算 + O(n log n) 次数值比较。
                // **排序结果逐位一致**（`sort_by` 稳定，键相同则相对次序不变）。
                for (_, _, v) in by_rel.iter_mut() {
                    let mut keyed: Vec<(f32, MemoryAssociation)> = std::mem::take(v)
                        .into_iter()
                        .map(|a| {
                            let s = word_jaccard(&seed_words, &content_words(&a.content_preview));
                            (s, a)
                        })
                        .collect();
                    keyed.sort_by(|x, y| x.0.total_cmp(&y.0));
                    *v = keyed.into_iter().map(|(_, a)| a).collect();
                }
                by_rel.sort_by(|x, y| x.0.cmp(&y.0).then_with(|| x.1.cmp(&y.1)));
                __acc_sort.set(__acc_sort.get() + __s2.elapsed().as_secs_f64());
                Some((
                    seed.clone(),
                    seed_mem.content.chars().take(60).collect::<String>(),
                    by_rel.into_iter().map(|(_, _, v)| v).collect(),
                ))
            })
            .collect();
        // ★ 分段计时输出（仅 `LRC_TIMING=1`）：把"一次性建表"与"逐种子关联"分开，
        //   直接回答"关联段的成本落在建表还是落在逐种子"。
        if std::env::var("LRC_TIMING")
            .map(|v| v == "1")
            .unwrap_or(false)
        {
            let __a_seeds = __a_s0.elapsed();
            let n = per_seed.len().max(1);
            eprintln!(
                "{} [LRC·计时] expand_associations 候选种子={} 库={} 建表={:.3}s 逐种子={:.3}s（其中候选生成={:.3}s 分组排序={:.3}s；均 {:.4}s/种子） 合计={:.3}s",
                crate::obs::ts(),
                per_seed.len(),
                all.len(),
                __a_tables.as_secs_f64(),
                __a_seeds.as_secs_f64(),
                __acc_assoc.get(),
                __acc_sort.get(),
                __a_seeds.as_secs_f64() / n as f64,
                (__a_tables + __a_seeds).as_secs_f64()
            );
        }

        // 最大轮数 = 任一通道的最长长度（通道长度参差，短的跳过即可）
        let max_rounds = per_seed
            .iter()
            .flat_map(|(_, _, channels)| channels.iter().map(|c| c.len()))
            .max()
            .unwrap_or(0);
        'rounds: for round in 0..max_rounds {
            for (seed, seed_preview, channels) in &per_seed {
                for channel in channels {
                    // ★记录层按 `max_out` **正常**产出（不预压缩配额）：
                    //   预压缩会造成"预留了席位却并入 0 条" ⇒ 净损失 1 条。
                    //   符号层边的席位改为**后置让位**（见函数尾部并入段），
                    //   行为与改动前逐字节一致（见上方说明）。
                    if out.len() >= max_out {
                        break 'rounds;
                    }
                    let Some(a) = channel.get(round) else {
                        continue;
                    };
                    // 排除：已在结果中的、已补入过的、自身
                    if exclude.contains(a.memory_id.as_str())
                        || a.memory_id == *seed
                        || !seen.insert(a.memory_id.clone())
                    {
                        continue;
                    }
                    // ★可见性过滤：不可见的记忆绝不因"有关联"而被带出
                    let Some(target) = by_id.get(a.memory_id.as_str()) else {
                        continue;
                    };
                    if !visible(target) {
                        continue;
                    }
                    out.push(AssociatedMemory {
                        memory_id: a.memory_id.clone(),
                        content_preview: a.content_preview.clone(),
                        memory_type: target.memory_type.as_str().to_string(),
                        relation: a.relation.clone(),
                        why: a.why.clone(),
                        via_memory_id: seed.clone(),
                        via_preview: seed_preview.clone(),
                        // ★1 跳 = 直接记录关联（起点 → 此记忆）
                        hops: 1,
                        path: vec![seed.clone(), a.memory_id.clone()],
                    });
                }
            }
        }

        // ═══ 第二层：间接关联（2 跳，v0.9.8 §5.4 / 用户指引"第几层"）═══
        //
        // # 为什么必须补这一层（2026-09-17）
        //
        // 用户对联想的价值判据是「**告诉我这是第几层能想到的**」。
        // 但 `expand_associations` 此前**只有 1 跳**，`hops` 恒为 1，
        // 而 recall 是联想最常用的出口 ⇒ 用户永远看不到"层次"。
        //
        // 同一件事在别处已实现（口径不一致）：
        //   · `association_graph`（联想中心）：2 跳，带 `path`/`hops`/`via`
        //   · `query_stored_edges`（stored-edges 读端）：1~3 跳，带 `hops`/`path`
        //   · **本方法（recall 出口）：1 跳，无层次** ← 补的就是这个缺口
        // 且 `association_graph` 的文档明确写着「多跳推理是"**推理**"而非"匹配"」
        // ⇒ recall 出口缺这一层，等于最常用的路径上没有"推理"。
        //
        // # 为什么只做 2 跳（与 `association_graph` 同口径，非新阈值）
        //
        // 承 `association_graph` 的既有纪律：3 跳及以上会迅速膨胀，且
        // 「A 与 B 同经历、B 与 C 同经历」**推不出**「A 与 C 同经历」
        // ⇒ 2 跳是"信息量与可靠性"的平衡点。此处**不引入新参数**。
        //
        // # 为什么放在 1 跳轮转**之后**（保守优先）
        //
        // 既有 1 跳轮转有 12 个单测锁定（配额公平、多维覆盖、意外性优先……）。
        // 若把 2 跳混进轮转，会改变这些测试的输出顺序与构成。
        // ⇒ 设计为「1 跳先用配额，**配额有余时**才追加 2 跳」：
        //    · 配额被 1 跳吃满时，行为与改动前**逐字节一致**
        //    · 只有配额有余（真实 recall 的常见情形）才出现 2 跳
        //
        // # 依据的来源
        //
        // 中间节点取自**本次已补入的 1 跳结果**（`out` 的前若干条），
        // 而不是全库任意节点 ⇒ 路径的每一段都由记录保证成立，
        // 且中间节点必然**可见**（已在 `out` 里过了一道 `visible`）。
        //
        // 每个中间节点连**它自己的起点与首跳关系**一起取出，
        // 这样 `why` 与 `path` 都能写出完整两段，不留空占位。
        if out.len() < max_out {
            let mid_candidates: Vec<(String, String, String, String, String)> = out
                .iter()
                .take(INDIRECT_MID_MAX)
                .map(|a| {
                    (
                        a.memory_id.clone(),
                        a.content_preview.clone(),
                        a.via_memory_id.clone(),
                        a.via_preview.clone(),
                        a.relation.clone(),
                    )
                })
                .collect();

            'outer: for (mid_id, mid_preview, seed_id, seed_preview, first_rel) in &mid_candidates {
                if out.len() >= max_out {
                    break;
                }
                let Some(mid_mem) = by_id.get(mid_id.as_str()) else {
                    continue;
                };
                // 从中间节点再走一步（复用同一套记录层规则，不重写）
                let step2 = Self::associations_in(&all, &by_id, mid_id, &__tables);
                // 组内按「意外性优先」排序（与 1 跳同口径：BGE 给不出的先给）
                // ★ 同 1 跳：改为"先算键再排序"，避免在比较器内重算 `content_words`
                let mid_words = content_words(&mid_mem.content);
                let mut keyed2: Vec<(f32, MemoryAssociation)> = step2
                    .into_iter()
                    .map(|a| {
                        let s = word_jaccard(&mid_words, &content_words(&a.content_preview));
                        (s, a)
                    })
                    .collect();
                keyed2.sort_by(|x, y| x.0.total_cmp(&y.0));
                let step2_sorted: Vec<MemoryAssociation> =
                    keyed2.into_iter().map(|(_, a)| a).collect();
                for b in step2_sorted {
                    if out.len() >= max_out {
                        break 'outer;
                    }
                    // 排除：已在召回结果中 / 已补入 / 回到中间节点自身
                    if exclude.contains(b.memory_id.as_str())
                        || b.memory_id == *mid_id
                        || !seen.insert(b.memory_id.clone())
                    {
                        continue;
                    }
                    let Some(target) = by_id.get(b.memory_id.as_str()) else {
                        continue;
                    };
                    if !visible(target) {
                        continue;
                    }
                    out.push(AssociatedMemory {
                        memory_id: b.memory_id.clone(),
                        content_preview: b.content_preview.clone(),
                        memory_type: target.memory_type.as_str().to_string(),
                        // 关系名标为 `indirect`：与 1 跳的"记录直接成立"**显式区分**
                        relation: "indirect".to_string(),
                        // why 写出**两段的真实依据**（承 §3.49.2：必须含具体对象名，
                        // 只写"间接关联"而不写经由什么 => 不可解释）
                        why: format!(
                            "间接关联（2 跳）：由「{}」—{}→ 「{}」—{}→ 此记忆",
                            seed_preview.chars().take(30).collect::<String>(),
                            relation_label(first_rel),
                            mid_preview.chars().take(30).collect::<String>(),
                            relation_label(&b.relation),
                        ),
                        via_memory_id: mid_id.clone(),
                        via_preview: mid_preview.clone(),
                        hops: 2,
                        // 路径：起点 → 中间 → 终点（用户据此判断这个跳跃是否合理）
                        path: vec![seed_id.clone(), mid_id.clone(), b.memory_id.clone()],
                    });
                }
            }
        }

        // ═══ 记录层关系图化（v0.9.8）═══
        //
        // **为什么在这里写**：`out` 是本次检索**实际采用**的关联（已过可见性
        // 过滤、已按配额截断），正是用户能看到的那部分关系。把它落图，
        // 图的内容与用户看到的内容一致；若改用 `associations_in` 的全量产出，
        // 图里会含**用户无权看到**的边（隐私红线，与 `visible` 过滤同等严重）。
        //
        // **为什么失败静默**：图是增强能力，写图失败（磁盘满/权限）不应
        // 让检索本身失败——联想是附加价值，主结果必须照常返回。
        //
        // **注意对称关系去重**：`expand_associations` 从每个 seed 出发产出，
        // A→B 与 B→A 都会出现；`add_edges_batch` 内按 ID 字典序规范化，
        // 故这里直接传原样即可，无需在此判重。
        //
        // ═══ ★★ 2026-09-18 审查断链 #2 修复：只写**记录层**边 ★★ ═══
        //
        // ## 此前的问题（两处，都不报错）
        //
        // ① **符号层边被冗余写回**：`out` 现在也含符号层边（并入段从图里读出来的），
        //    而它们**本来就在图里** ⇒ 写回是无用功。后果虽轻（`add_edges_batch`
        //    按 (source,target,type) 去重，不会重复计数、也不覆盖权重），
        //    但让"图化"的来源统计含混：读进来的边又被当成"本次产出"写一遍。
        //
        // ② **`evolved_from` 落图永不可达**：它是**自指**关系
        //    （`memory_id == anchor.id`，见 `associations_in` ⑤），
        //    故此处构造出的边两端相同 ⇒ 在 `add_edges_batch` 里撞上
        //    `if s == t { continue }` 被**静默丢弃**。
        //    即：每次 recall 都白构造一条边、传下去、无声丢掉。
        //
        // ## 修法
        //
        // ① 用**白名单** `is_record_edge_type` 而非黑名单 `!is_symbolic`：
        //    本段的语义定义就是"**记录层**关系图化"（见上方小节标题），
        //    白名单让实现与注释对齐（承 S3 的修法原则）。
        //    新增符号层类型时忘加白名单不会漏写记录层边——
        //    因为符号层边**本就不该**由本段写入（它有自己的写入口
        //    `/v1/memories/external-edge`）。
        // ② 显式跳过自指，并**说明为什么**——避免下一位读者以为漏了 `evolved_from`。
        if self.graph_store.read_recover().is_some() {
            let mut pending: Vec<(String, String, EdgeType, f32)> = Vec::with_capacity(out.len());
            for a in &out {
                // ★只写记录层：符号层边已在图中（本段是从图里读出来的）
                if !is_record_edge_type(&a.relation) {
                    continue;
                }
                // ★自指关系（`evolved_from`）无法在图里表达：图的边是"两端之间的关系"，
                //   而它是"这条记忆自身被更新过"——信息在 `version_history` 里，
                //   已由 `associations_in` 直接渲染进 `why`，不依赖图。
                //   ⇒ 显式跳过（而非靠 `add_edges_batch` 静默丢弃）。
                if a.via_memory_id == a.memory_id {
                    continue;
                }
                let Some(etype) = EdgeType::from_relation_str(&a.relation) else {
                    // 未知关系名不落图：宁缺勿错（把未知关系硬塞进已知类型
                    // 会让用户读到错误的关系语义）
                    continue;
                };
                // 权重取自证据强度：priority 越小证据越强 ⇒ 权重越大。
                // 与 `relation_priority` 同源，避免两处各定一套强度口径。
                let prio = Self::relation_priority(&a.relation) as f32;
                pending.push((
                    a.via_memory_id.clone(),
                    a.memory_id.clone(),
                    etype,
                    1.0 / (1.0 + prio),
                ));
            }
            if !pending.is_empty() {
                // ★v0.9.16：读路径**不再落盘**（只改内存 + 置脏），
                //   磁盘交给后台 flush。此前这里走 `add_edges_batch`，
                //   等于每次检索都在**全局存储锁内**重写 52MB 的图文件，
                //   是把写入饿死的最大突发源（见 `graph_store.rs` 文首）。
                //
                // ★ 2026-11-05（P1）：进一步改为**延后副作用**——本方法因此可
                //   在 `&self`（读锁）下执行，enrich 尾部不再需要写锁。
                //   记录层边与同次检索读回的符号层边集合不相交，故不影响本次响应。
                self.pending_recall_effects
                    .lock()
                    .unwrap()
                    .push(RecallSideEffect::GraphEdges { pending });
            }
        }

        // ═══ ★符号层边并入（v0.9.8，2026-09-18）═══
        //
        // **修的是什么**：上面那段只把记录层关系**写**进图，但本次检索
        // **从不读**图。实测取证（`grep query_stored_edges src/server.rs`
        // → 零匹配）：符号层（§5.3 逻辑关系 cause/temporal/constraint/
        // facilitate/coordinate）经 `/v1/memories/external-edge` 落图后，
        // **再也没有任何路径能把它们带回检索结果**——写进去就沉底了。
        //
        // ⇒ 这使 §5.4 的闭环（候选命中 → 生成边 → **可检索**）缺最后一环。
        //   本节补上：把种子节点在图上的既有边读出来并入 `out`。
        //
        // **为什么放在写图之后**：先写后读，本次产出的记录层边也能
        // 在**同一次检索**里被读到（否则新边要等下次检索才可见）。
        //
        // **为什么必须过滤可见性**：图里可能有用户无权看到的记忆 ID
        //（边由外部服务写入，不经过检索的 visible 过滤）。任一端不可见
        // ⇒ 整条边不并入，与 `query_stored_edges` 内部的隐私红线同口径。
        //
        // ═══ ★★ 为符号层边**预留席位**（2026-09-18 审查 G5a 修复）★★ ═══
        //
        // ## 实测结论（2026-09-18 真实库副本测量，11 组样本；结论已内联于下）
        //
        // 配额（`max_out`，默认 3）的分配顺序是：记录层 1 跳 → 2 跳 → 符号层。
        // 实测（真实库副本，11 组样本）：
        //
        //   | 记录层 1 跳产出 | 样本 | 符号层读回 | 读回率 |
        //   |---|---|---|---|
        //   | ≥3 条（配额吃满） | 10 | 0 | **0%** |
        //   | <3 条（配额有余） | 1 | 1 | **100%** |
        //
        // ⇒ **完美分离**，且**记录层 ≥3 条的概率 = 10/11 = 91%**
        // ⇒ 符号层边在真实 recall 中**可读回率 ≈ 0%**，即"接了等于没接"。
        //
        // 而代码原来的假设（`memory_store.rs:5553` 注释）
        // 「只有配额有余（**真实 recall 的常见情形**）才出现」**被实测否定**：
        // 配额有余仅 **9%**（1/11），与"常见"相反。
        //
        // ## 修法：为符号层预留席位（v1 的预留版本已被 v3 替换）
        //
        // ★v3（2026-09-18 审查修复）：**后置让位**。本段不再受"记录层已压缩
        //   配额"的恩惠（记录层现在拿满 `max_out`），而是把可读的符号层边先收进
        //   `sym_merged` 缓冲，全部并入完成后，再按 `max_out` 上限从 `out`
        //   **尾部**（纯记录层条目）等量让位。
        //   ⇒ 并入 0 条则让位 0 次（无收益必无损失）；有并入才让位（不空占席位）。
        let mut sym_merged: Vec<AssociatedMemory> = Vec::new();
        let graph_guard = self.graph_store.read_recover();
        if let Some(graph) = graph_guard.as_ref() {
            // 只取种子节点**直接相邻**的边：多跳留给下次检索，
            // 避免一次检索把所有可达节点都拉进来（CP 成本 + 淹没主结果）。
            let seed_set: std::collections::HashSet<&str> =
                seed_ids.iter().map(|s| s.as_str()).collect();
            for e in graph.all_edges() {
                // ★v3：本段不再受 `out` 剩余配额限制（席位由**后置让位**保证）。
                //   但仍设上限 `max_out`，防一次并入过多把输出撑爆。
                if sym_merged.len() >= max_out {
                    break;
                }
                // 边必须**一端是种子**、另一端是**其他记忆**
                let (from_id, to_id) = if seed_set.contains(e.source_id.as_str()) {
                    (e.source_id.as_str(), e.target_id.as_str())
                } else if seed_set.contains(e.target_id.as_str()) {
                    (e.target_id.as_str(), e.source_id.as_str())
                } else {
                    continue;
                };
                let rel = e.edge_type.as_str();
                // ═══ ★证据性质过滤（2026-09-18 修 S4）═══
                //
                // ## 此前的问题
                //
                // 本段此前**只按"一端是种子"筛选，不看边类型** ⇒ 把图里
                // **系统推断**的边（`contradicts` / `evolves` /
                // `synthesizes_from` / `related_to`）也当作"记录型关联"
                // 输出。而渲染分区冠名是「**由记录推导**、非语义相似」，
                // 用户会把推断当成**记录必然成立的事实**。
                //
                // 实测证据：生产样本 `graph_edges.json` 里 14 条边**全部**是
                // `evolves`(12) + `synthesizes_from`(2)，无一条外部/记录层边
                // ⇒ 该分区在实际数据上会被纯推断边占满。
                //
                // ## ★★ 顺序至关重要：类型过滤必须**先于** `seen` 去重
                //
                // 初版把本过滤放在 `seen.insert` **之后**，结果实测失败：
                //   第一条是 `evolves`（应被过滤）→ 但它已把 `to_id` 插进
                //   `seen` ⇒ 随后同一目标的 `cause`（应被并入）撞上
                //   `!seen.insert(...)` 被 **误丢** ⇒ 联想结果全空。
                //
                // ⇒ 这类"被过滤的边**占用**了去重名额"是隐蔽的顺序 bug：
                //   它只在"同一目标上既有应过滤边、又有应保留边"时暴露，
                //   单看代码不易发现（本次由 `test_expand_associations_
                //   excludes_system_inferred_edges` 实测抓出）。
                //
                // ## 为什么必须排除（而非"标注一下就行"）
                //
                // `graph_store.rs` 已按来源把边分三组，并注明第一组
                // 「语义是**系统推断**（可能错）」。把可能错的推断放进
                // "由记录必然关联"的分区，正是该文件明令禁止的混同
                //（承「证据要可区分」）。
                //
                // ⇒ 只并入**符号层**（结构推导）边；记录层边由
                //   `associations_in` 当场算出，从图里再读一遍是纯冗余
                //   （且会挤占并入选段留给符号层的席位）。
                //   图存储内生四类（`evolves`/`synthesizes_from`/…）
                //   语义是"系统推断（可能错）"，也不得并入
                //   （`graph_store.rs` 明令禁止混同）。
                if !is_symbolic_edge_type(rel) {
                    continue;
                }
                // 已在召回结果中 / 已由记录层补入 ⇒ 不重复
                //
                // ★注意：本检查必须在类型过滤**之后**（见上），否则被过滤的
                //   边会占用 `seen` 名额，把同目标的合法边挤掉。
                if exclude.contains(to_id) || !seen.insert(to_id.to_string()) {
                    continue;
                }
                let Some(target) = by_id.get(to_id) else {
                    continue; // 悬空边（另一端已删除）：跳过，不构造假记忆
                };
                if !visible(target) {
                    continue; // 隐私红线：任一端不可见 ⇒ 整条边不并入
                }
                let from_preview = by_id
                    .get(from_id)
                    .map(|m| m.content.chars().take(120).collect::<String>())
                    .unwrap_or_default();
                // ★来源标注（承「证据要可区分」）：
                //   本段只并入符号层边 ⇒ 恒为"结构推导"（可能不成立），
                //   与记录层的"记录事实"性质不同，必须在 why 里写清，
                //   否则用户无法判断该不该采信。
                let origin = "符号层推导边";
                // ★v3：收进**独立缓冲**而非直接进 `out`。
                //   理由见本段开头：席位由"后置让位"保证，
                //   若直接进 `out` 则需先腾位，又会退回"预压缩"的老问题。
                sym_merged.push(AssociatedMemory {
                    memory_id: to_id.to_string(),
                    content_preview: target.content.chars().take(120).collect(),
                    memory_type: target.memory_type.as_str().to_string(),
                    relation: rel.to_string(),
                    // why 必须含**具体证据**（承 §3.49.2）：写清这是
                    // 图上的**落盘边**及其权重，而非"看起来相关"
                    why: format!(
                        "图存储既有边（{}，{}，权重 {:.2}）：由「{}」经此关系连到本记忆",
                        origin,
                        relation_label(rel),
                        e.weight,
                        from_preview.chars().take(30).collect::<String>(),
                    ),
                    via_memory_id: from_id.to_string(),
                    via_preview: from_preview,
                    hops: 1,
                    path: vec![from_id.to_string(), to_id.to_string()],
                });
            }
        }

        // ═══ ★★ 后置让位（2026-09-18 审查修复，v3）★★ ═══
        //
        // ## 位置至关重要：必须在并入段**全部完成之后**
        //
        // 此时 `out` 只含**记录层**条目（符号层边都收在 `sym_merged` 里），
        // 故从尾部弹掉的**一定是记录层条目**——不会误弹符号层。
        //
        // ## 让位规则
        //
        //   `out` 已有 L 条，并入 S 条，上限 M：
        //     · S == 0 ⇒ 不让位（**无收益必无损失**：记录层拿满，与改动前一致）
        //     · S > 0  ⇒ 从尾部弹 `min(S, L)` 条，再把 S 条符号层边接上，
        //                 总量仍 ≤ M
        //
        // ## 为什么不担心"让位后记录层变少"
        //
        // 让位**只在符号层确有产出时**发生，即"拿 1 条记录层换取 1 条符号层"，
        // 是**等价交换**而非净损失。反之并入 0 条时一次都不让——
        // 这恰是 v1/v2 反复出错的地方（预先压缩无法知道并入能否成功）。
        //
        // ## 顺序
        //
        // 让位后符号层条目接在 `out` 尾部：记录层在前、符号层在后。
        // 排序理由与 `association_evidence_rank` 无关——两者证据性质不同，
        // 详情由渲染层按来源分区呈现（见 `append_associated_memories`）。
        if !sym_merged.is_empty() {
            let keep = max_out.saturating_sub(sym_merged.len());
            out.truncate(keep);
            out.extend(sym_merged);
        }

        Ok(out)
    }

    /// 关系类型的**证据强度**排序键（越小越强），用于同类型内/通道间的出场顺序
    ///
    /// **为什么需要它**：配额有限时，"先出哪一条"直接影响用户对系统可信度的
    /// 判断。若让最弱的一类（统计推断）先占位，用户第一眼看到的联想就最可疑。
    ///
    /// 强度分层的依据（承 §3.53「证据要可区分」的原则）：
    /// - **知情者断言**（人明确说过）：`same_event` — 最强
    /// - **系统确定性记录**（产生于真实操作，不是猜测）：
    ///   `derived_from` / `crystallized_into` / `evolved_from`
    /// - **系统实体匹配**（客观共现，但 hub 过滤后仍有噪声）：`shared_entity`
    /// - **系统形态检出**（v0.9.8 新增）：`shared_artifact` —— 与 `shared_entity`
    ///   同属"共享具体对象"，证据强度略低于人工填写（人填时可确认"这是同一个对象"，
    ///   形态检出只能确认"两处字符串相同"）
    /// - **统计推断**（只看时间，同小时可能含两段无关工作）：`same_event_auto`
    fn relation_priority(relation: &str) -> u8 {
        match relation {
            "same_event" => 0,
            "derived_from" | "crystallized_into" | "evolved_from" => 1,
            "shared_entity" => 2,
            // 形态检出：与 shared_entity 同关系、证据强度略低 ⇒ 紧随其后
            "shared_artifact" => 3,
            "same_event_auto" => 4,
            _ => 5,
        }
    }

    /// 构造以某条记忆为起点的**关联图**（联想的结构化形态）
    ///
    /// 与 [`Self::associations`] 的区别：
    /// - `associations` 返回**一列边**（扁平）
    /// - 本方法返回**图**（节点 + 边 + 路径），并做 **2 跳结构传递**
    ///
    /// **多跳推理是"推理"而非"匹配"**（用户指引 §七）：
    /// 用户给的例子是「A 因果 B，B 与 C 共享情境 ⇒ A 与 C 间接关联」。
    /// 这里的多跳**不是**"猜两条记忆语义相关"，而是**图上的路径合成**——
    /// 每一步都由记录（event_id / entities）保证成立，路径本身即是解释。
    /// 因此它产出的关联是**必然成立**的，不是相似度推测。
    ///
    /// **为什么只做 2 跳**：3 跳及以上会迅速膨胀（实测典型同经历簇规模 2~8），
    /// 且路径越长，"同一次经历"的传递越弱（A 与 B 同经历、B 与 C 同经历
    /// 不能推出 A 与 C 同经历）。故 2 跳是**信息量与可靠性**的平衡点，
    /// 并显式标注 `hops`，让用户知道这是间接关联。
    ///
    /// **一个必须知道的结构事实（§3.48.5，已构造性验证）**：
    /// `same_event` 是**等价关系**（自反/对称/传递），因此"2 跳同为 same_event"
    /// 必然退化为"1 跳 same_event"，其目标**必已在直接邻居中而被排除**
    /// ⇒ `same_event → same_event` 型间接边**恒为 0**（数学必然，与数据无关）。
    /// **推论**：2 跳的产出**只能来自交叉路径**（含 `shared_entity` / `derived_from`）。
    /// 换言之，当前记录层能推出的"意外关联"，实质是
    /// "经由同一实体（如某文件）把两次不同经历连起来"，
    /// **而非**用户设想的"因果传递"——后者需要记录**因果/时序**关系，
    /// 属记录层的后续扩展（§3.48.6）。
    ///
    /// # 参数
    /// - `memory_id`：根节点
    /// - `max_nodes`：节点数上限（防大簇爆图）；超出时 `truncated = true`
    pub fn association_graph(
        &self,
        memory_id: &str,
        max_nodes: usize,
    ) -> Result<AssociationGraph, PersistenceError> {
        let all = self.load_cached()?;
        let by_id: std::collections::HashMap<&str, &Memory> =
            all.iter().map(|m| (m.id.as_str(), m.as_ref())).collect();

        let empty = |root: &str| AssociationGraph {
            root: root.to_string(),
            nodes: Vec::new(),
            edges: Vec::new(),
            direct_count: 0,
            indirect_count: 0,
            truncated: false,
        };

        if !by_id.contains_key(memory_id) {
            return Ok(empty(memory_id));
        }

        // 复用关联推导的**纯函数**：它的边语义（含 hub 过滤）已在本方法之外
        // 被验证过，此处不复刻规则，避免两处实现漂移（承方法论 79：单一事实来源）。
        //
        // **为什么不再逐节点调 `self.associations()`**（v0.9.8 修正）：
        // 该路径第二层要对**每个直接邻居**取一次关联，而 `associations()`
        // 每次都做 `load_cached()` + 全库 hub 统计 + 全库自动事件分组。
        // 加入自动事件后，这里从"2 次全库扫描/邻居"恶化到"3 次"，
        // 大簇场景（实测同经历簇可达 20+ 节点）会明显变慢。
        // 本方法已持有 `all`，故两张表**在全图构建期间只算一次**。
        // 三张全库统计表走**按数据版本失效**的缓存（v0.9.13，同 `associations`）。
        let tables = self.assoc_tables(&all);
        let anchor_edges = Self::associations_in(&all, &by_id, memory_id, &tables);

        let mut edges: Vec<GraphEdge> = Vec::new();
        let mut node_ids: Vec<String> = vec![memory_id.to_string()];
        let mut seen_nodes: std::collections::HashSet<String> = std::collections::HashSet::new();
        seen_nodes.insert(memory_id.to_string());
        // 已加入的直接边目标（避免重复的间接边指向同一节点）
        let mut direct_targets: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        // 去重键：(from, to, relation)
        let mut edge_keys: std::collections::HashSet<(String, String, String)> =
            std::collections::HashSet::new();

        let mut truncated = false;

        // ---- 第一层：直接边（hops = 1）----
        for a in &anchor_edges {
            if !seen_nodes.insert(a.memory_id.clone()) {
                // 节点已在图中（可能由不同类型的边重复指向）：边仍要加
            } else {
                if node_ids.len() >= max_nodes {
                    // 节点预算耗尽：**明确标记截断**，不静默丢弃（方法论 100）
                    truncated = true;
                    break;
                }
                node_ids.push(a.memory_id.clone());
            }
            direct_targets.insert(a.memory_id.clone());
            let key = (
                memory_id.to_string(),
                a.memory_id.clone(),
                a.relation.clone(),
            );
            if edge_keys.insert(key) {
                edges.push(GraphEdge {
                    from: memory_id.to_string(),
                    to: a.memory_id.clone(),
                    relation: a.relation.clone(),
                    why: a.why.clone(),
                    hops: 1,
                    // **对称白名单**（而非"非 derived_from 即对称"的黑名单）：
                    // 方向语义明确的关系（derived_from / crystallized_into）
                    // 必须画成有向，否则用户误读"谁来自谁"。
                    // 用白名单的原因：未来新增关系类型若忘记分类，默认按
                    // **非对称**处理（多画一个箭头）比默认对称（丢掉方向信息）
                    // 更安全——方向信息丢失是静默错误，箭头多余是可见的。
                    symmetric: matches!(
                        a.relation.as_str(),
                        "same_event" | "same_event_auto" | "shared_entity" | "shared_artifact"
                    ),
                    path: vec![memory_id.to_string(), a.memory_id.clone()],
                    via: None,
                });
            }
        }

        // ---- 第二层：间接边（hops = 2，图上的路径合成）----
        // 对每个直接邻居，取其关联；若指向的节点尚未与根相连，则形成间接边。
        // **排除回到根自身**（否则会产出"A→B→A"这种零信息的自环）。
        let direct_targets_snapshot: Vec<String> = direct_targets.iter().cloned().collect();
        for mid in &direct_targets_snapshot {
            if truncated {
                break;
            }
            let mid_edges = Self::associations_in(&all, &by_id, mid, &tables);
            for a2 in mid_edges {
                if a2.memory_id == memory_id || a2.memory_id == *mid {
                    continue; // 回到根 or 自环：无信息量
                }
                // 已达直接关联的节点，不再作为间接目标（直接边更有解释力）
                if direct_targets.contains(&a2.memory_id) {
                    continue;
                }
                if !seen_nodes.contains(&a2.memory_id) {
                    if node_ids.len() >= max_nodes {
                        truncated = true;
                        break;
                    }
                    seen_nodes.insert(a2.memory_id.clone());
                    node_ids.push(a2.memory_id.clone());
                }
                let key = (
                    memory_id.to_string(),
                    a2.memory_id.clone(),
                    "indirect".to_string(),
                );
                if !edge_keys.insert(key) {
                    continue; // 已有指向同一节点的间接边
                }
                // 找出中间节点与根的关系，用于写出可读路径。
                // **必须带上两段的 `why`（含具体实体名），而非只写关系类型**：
                // 间接边是最需要解释的一类（用户看不出两条无关记忆为何相连），
                // 若只写"共享实体"而不写"共享的是 app.js"，
                // 恰好违背「人类可解释」判据（PREREG §3.49.2）。
                let (first_leg, first_why) = edges
                    .iter()
                    .find(|e| e.to == *mid && e.hops == 1)
                    .map(|e| (e.relation.clone(), e.why.clone()))
                    .unwrap_or_else(|| ("related".to_string(), "相关联".to_string()));
                edges.push(GraphEdge {
                    from: memory_id.to_string(),
                    to: a2.memory_id.clone(),
                    relation: "indirect".to_string(),
                    why: format!("间接关联：根 —{}→ 中间记忆 —{}→ 此记忆", first_why, a2.why),
                    hops: 2,
                    // 间接边是路径合成，方向仅表示书写顺序，不表示因果
                    symmetric: true,
                    path: vec![memory_id.to_string(), mid.clone(), a2.memory_id.clone()],
                    // 标注本段的关系类型，便于前端按强弱路径分组展示
                    via: Some(format!("{} → {}", first_leg, a2.relation)),
                });
            }
        }

        // ---- 组装节点 ----
        let nodes: Vec<GraphNode> = node_ids
            .iter()
            .filter_map(|nid| by_id.get(nid.as_str()).map(|m| (*m).clone()))
            .map(|m| GraphNode {
                memory_id: m.id.clone(),
                content_preview: m.content.chars().take(120).collect(),
                memory_type: m.memory_type.as_str().to_string(),
                event_id: m.event_id.clone(),
                entities: m
                    .entities
                    .iter()
                    .map(|e| format!("{}:{}", e.kind.as_str(), e.name))
                    .collect(),
            })
            .collect();

        let direct_count = edges.iter().filter(|e| e.hops == 1).count();
        let indirect_count = edges.iter().filter(|e| e.hops >= 2).count();

        Ok(AssociationGraph {
            root: memory_id.to_string(),
            nodes,
            edges,
            direct_count,
            indirect_count,
            truncated,
        })
    }

    /// 获取记忆库统计信息
    pub fn stats(&self) -> Result<MemoryStats, PersistenceError> {
        let all = self.load_cached()?;
        let mut stats = MemoryStats {
            total_memories: all.len(),
            ..Default::default()
        };

        // v0.9.6：近 7 天新增按创建时间真实统计（替代"今日新增=累计编码次数"的误导口径）
        let recent_cutoff = chrono::Utc::now() - chrono::Duration::days(7);

        // 项目名按**大小写不敏感**归并。
        //
        // 为什么：库里可能同时存在 `YL` 与 `Yl`（同一项目不同写法）。它们作为
        // JSON 对象的两个 key 是合法的，但大小写不敏感的解析器（PowerShell 的
        // ConvertFrom-Json、部分 JS 库）会直接报 `DuplicateKeysInJsonString`，
        // 整个 `/v1/memories/stats` 响应都解析失败。
        // 归并时保留首次出现的写法，计数累加。
        let mut project_counts: std::collections::HashMap<String, (String, usize)> =
            std::collections::HashMap::new();

        for m in all.iter() {
            *stats
                .by_type
                .entry(m.memory_type.as_str().to_string())
                .or_insert(0) += 1;

            let proj = m.project.as_deref().unwrap_or("_global_");
            let entry = project_counts
                .entry(proj.to_lowercase())
                .or_insert_with(|| (proj.to_string(), 0));
            entry.1 += 1;

            if m.is_expired() {
                stats.expired_count += 1;
            }

            if m.created_at >= recent_cutoff {
                stats.recent_added += 1;
            }

            // 记录层覆盖度（v0.9.7）：让「共同经历」的积累可观测
            if m.event_id.is_some() {
                stats.with_event_count += 1;
            }
            if !m.entities.is_empty() {
                stats.with_entity_count += 1;
            }
            if m.memory_type == crate::memory_types::MemoryType::Experience {
                stats.experience_count += 1;
            }
        }

        // 项目名按**大小写不敏感**归并（循环内已按小写聚合，这里落回展示名）。
        //
        // 为什么：库里可能同时存在 `YL` 与 `Yl`（同一项目不同写法）。它们作为
        // JSON 对象的两个 key 是合法的，但大小写不敏感的解析器（PowerShell 的
        // ConvertFrom-Json、部分 JS 库）会直接报 `DuplicateKeysInJsonString`，
        // 导致整个 `/v1/memories/stats` 响应解析失败。
        //
        // 语义定义：**项目身份对大小写不敏感**（与 Windows 路径、包名一致）。
        // 归并时保留首次出现的写法用于展示，计数累加。
        stats.by_project = project_counts
            .into_iter()
            .map(|(_, (name, count))| (name, count))
            .collect();

        // 事件簇数：不同 event_id 的个数（与 event_index 的分组口径一致）
        {
            let mut seen = std::collections::HashSet::new();
            for m in all.iter() {
                if let Some(ref e) = m.event_id {
                    seen.insert(e.as_str());
                }
            }
            stats.event_cluster_count = seen.len();
        }

        stats.storage_size_bytes = self.persistence.size_bytes()?;

        Ok(stats)
    }

    /// 获取记忆总数
    ///
    /// ★ 2026-10-27（性能修复）：原实现走 `load_cached()` ⇒ **整个库深拷贝一次**。
    /// `/v1/memories/consolidate` 的 Phase 3 每次 Add 都调用本方法，28 万条库上
    /// 实测单次白付数秒并长时间持锁（与 `list_memories` 叠加成 11~13 秒）。
    /// 现改为"确保缓存可用 + O(1) 取长度"，语义不变。
    pub fn total_count(&self) -> Result<usize, PersistenceError> {
        self.ensure_cache_loaded()?;
        Ok(self.cache.len())
    }

    /// 取合成类记忆的摘要文本（**不克隆整库**）
    ///
    /// ★ 2026-10-27：供 `/v1/memories/consolidate` 的 Phase 3 使用，替代此前
    /// 的 `list_memories(&ListFilter::new())` 全量深拷贝（28 万条库实测 11~13 秒）。
    pub fn synthesis_summary_texts(&self) -> Result<Vec<String>, PersistenceError> {
        self.ensure_cache_loaded()?;
        Ok(self.cache.synthesis_summaries())
    }

    /// 道枢映射: 坤卦·地 (☷) — 厚德载物，归档如大地之收藏与沉淀
    /// 归档过期记忆
    ///
    /// 将已过期的记忆从活跃存储迁移到归档存储（冷存储）。
    /// 归档的记忆不会丢失，但不再参与检索、列表和统计。
    ///
    /// 返回归档的记忆数量，若无可归档记忆则返回 0。
    pub fn archive_expired(&self) -> Result<usize, PersistenceError> {
        // 写者互斥由外层 `RwLock` 写锁保证（`SharedStore` 层）。
        let all = self.load_cached()?;

        // 筛选过期记忆（v0.11：不再同时构造 active 列表 —— 归档改为按 id
        // 批量删除，避免 `replace_all_memories` 覆盖其他进程的新写入）。
        let expired: Vec<Memory> = all
            .iter()
            .filter(|m| m.is_expired())
            .map(|m| m.as_ref().clone())
            .collect();

        if expired.is_empty() {
            return Ok(0);
        }

        let count = expired.len();
        self.archive_selected(expired, format!("归档 {} 条过期记忆到冷存储", count))?;
        Ok(count)
    }

    /// 批量归档的时间截断（`older_than_days` → 截止时间）。
    ///
    /// 天数来自 HTTP/CLI，属于外部输入：`chrono::Duration::days` 在超大天数下
    /// 会 panic（`u64::MAX` 转 `i64` 后仍越界）。这里统一收敛到 100 年，
    /// 语义上等价于"不过滤"，但不会把参数错误变成 500。
    fn archive_cutoff(older_than_days: Option<u64>) -> Option<chrono::DateTime<chrono::Utc>> {
        const MAX_OLDER_THAN_DAYS: u64 = 36_500;
        older_than_days.map(|days| {
            chrono::Utc::now() - chrono::Duration::days(days.min(MAX_OLDER_THAN_DAYS) as i64)
        })
    }

    /// 按标签批量归档（v0.11.1 / C6）。
    ///
    /// - `tag`：目标标签（如 `auto-summary`）
    /// - `older_than_days`：只归档创建时间早于 N 天的记忆（`None` = 不限）
    /// - `limit`：最多处理条数（`0` = 不限；按 `created_at` 从旧到新）
    /// - `dry_run`：只返回命中清单，不实际归档
    ///
    /// 归档是**可恢复**的生命周期迁移（`unarchive` 可找回），不是删除。
    pub fn archive_by_tag(
        &self,
        tag: &str,
        older_than_days: Option<u64>,
        limit: usize,
        dry_run: bool,
    ) -> Result<ArchiveByTagReport, PersistenceError> {
        let all = self.load_cached()?;
        let cutoff = Self::archive_cutoff(older_than_days);
        let mut matched: Vec<Memory> = all
            .iter()
            .filter(|m| m.tags.iter().any(|t| t == tag))
            .filter(|m| cutoff.map(|c| m.created_at < c).unwrap_or(true))
            .map(|m| m.as_ref().clone())
            .collect();
        // 最旧优先：分块归档时先清理历史积压。
        matched.sort_by_key(|m| m.created_at);
        if limit > 0 {
            matched.truncate(limit);
        }
        let matched_count = matched.len();
        let memory_ids: Vec<String> = matched.iter().map(|m| m.id.clone()).collect();
        if dry_run || matched.is_empty() {
            return Ok(ArchiveByTagReport {
                matched: matched_count,
                archived: 0,
                memory_ids,
            });
        }
        self.archive_selected(
            matched,
            format!("按标签 `{}` 归档 {} 条记忆", tag, matched_count),
        )?;
        Ok(ArchiveByTagReport {
            matched: matched_count,
            archived: matched_count,
            memory_ids,
        })
    }

    /// 按项目批量归档（v0.11.7 / 记忆库维护）。
    ///
    /// - `project`：目标项目名（**精确匹配**，大小写敏感）
    /// - `older_than_days`：只归档创建时间早于 N 天的记忆（`None` = 不限）
    /// - `limit`：最多处理条数（`0` = 不限；按 `created_at` 从旧到新）
    /// - `dry_run`：只返回命中清单，不实际归档
    ///
    /// 与 [`Self::archive_by_tag`] 的差别只在筛选维度：项目名精确匹配，
    /// 不会像标签那样因为共享标签而误伤其他项目。
    ///
    /// `_global_` 与 `stats().by_project` 的展示口径一致，匹配**无项目归属**
    /// （`project == None`）的记忆。
    ///
    /// 归档是**可恢复**的生命周期迁移（`unarchive` 可找回），不是删除。
    pub fn archive_by_project(
        &self,
        project: &str,
        older_than_days: Option<u64>,
        limit: usize,
        dry_run: bool,
    ) -> Result<ArchiveByTagReport, PersistenceError> {
        let target = project.trim();
        // 空项目名不得退化成"匹配所有无项目记忆"：直接返回空报告。
        if target.is_empty() {
            return Ok(ArchiveByTagReport {
                matched: 0,
                archived: 0,
                memory_ids: Vec::new(),
            });
        }
        let all = self.load_cached()?;
        let cutoff = Self::archive_cutoff(older_than_days);
        let mut matched: Vec<Memory> = all
            .iter()
            .filter(|m| match m.project.as_deref() {
                Some(p) => p == target,
                None => target == "_global_",
            })
            .filter(|m| cutoff.map(|c| m.created_at < c).unwrap_or(true))
            .map(|m| m.as_ref().clone())
            .collect();
        // 最旧优先：分块归档时先清理历史积压。
        matched.sort_by_key(|m| m.created_at);
        if limit > 0 {
            matched.truncate(limit);
        }
        let matched_count = matched.len();
        let memory_ids: Vec<String> = matched.iter().map(|m| m.id.clone()).collect();
        if dry_run || matched.is_empty() {
            return Ok(ArchiveByTagReport {
                matched: matched_count,
                archived: 0,
                memory_ids,
            });
        }
        self.archive_selected(
            matched,
            format!("按项目 `{}` 归档 {} 条记忆", target, matched_count),
        )?;
        Ok(ArchiveByTagReport {
            matched: matched_count,
            archived: matched_count,
            memory_ids,
        })
    }

    /// 按项目批量**删除**（v0.11.7 / 记忆库维护）。
    ///
    /// 与 [`Self::archive_by_project`] 同筛选口径，但删除**不可恢复**：
    /// 调用方（REST/CLI/UI）必须先 `dry_run` 预览，并要求用户二次确认
    /// （REST 要求 `confirm_project` 与项目名逐字一致）。
    pub fn delete_by_project(
        &self,
        project: &str,
        older_than_days: Option<u64>,
        limit: usize,
        dry_run: bool,
    ) -> Result<ArchiveByTagReport, PersistenceError> {
        let target = project.trim();
        if target.is_empty() {
            return Ok(ArchiveByTagReport {
                matched: 0,
                archived: 0,
                memory_ids: Vec::new(),
            });
        }
        let all = self.load_cached()?;
        let cutoff = Self::archive_cutoff(older_than_days);
        let mut matched: Vec<Memory> = all
            .iter()
            .filter(|m| match m.project.as_deref() {
                Some(p) => p == target,
                None => target == "_global_",
            })
            .filter(|m| cutoff.map(|c| m.created_at < c).unwrap_or(true))
            .map(|m| m.as_ref().clone())
            .collect();
        matched.sort_by_key(|m| m.created_at);
        if limit > 0 {
            matched.truncate(limit);
        }
        let matched_count = matched.len();
        let memory_ids: Vec<String> = matched.iter().map(|m| m.id.clone()).collect();
        if dry_run || matched.is_empty() {
            return Ok(ArchiveByTagReport {
                matched: matched_count,
                archived: 0,
                memory_ids,
            });
        }
        let deleted = self.delete_selected(
            matched,
            format!("按项目 `{}` 永久删除 {} 条记忆", target, matched_count),
        )?;
        Ok(ArchiveByTagReport {
            matched: matched_count,
            archived: deleted,
            memory_ids,
        })
    }

    /// 归档**近重复记忆的多余副本**（v0.11.7 / 记忆库维护）。
    ///
    /// 每组只保留一条"最优"副本，其余归档（可恢复）。保留规则按优先级：
    /// 1. `importance` 高者；
    /// 2. 正文更长者（信息更完整）；
    /// 3. `created_at` 更新者。
    ///
    /// - `threshold`：Jaccard 阈值（内部夹取到 0.5~1.0）
    /// - `project`：只在该项目内检测（`None` = 全库）
    /// - `include_synthesis`：是否把派生合成记忆纳入检测
    /// - `max_groups`：最多处理多少组（内部夹取到 1~100）
    /// - `dry_run`：只返回将归档的清单
    ///
    /// 注意：近重复是**近似**结果（MinHash-LSH），调用方应先 `dry_run`
    /// 预览再执行，不要把它当成"内容完全一致"的精确去重。
    ///
    /// `project` 为 `None` 表示全库；`_global_` 只是展示标签，不是真实项目名，
    /// 调用方应显式拒绝（`near_duplicate_groups` 的项目过滤是精确匹配，
    /// 传入 `_global_` 会静默 0 命中）。
    pub fn archive_duplicates(
        &self,
        threshold: f32,
        project: Option<&str>,
        include_synthesis: bool,
        max_groups: usize,
        dry_run: bool,
    ) -> Result<ArchiveByTagReport, PersistenceError> {
        let report =
            self.near_duplicate_groups(threshold, max_groups, 0, project, include_synthesis)?;
        if report.groups.is_empty() {
            return Ok(ArchiveByTagReport {
                matched: 0,
                archived: 0,
                memory_ids: Vec::new(),
            });
        }
        // 组内 ID 只用于定位；重新取一遍记忆以拿到 importance/正文/时间。
        let all = self.load_cached()?;
        let by_id: std::collections::HashMap<&str, &Memory> =
            all.iter().map(|m| (m.id.as_str(), m.as_ref())).collect();
        let mut victims: Vec<Memory> = Vec::new();
        for group in &report.groups {
            let mut members: Vec<&Memory> = group
                .memory_ids
                .iter()
                .filter_map(|id| by_id.get(id.as_str()).copied())
                .collect();
            if members.len() < 2 {
                continue;
            }
            // 保留"最优"副本，其余归档。排序完全确定，避免同分时结果漂移。
            members.sort_by(|a, b| {
                b.importance
                    .value()
                    .cmp(&a.importance.value())
                    .then_with(|| b.content.chars().count().cmp(&a.content.chars().count()))
                    .then_with(|| b.created_at.cmp(&a.created_at))
                    .then_with(|| a.id.cmp(&b.id))
            });
            victims.extend(members.into_iter().skip(1).cloned());
        }
        victims.sort_by_key(|m| m.created_at);
        let matched_count = victims.len();
        let memory_ids: Vec<String> = victims.iter().map(|m| m.id.clone()).collect();
        if dry_run || victims.is_empty() {
            return Ok(ArchiveByTagReport {
                matched: matched_count,
                archived: 0,
                memory_ids,
            });
        }
        self.archive_selected(
            victims,
            format!(
                "归档近重复记忆的多余副本 {} 条（每组保留一条）",
                matched_count
            ),
        )?;
        Ok(ArchiveByTagReport {
            matched: matched_count,
            archived: matched_count,
            memory_ids,
        })
    }

    /// 归档**旧格式洛书合成空壳**（v0.11.1 数据治理）。
    ///
    /// 旧格式（2026-11-17 前）的洛书合成只有一句标题、没有成员内容预览，
    /// 召回时是零信息噪声；当前 `build_luoshu_summary` 已改为带成员预览。
    /// 归档是**可恢复**的生命周期迁移（`unarchive` 可找回），不是删除。
    ///
    /// - `limit`：最多处理多少条（0 表示不限）；最旧优先，便于分块执行
    /// - `dry_run`：只返回命中清单，不实际归档
    pub fn archive_legacy_synthesis_shells(
        &self,
        limit: usize,
        dry_run: bool,
    ) -> Result<ArchiveByTagReport, PersistenceError> {
        let all = self.load_cached()?;
        let mut matched: Vec<Memory> = all
            .iter()
            .filter(|m| m.memory_type == MemoryType::Synthesis)
            .filter(|m| is_legacy_synthesis_shell(&m.content))
            .map(|m| m.as_ref().clone())
            .collect();
        matched.sort_by_key(|m| m.created_at);
        if limit > 0 {
            matched.truncate(limit);
        }
        let matched_count = matched.len();
        let memory_ids: Vec<String> = matched.iter().map(|m| m.id.clone()).collect();
        if dry_run || matched.is_empty() {
            return Ok(ArchiveByTagReport {
                matched: matched_count,
                archived: 0,
                memory_ids,
            });
        }
        self.archive_selected(
            matched,
            format!(
                "归档旧格式洛书合成空壳 {} 条（无成员内容预览）",
                matched_count
            ),
        )?;
        Ok(ArchiveByTagReport {
            matched: matched_count,
            archived: matched_count,
            memory_ids,
        })
    }

    /// 合并近重复记忆的元数据并归档副本（v0.11.7 / 记忆库维护）。
    ///
    /// 每组保留一条"最优"副本（规则同 [`Self::archive_duplicates`]），
    /// 把其余副本的 `tags` / `entities` / `source_ids` 并入保留项，
    /// `importance` 取最大，`event_id` 缺失时取第一个非空值；
    /// **不重写正文**，避免合并改变语义。其余副本归档（可恢复）。
    pub fn merge_duplicates(
        &self,
        threshold: f32,
        project: Option<&str>,
        include_synthesis: bool,
        max_groups: usize,
        dry_run: bool,
    ) -> Result<MergeDuplicatesReport, PersistenceError> {
        let report =
            self.near_duplicate_groups(threshold, max_groups, 0, project, include_synthesis)?;
        if report.groups.is_empty() {
            return Ok(MergeDuplicatesReport {
                matched_groups: 0,
                planned: 0,
                merged: 0,
                groups: Vec::new(),
                memory_ids: Vec::new(),
            });
        }
        let all = self.load_cached()?;
        let by_id: std::collections::HashMap<&str, &Memory> =
            all.iter().map(|m| (m.id.as_str(), m.as_ref())).collect();
        let mut groups: Vec<MergeDuplicateGroup> = Vec::new();
        let mut keepers: Vec<Memory> = Vec::new();
        let mut victims: Vec<Memory> = Vec::new();
        for group in &report.groups {
            let mut members: Vec<&Memory> = group
                .memory_ids
                .iter()
                .filter_map(|id| by_id.get(id.as_str()).copied())
                .collect();
            if members.len() < 2 {
                continue;
            }
            // 与 archive_duplicates 同一保留规则，保证两种操作看到同一条 keeper。
            members.sort_by(|a, b| {
                b.importance
                    .value()
                    .cmp(&a.importance.value())
                    .then_with(|| b.content.chars().count().cmp(&a.content.chars().count()))
                    .then_with(|| b.created_at.cmp(&a.created_at))
                    .then_with(|| a.id.cmp(&b.id))
            });
            let keeper = members[0];
            let merged_members = &members[1..];
            let mut updated = keeper.clone();
            for memory in merged_members {
                for tag in &memory.tags {
                    if !updated.tags.contains(tag) {
                        updated.tags.push(tag.clone());
                    }
                }
                for entity in &memory.entities {
                    if !updated.entities.contains(entity) {
                        updated.entities.push(entity.clone());
                    }
                }
                for source_id in &memory.source_ids {
                    if !updated.source_ids.contains(source_id) {
                        updated.source_ids.push(source_id.clone());
                    }
                }
                if memory.importance.value() > updated.importance.value() {
                    updated.importance = memory.importance;
                }
                if updated.event_id.is_none() {
                    updated.event_id = memory.event_id.clone();
                }
            }
            updated.updated_at = chrono::Utc::now();
            groups.push(MergeDuplicateGroup {
                keeper_id: keeper.id.clone(),
                merged_ids: merged_members.iter().map(|m| m.id.clone()).collect(),
                similarity: group.similarity,
            });
            victims.extend(merged_members.iter().map(|m| (*m).clone()));
            keepers.push(updated);
        }
        let planned = victims.len();
        let memory_ids: Vec<String> = victims.iter().map(|m| m.id.clone()).collect();
        if dry_run || victims.is_empty() {
            return Ok(MergeDuplicatesReport {
                matched_groups: groups.len(),
                planned,
                merged: 0,
                groups,
                memory_ids,
            });
        }
        // 先写保留项，再归档副本：写失败时副本仍在活跃库，不会出现"两边都没有"。
        self.persistence.update_memories(&keepers)?;
        self.archive_selected(victims, format!("合并近重复记忆：归档 {} 条副本", planned))?;
        Ok(MergeDuplicatesReport {
            matched_groups: groups.len(),
            planned,
            merged: planned,
            groups,
            memory_ids,
        })
    }

    /// 列出高价值且缺 event/entity 的记忆（v0.11.7 / 联想补全候选）。
    ///
    /// 只覆盖 `decision` / `experience` / `fact`，且 `importance >= min_importance`；
    /// 系统**不自动推断** event_id/entities，只把候选交给用户判断。
    pub fn annotation_candidates(
        &self,
        min_importance: u8,
        limit: usize,
        project: Option<&str>,
    ) -> Result<Vec<AnnotationCandidate>, PersistenceError> {
        let all = self.load_cached()?;
        let mut out: Vec<AnnotationCandidate> = all
            .iter()
            .map(|m| m.as_ref())
            .filter(|m| {
                matches!(
                    m.memory_type,
                    MemoryType::Decision | MemoryType::Experience | MemoryType::Fact
                )
            })
            .filter(|m| m.importance.value() >= min_importance)
            .filter(|m| m.event_id.is_none() || m.entities.is_empty())
            .filter(|m| project.map_or(true, |p| m.project.as_deref() == Some(p)))
            .map(|m| AnnotationCandidate {
                id: m.id.clone(),
                content: m.content.chars().take(200).collect(),
                project: m.project.clone(),
                memory_type: m.memory_type.as_str().to_string(),
                importance: m.importance.value(),
                has_event: m.event_id.is_some(),
                has_entities: !m.entities.is_empty(),
                created_at: m.created_at.to_rfc3339(),
            })
            .collect();
        out.sort_by(|a, b| {
            b.importance
                .cmp(&a.importance)
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        if limit > 0 {
            out.truncate(limit);
        }
        Ok(out)
    }

    /// 给单条记忆补全 `event_id` / `entities`（不修改正文）。
    ///
    /// 实体按 `(name, kind)` 去重；`event_id` 只接受非空值。
    /// 返回更新后的记忆；ID 不存在时返回 `None`。
    pub fn annotate_memory(
        &self,
        id: &str,
        event_id: Option<&str>,
        entities: Option<&[EventEntity]>,
    ) -> Result<Option<Memory>, PersistenceError> {
        let all = self.load_cached()?;
        let Some(mut memory) = all.iter().find(|m| m.id == id).map(|m| m.as_ref().clone()) else {
            return Ok(None);
        };
        let mut changed = false;
        if let Some(event_id) = event_id {
            let event_id = event_id.trim();
            if !event_id.is_empty() && memory.event_id.as_deref() != Some(event_id) {
                memory.event_id = Some(event_id.to_string());
                changed = true;
            }
        }
        if let Some(entities) = entities {
            for entity in entities {
                let name = entity.name.trim();
                if name.is_empty() {
                    continue;
                }
                let normalized = EventEntity::new(name, entity.kind);
                if !memory.entities.contains(&normalized) {
                    memory.entities.push(normalized);
                    changed = true;
                }
            }
        }
        if !changed {
            return Ok(Some(memory));
        }
        memory.updated_at = chrono::Utc::now();
        self.persistence
            .update_memories(std::slice::from_ref(&memory))?;
        self.invalidate_cache();
        self.record_audit(
            AuditEventType::MemoryAnnotated,
            format!("补全记忆 {} 的 event/entity", id),
            "记忆库维护页手动补全；不修改正文",
            vec![id.to_string()],
        );
        Ok(Some(memory))
    }

    /// 永久删除一组已筛选的记忆（`delete_by_project` 用）。
    ///
    /// 与 [`Self::archive_selected`] 的差别：不写 archive，直接 tombstone。
    /// 删除不可恢复；调用方必须已完成 dry-run 与二次确认。
    fn delete_selected(
        &self,
        selected: Vec<Memory>,
        description: String,
    ) -> Result<usize, PersistenceError> {
        if selected.is_empty() {
            return Ok(0);
        }
        let ids: Vec<String> = selected.iter().map(|m| m.id.clone()).collect();
        let deleted = self.persistence.delete_memories(&ids)?;
        // 批量删除后整库缓存失效一次：逐条 `cache.remove` 会反复重建 id 索引，
        // 大批量时退化为 O(N²)（v0.11.7 审查 P2）。
        self.invalidate_cache();
        for memory in &selected {
            self.clear_lifecycle(&memory.id);
        }
        // 与 forget 一致：图边清理失败不阻断主操作，但必须发声。
        if let Some(ref mut graph) = *self.graph_store.write_recover() {
            let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            if let Err(e) = graph.remove_edges_of_memories(&id_refs) {
                eprintln!(
                    "[delete] 批量清理 {} 条记忆的图边失败（删除已成功）: {}",
                    ids.len(),
                    e
                );
            }
        }
        self.record_audit(
            AuditEventType::MemoryDeleted,
            description,
            "删除不可恢复；由记忆库维护页发起",
            ids,
        );
        Ok(deleted)
    }

    /// 归档一组**已筛选**的记忆（`archive_expired` / `archive_by_tag` 共用）。
    fn archive_selected(
        &self,
        selected: Vec<Memory>,
        description: String,
    ) -> Result<usize, PersistenceError> {
        if selected.is_empty() {
            return Ok(0);
        }
        let count = selected.len();
        // 归档到冷存储
        self.persistence.add_to_archive(&selected)?;

        // 从活跃存储中删除（追加墓碑，跨进程安全；不再整库重写）
        let ids: Vec<String> = selected.iter().map(|m| m.id.clone()).collect();
        self.persistence.delete_memories(&ids)?;
        // v0.11：归档后清理图边与生命周期死行，避免悬空边/死行永久膨胀。
        // 清理失败不阻断归档（与 forget 的策略一致：主操作不因增强能力失败），
        // 但必须留下告警——否则悬空边会静默永久残留。
        // 必须**批量**清理：逐条调用会对 200MB+ 的图做 N 次全量落盘，
        // 大批量归档（如 2000+ 条旧合成空壳）必然触发 HTTP 超时。
        if let Some(ref mut graph) = *self.graph_store.write_recover() {
            let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            if let Err(e) = graph.remove_edges_of_memories(&id_refs) {
                eprintln!(
                    "[archive] 批量清理 {} 条记忆的图边失败（归档已成功）: {}",
                    ids.len(),
                    e
                );
            }
        }
        for memory in &selected {
            // `clear_lifecycle` 的 bool 表示"是否删掉了已有状态行"，
            // 从未被访问过的记忆本就返回 false（正常情况，不是失败），故不告警。
            self.clear_lifecycle(&memory.id);
        }
        // v0.5.4 写操作后标记缓存为脏
        self.invalidate_cache();
        // v0.11：归档是生命周期迁移（可恢复），必须留审计痕迹
        self.record_audit(
            AuditEventType::MemoryArchived,
            description,
            "归档记忆不再参与检索/列表/统计，但可从归档恢复",
            ids,
        );

        Ok(count)
    }

    /// 近重复报告（v0.11.1 / C6）。
    ///
    /// # 算法（MinHash-LSH）
    ///
    /// 全库两两比较是 O(N²)，11k 库不可接受。这里对每条记忆的字符二元组集合
    /// 计算 4 个独立 MinHash，按 `(band, minhash)` 分桶——Jaccard ≥ 0.85 的
    /// 两条记忆几乎必然在至少一个桶中相遇。桶内再做精确 Jaccard 校验。
    ///
    /// 已知边界：
    /// - **近似召回**：4 个单元素 band 的相遇概率为 `1-(1-s)^4`；
    ///   threshold=0.85 时漏报率约 0.05%，threshold=0.5 时约 6% ——
    ///   报告是近似结果，不是全量精确比对；
    /// - 单桶超过 500 条时跳过（避免退化桶导致 O(k²)），并置 `truncated=true`；
    /// - `max_scan` 只扫描前 N 条（默认全库），截断时 `truncated=true`；
    /// - **过滤先于统计**：`project` 精确匹配、`include_synthesis=false` 时排除
    ///   派生合成记忆；`total/scanned` 是过滤后的口径，不是全库口径。
    ///
    /// 返回的组按成员数降序；`similarity` 为组内**实际计算过的最高相似度**。
    pub fn near_duplicate_groups(
        &self,
        threshold: f32,
        max_groups: usize,
        max_scan: usize,
        project: Option<&str>,
        include_synthesis: bool,
    ) -> Result<DuplicateReport, PersistenceError> {
        let all = self.load_cached()?;
        // 过滤必须在 total/scanned 之前：否则报告会声称「扫描了全库」，
        // 而调用方以为拿到的是项目范围。`project` 语义与 ListFilter 一致：
        // None=全库，Some(p)=精确匹配（大小写敏感）。
        // 过期记忆已不在活跃库中，不能参与近重复检测：否则它可能因 importance
        // 更高被选为 keeper，导致活跃副本被归档、或合并结果写进不可见过的条目
        // （v0.11.7 提交前审查 P1）。
        let snapshot: Vec<&Memory> = all
            .iter()
            .map(|m| m.as_ref())
            .filter(|m| !m.is_expired())
            .filter(|m| include_synthesis || m.memory_type != MemoryType::Synthesis)
            .filter(|m| project.map_or(true, |p| m.project.as_deref() == Some(p)))
            .collect();
        let total = snapshot.len();
        let threshold = threshold.clamp(0.5, 1.0);
        let max_groups = max_groups.clamp(1, 100);
        let max_scan = if max_scan == 0 {
            total
        } else {
            max_scan.clamp(100, 50_000)
        };
        let scanned = total.min(max_scan);
        let mut truncated = scanned < total;

        let mut terms: Vec<std::collections::HashSet<String>> = Vec::with_capacity(scanned);
        let mut buckets: std::collections::HashMap<(u8, u64), Vec<usize>> =
            std::collections::HashMap::new();
        for (index, memory) in snapshot.iter().enumerate().take(scanned) {
            let set = Self::content_bigrams(&memory.content);
            if set.is_empty() {
                terms.push(set);
                continue;
            }
            for band in 0..4u8 {
                let hash = set
                    .iter()
                    .map(|term| fnv1a(band as u64 + 1, term.as_bytes()))
                    .min()
                    .unwrap_or(u64::MAX);
                buckets.entry((band, hash)).or_default().push(index);
            }
            terms.push(set);
        }

        let mut parent: Vec<usize> = (0..scanned).collect();
        let mut max_sim: std::collections::HashMap<usize, f32> = std::collections::HashMap::new();
        for members in buckets.values() {
            if members.len() < 2 {
                continue;
            }
            if members.len() > 500 {
                // 退化桶（如全库同一模板）：跳过并如实标记截断。
                truncated = true;
                continue;
            }
            for a in 0..members.len() {
                for b in (a + 1)..members.len() {
                    let left = members[a];
                    let right = members[b];
                    // 先算精确相似度再判连通：若先判同根就 continue，
                    // 组内后续高相似对不会计入 max_sim，报告的组相似度会偏低
                    // （v0.11.1 审查 P2）。
                    let sim = jaccard_sets(&terms[left], &terms[right]);
                    if sim < threshold {
                        continue;
                    }
                    let root_left = dsu_find(&mut parent, left);
                    let root_right = dsu_find(&mut parent, right);
                    if root_left != root_right {
                        parent[root_right] = root_left;
                        if let Some(previous) = max_sim.remove(&root_right) {
                            let entry = max_sim.entry(root_left).or_insert(previous);
                            *entry = entry.max(previous);
                        }
                    }
                    let root = dsu_find(&mut parent, left);
                    let entry = max_sim.entry(root).or_insert(sim);
                    *entry = entry.max(sim);
                }
            }
        }

        let mut grouped: std::collections::HashMap<usize, Vec<usize>> =
            std::collections::HashMap::new();
        for index in 0..scanned {
            let root = dsu_find(&mut parent, index);
            grouped.entry(root).or_default().push(index);
        }
        let mut groups: Vec<DuplicateGroup> = grouped
            .into_iter()
            .filter(|(_, members)| members.len() > 1)
            .map(|(root, members)| DuplicateGroup {
                memory_ids: members
                    .iter()
                    .map(|&index| snapshot[index].id.clone())
                    .collect(),
                contents: members
                    .iter()
                    .map(|&index| snapshot[index].content.chars().take(200).collect())
                    .collect(),
                similarity: max_sim.get(&root).copied().unwrap_or(threshold),
            })
            .collect();
        // 先按组大小降序，再按组内最小 ID 升序：保证组数超过 `max_groups` 时
        // **截断选择**也是确定的。否则 `HashMap` 的随机迭代顺序会让 dry_run
        // 预览与实际执行归档到不同的组（v0.11.7 审查 P1）。
        groups.sort_by(|a, b| {
            b.memory_ids
                .len()
                .cmp(&a.memory_ids.len())
                .then_with(|| a.memory_ids.iter().min().cmp(&b.memory_ids.iter().min()))
        });
        if groups.len() > max_groups {
            truncated = true;
            groups.truncate(max_groups);
        }

        Ok(DuplicateReport {
            project: project.map(str::to_string),
            include_synthesis,
            scanned,
            total,
            groups,
            truncated,
            method: "minhash_lsh".to_string(),
        })
    }

    /// 从归档恢复一条记忆：**从现在重新计时**后写回活跃库。
    ///
    /// 为什么必须重置时间：归档的记忆都已过期，若沿用原 `created_at`/`ttl_days`，
    /// 恢复后立刻又过期（`is_expired` 仍为 true），用户看到的是「恢复成功但查不到」。
    pub fn unarchive_memory(
        &self,
        id: &str,
        ttl_days: Option<u32>,
    ) -> Result<Option<Memory>, PersistenceError> {
        let archived = self.persistence.load_archived_memories()?;
        let Some(mut memory) = archived.into_iter().find(|m| m.id == id) else {
            return Ok(None);
        };
        let now = chrono::Utc::now();
        memory.created_at = now;
        memory.updated_at = now;
        memory.ttl_days = ttl_days.or(memory.ttl_days);
        // ★v0.11 独立审查修复（数据丢失窗口）：必须先写活跃库、再删归档。
        //   反向顺序（先删归档）一旦 `save_memory` 失败（磁盘满 / I/O 错误），
        //   记忆既不在归档也不在活跃库 ⇒ **永久丢失**；本顺序失败最多留下
        //   "活跃 + 归档各一份"的重复，可再次 unarchive / purge 收敛。
        self.persistence.save_memory(&memory)?;
        self.persistence.delete_from_archive(id)?;
        self.invalidate_cache();
        self.record_audit(
            AuditEventType::MemoryUnarchived,
            format!("从归档恢复记忆 {}（重新计时）", id),
            "恢复后从现在重新计时，避免恢复即再次过期",
            vec![id.to_string()],
        );
        Ok(Some(memory))
    }

    /// 从归档彻底删除一条记忆（不可恢复）。
    pub fn purge_archived(&self, id: &str) -> Result<bool, PersistenceError> {
        let deleted = self.persistence.delete_from_archive(id)?;
        if deleted {
            // 归档时已清理过图边/生命周期；此处再清一次是**防御性**的：
            // 若归档步骤曾部分失败（清理被 `let _ =` 吞掉），彻底删除是
            // 最后一次补救机会，避免悬空边永久残留。
            if let Some(ref mut graph) = *self.graph_store.write_recover() {
                let _ = graph.remove_edges_of_memory(id);
            }
            let _ = self.clear_lifecycle(id);
            self.record_audit(
                AuditEventType::MemoryPurged,
                format!("从归档彻底删除记忆 {}", id),
                "用户显式清除归档内容，此操作不可恢复",
                vec![id.to_string()],
            );
        }
        Ok(deleted)
    }

    /// 道枢映射: 坤卦·地 (☷) — 地势坤，持久化如大地之承载记忆
    /// 获取持久化层的引用
    pub fn persistence(&self) -> &P {
        &self.persistence
    }

    /// 获取道同构度指标快照（L5 监控仪表）
    ///
    /// 计算当前记忆库的完整健康度指标，包括：
    /// - 道同构度（幻和约束满足度）
    /// - 八卦分布熵
    /// - 合成/原始记忆比率
    pub fn dao_metrics_snapshot(
        &self,
    ) -> Result<crate::engine::dao_metrics::DaoMetricsSnapshot, PersistenceError> {
        let all = self.load_cached()?;
        let archived = self
            .persistence
            .load_archived_memories()
            .unwrap_or_default();

        let total = all.len();
        let crystallized = all
            .iter()
            .filter(|m| m.memory_type == MemoryType::Synthesis)
            .count();
        let archived_count = archived.len();

        // 计算平均洛书偏离度
        let vectors: Vec<[f32; 9]> = all.iter().filter_map(|m| m.luoshu_vector).collect();
        let avg_deviation = crate::engine::dao_metrics::compute_avg_luoshu_deviation(&vectors);

        // 计算八卦分布
        let mut bagua_counts = [0usize; 8];
        for m in all.iter() {
            if let Some(idx) = m.bagua_index {
                bagua_counts[idx as usize] += 1;
            }
        }

        Ok(self.dao_metrics.snapshot(
            total,
            crystallized,
            archived_count,
            avg_deviation,
            &bagua_counts,
        ))
    }

    /// 道枢映射: 道枢·全息 — 健康报告是系统全息状态的可解释性面板，如道枢之"环中"统观全局
    /// 生成系统健康报告（可解释性面板）
    ///
    /// 聚合编码器、调节器、合成日志、道同构度等所有子系统的状态，
    /// 生成统一的诊断视图。解决质疑四"可解释性下降"问题。
    ///
    /// 返回结构化的 SystemHealthReport，可序列化为 JSON 通过 API 暴露。
    pub fn health_report(&self) -> Result<SystemHealthReport, PersistenceError> {
        let all = self.load_cached()?;
        let _archived = self
            .persistence
            .load_archived_memories()
            .unwrap_or_default();

        let total = all.len();
        let active = all.iter().filter(|m| !m.is_expired()).count();
        let synthesis = all
            .iter()
            .filter(|m| m.memory_type == MemoryType::Synthesis)
            .count();
        let expired = all.iter().filter(|m| m.is_expired()).count();

        // 计算八卦分布
        let mut bagua_distribution = [0usize; 8];
        for m in all.iter() {
            if let Some(idx) = m.bagua_index {
                if (idx as usize) < 8 {
                    bagua_distribution[idx as usize] += 1;
                }
            }
        }

        // 计算平均洛书偏离度
        let vectors: Vec<[f32; 9]> = all.iter().filter_map(|m| m.luoshu_vector).collect();
        let avg_deviation = crate::engine::dao_metrics::compute_avg_luoshu_deviation(&vectors);

        // 编码器状态
        let encoder_status = self.luoshu_encoder.get_status();

        // 道同构度快照
        let dao_snapshot = self.dao_metrics.snapshot(
            total,
            synthesis,
            expired,
            avg_deviation,
            &bagua_distribution,
        );

        // 合成日志快照
        let journal_snapshot = self.synthesis_journal.read_recover().snapshot();

        // 调节器状态
        let regulator_state = self.dao_regulator.read_recover().get_state();

        // 低质量合成记忆数
        let low_quality = self
            .synthesis_journal
            .read()
            .unwrap()
            .get_low_quality_ids()
            .len();

        // 垃圾回收器统计（质疑五：运维可观测性）
        let gc_stats = self.memory_gc.read_recover().get_stats();

        // 用户反馈统计（质疑五：运维可观测性）
        let feedback_stats = self.user_feedback.read_recover().get_stats();

        // 复杂度预算（质疑五·终极：防止系统超出人类可理解范围）
        // 每次生成健康报告时更新复杂度预算，确保指标反映当前状态
        let max_causal_depth = self
            .complexity_budget
            .read()
            .unwrap()
            .causal_chains
            .iter()
            .map(|c| c.depth)
            .max()
            .unwrap_or(5);
        self.complexity_budget.write_recover().update(
            20, // 核心模块数（src/engine/*.rs + src/memory_store.rs + src/memory_types.rs）
            self.count_public_api_surface(),
            self.count_cross_module_dependencies(),
            max_causal_depth,
        );

        // v0.9.1 三阶段锁解耦：健康检查是读关键路径，绝不再持锁执行合成。
        // synthesis_pending 标记由后台结晶流水线（consolidation）的三阶段合成消费，
        // 避免 health/system 接口在持锁时触发数秒~数十秒的聚类计算导致 lock_busy。

        // v0.5.5 P1-1：获取 LLM 配置状态，传入健康报告
        let llm_configured = self.is_llm_configured();

        Ok(generate_health_report(
            encoder_status,
            dao_snapshot,
            journal_snapshot,
            regulator_state,
            total,
            active,
            synthesis,
            expired,
            low_quality,
            bagua_distribution,
            gc_stats,
            feedback_stats,
            self.complexity_budget.read_recover().clone(),
            &mut self.hint_escalation.write_recover(),
            // v0.5.5 P1-1：传入 LLM 配置状态，LLM 配置后编码器不再视为降级
            llm_configured,
        ))
    }

    /// 统计公开 API 表面（pub fn 数量）
    /// 用于复杂度预算的更新
    fn count_public_api_surface(&self) -> usize {
        // 当前系统的公开 API 约 200 个函数
        // 这是一个近似值，精确统计需要扫描所有源文件
        // 在实际 CI/CD 中可通过 cargo-public-api 或自定义脚本获取
        200
    }

    /// 统计跨模块依赖数量
    /// 用于复杂度预算的更新
    fn count_cross_module_dependencies(&self) -> usize {
        // 当前系统约 40 个跨模块依赖（engine 模块间相互引用）
        // 这是一个近似值，精确统计需要分析 use 语句
        40
    }

    /// 拆解合成记忆（Section 3.2 RecursiveUnfold）
    ///
    /// 将一条 Synthesis 类型的抽象记忆展开为具体子记忆。
    /// 算法：
    /// 1. 加载指定记忆，验证其类型为 Synthesis 且有洛书向量
    /// 2. 调用递归拆解算子，激活阈值 min_activation
    /// 3. 为每个子向量创建对应的子记忆（Fact 类型）
    /// 4. 子记忆继承父记忆的项目、标签和隐私设置
    ///
    /// 返回拆解出的子记忆列表及重构保真度。
    ///
    /// 参数：
    /// - `id`: 要拆解的合成记忆 ID
    /// - `min_activation`: 激活阈值（低于此值的九宫格位置不生成子记忆，默认 0.1）
    pub fn unfold_memory(
        &self,
        id: &str,
        min_activation: f32,
    ) -> Result<Option<(Vec<Memory>, f32)>, PersistenceError> {
        let all = self.load_cached()?;

        // 找到目标记忆
        let memory = match all.iter().find(|m| m.id == id) {
            Some(m) => m.clone(),
            None => return Ok(None),
        };

        // 仅支持拆解 Synthesis 类型且有洛书向量的记忆
        if memory.memory_type != MemoryType::Synthesis {
            return Ok(None);
        }

        let vector = match memory.luoshu_vector {
            Some(v) => LuoShuVector { values: v },
            None => return Ok(None),
        };

        // 执行递归拆解
        let unfold_result = recursive_unfold(&vector, min_activation.max(0.01));

        if unfold_result.sub_vectors.is_empty() {
            return Ok(Some((Vec::new(), 0.0)));
        }

        // 为每个子向量创建子记忆
        let mut sub_memories = Vec::with_capacity(unfold_result.sub_vectors.len());
        let bagua_names = crate::engine::mirror_trapezoid::BAGUA_CATEGORIES;

        for (i, sub_vec) in unfold_result.sub_vectors.iter().enumerate() {
            let proj = mirror_project(sub_vec);
            let category = bagua_names.get(proj.best_index).copied().unwrap_or("未知");

            let content = format!(
                "「拆解·{}」来自合成记忆的子步骤 #{}。类别: {}，权重: {:.2}",
                memory.content.chars().take(40).collect::<String>(),
                i + 1,
                category,
                unfold_result.sub_weights.get(i).copied().unwrap_or(0.0),
            );

            let mut sub_mem = Memory::new(
                content,
                MemoryType::Fact,
                memory.project.clone(),
                memory.tags.clone(),
                memory.importance,
                None,
            );
            sub_mem.source = Some(format!("unfold:{}", memory.id));
            sub_mem.source_ids = vec![memory.id.clone()];
            sub_mem.luoshu_vector = Some(sub_vec.values);
            sub_mem.bagua_index = Some(proj.best_index as u8);
            sub_mem.bagua_category = Some(proj.best_category.to_string());
            sub_mem.privacy_level = memory.privacy_level;
            sub_mem.session_id = memory.session_id.clone();
            sub_mem.user_id = memory.user_id.clone();

            // 持久化
            self.persistence.save_memory(&sub_mem)?;
            sub_memories.push(sub_mem);
        }

        // v0.5.4 写操作后标记缓存为脏
        self.invalidate_cache();

        Ok(Some((sub_memories, unfold_result.fidelity)))
    }

    /// 道枢映射: 兑卦·泽 (☱) — 说以利贞，记忆修正如泽水之润物无声
    /// 用户修正记忆（带版本追踪）
    ///
    /// 创建新版本而非直接覆盖，保留修正历史。
    /// 返回修正后的记忆。
    pub fn correct_memory(
        &self,
        id: &str,
        new_content: &str,
        reason: Option<&str>,
    ) -> Result<Option<Memory>, PersistenceError> {
        // 写者互斥由外层 `RwLock` 写锁保证（`SharedStore` 层）。
        let all = self.load_cached()?;
        // v0.11：只重写被修正的那一条。
        // 此前用 `replace_all_memories` 重写全库 —— 会把其他进程在快照之后
        // 写入的记忆一并覆盖掉（跨进程丢写），且代价随库规模线性增长。
        let Some(mut target) = all.iter().find(|m| m.id == id).map(|m| m.as_ref().clone()) else {
            return Ok(None);
        };
        let reason_str = reason.unwrap_or("用户修正").to_string();
        target.update_content_with_reason(new_content.to_string(), reason_str);
        // 追加修正标记到 source
        target.source = Some(format!("corrected: {}", reason.unwrap_or("未提供原因")));
        self.persistence.save_memory(&target)?;
        // v0.11：修正正文后强制重编码，避免语义检索继续用旧向量。
        #[cfg(feature = "ml")]
        crate::semantic_index::enqueue_force(&target.id, &target.content);
        // v0.5.4 写操作后标记缓存为脏
        self.invalidate_cache();

        // 记录指标：修正 + 1
        self.dao_metrics.record_correction();

        Ok(Some(target))
    }

    /// 生成系统健康聚合报告（质疑五·可理解性）
    ///
    /// 将分散在多个子系统中的状态指标聚合为一个人类可读的单一视图。
    /// 这是排查"检索质量在长期运行中略有下降"等微妙问题时
    /// 的"一站式入口"——无需逐个检查每个子系统。
    ///
    /// 道枢映射：中宫（五）— 统摄八方的核心枢纽。
    pub fn generate_health_report(&self) -> crate::engine::dao_regulator::SystemHealthReport {
        use crate::engine::dao_regulator::SystemHealthReport;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        // 采集记忆统计
        let all = self.load_cached().unwrap_or_default();
        let total = all.len();
        let active = all.iter().filter(|m| !m.is_expired()).count();
        let expired = all.iter().filter(|m| m.is_expired()).count();
        let synthesis_count = all
            .iter()
            .filter(|m| m.memory_type == MemoryType::Synthesis)
            .count();
        let quarantined_count = self
            .synthesis_journal
            .read()
            .unwrap()
            .get_low_quality_ids()
            .len();

        // 计算合成比率
        let synthesis_ratio = if active > 0 {
            synthesis_count as f32 / active as f32
        } else {
            0.0
        };

        // 采集道同构度快照
        let mut bagua_counts = [0usize; 8];
        let mut vectors: Vec<[f32; 9]> = Vec::new();
        for m in all.iter() {
            if let Some(idx) = m.bagua_index {
                if (idx as usize) < 8 {
                    bagua_counts[idx as usize] += 1;
                }
            }
            if let Some(v) = m.luoshu_vector {
                vectors.push(v);
            }
        }
        let avg_deviation = crate::engine::dao_metrics::compute_avg_luoshu_deviation(&vectors);
        let snapshot = self.dao_metrics.snapshot(
            total,
            synthesis_count,
            expired,
            avg_deviation,
            &bagua_counts,
        );
        let journal_snapshot = self.synthesis_journal.read_recover().snapshot();
        let feedback_stats = self.user_feedback.read_recover().stats();
        let regulator_state = self.dao_regulator.read_recover().get_state();

        // 计算综合健康评分
        let bagua_health = (snapshot.bagua_entropy / 3.0).min(1.0);
        let deviation_health = (1.0 - avg_deviation).max(0.0);
        let coupling_health = 1.0 - regulator_state.coupling_score;
        let overall_health = (snapshot.dao_isomorphism_score * 0.35
            + bagua_health * 0.2
            + deviation_health * 0.2
            + (1.0 - synthesis_ratio.min(1.0)) * 0.15
            + coupling_health * 0.1)
            .clamp(0.0, 1.0);

        let health_level = if overall_health > 0.7 {
            "healthy"
        } else if overall_health > 0.4 {
            "degraded"
        } else {
            "critical"
        };

        // 编码器状态
        let encoder_status = self.luoshu_encoder.get_status();
        let encoder_mode = encoder_status.mode.clone();
        // v0.5.5 P1-1：LLM 配置后替代本地 ML 模型提供语义理解能力
        // 如果 LLM 已配置，编码器不再视为"降级"，系统模式为 Healthy
        let llm_configured = self.is_llm_configured();
        let encoder_degraded = if llm_configured {
            // LLM 已配置 → 编码器不视为降级（LLM 提供语义理解能力）
            false
        } else {
            encoder_mode == "statistical" || Self::check_encoder_degraded(&self.luoshu_encoder)
        };
        let encoder_recovery_progress = if encoder_degraded {
            let (successes, threshold) = Self::get_encoder_recovery_progress(&self.luoshu_encoder);
            if threshold > 0 {
                Some(successes as f32 / threshold as f32)
            } else {
                Some(0.0)
            }
        } else {
            None
        };

        // 审计状态
        let audit_chain_verification = self.audit_trail.read_recover().verify_integrity();
        let audit_chain_valid = audit_chain_verification.is_valid;

        // 灾难性事件
        let catastrophic_events = self.dao_regulator.read_recover().get_catastrophic_events();
        let catastrophic_event_count = catastrophic_events.len();
        let last_catastrophic_event = catastrophic_events.last().map(|e| e.diagnosis.clone());

        SystemHealthReport {
            timestamp_ms: now,
            overall_health,
            health_level: health_level.to_string(),
            encoder_mode,
            encoder_degraded,
            encoder_recovery_progress,
            dao_score: snapshot.dao_isomorphism_score,
            bagua_entropy: snapshot.bagua_entropy,
            is_oscillating: regulator_state.is_oscillating,
            is_drifting: regulator_state.is_drifting,
            is_frozen: regulator_state.is_frozen,
            coupling_score: regulator_state.coupling_score,
            information_gain_threshold: self
                .dao_regulator
                .read_recover()
                .information_gain_threshold,
            threshold_baseline: self.dao_regulator.read_recover().threshold_baseline(),
            threshold_ema: self.dao_regulator.read_recover().threshold_ema(),
            synthesis_min_cluster: self
                .synthesis_min_cluster
                .load(std::sync::atomic::Ordering::Acquire),
            synthesis_ratio,
            synthesis_rate_per_minute: journal_snapshot.synthesis_rate_per_minute,
            synthesis_count,
            quarantined_count,
            total_feedback: feedback_stats.total_feedback,
            positive_feedback_ratio: feedback_stats.positive_ratio,
            implicit_feedback_enabled: self
                .user_feedback
                .read_recover()
                .is_implicit_feedback_enabled(),
            consent_granted: self.user_feedback.read_recover().is_consent_granted(),
            total_audit_events: self.audit_trail.read_recover().total_events(),
            audit_chain_valid,
            audit_persistence_enabled: self.audit_trail.read_recover().has_persistence(),
            audit_seal_verified: self.audit_trail.read_recover().seal_verified(),
            gc_pending: self.gc_pending.load(std::sync::atomic::Ordering::Relaxed),
            gc_last_run_ms: self.memory_gc.read_recover().last_run_ms(),
            synthesis_pending: self
                .synthesis_pending
                .load(std::sync::atomic::Ordering::Relaxed), // v0.5.4
            catastrophic_event_count,
            last_catastrophic_event,
            total_memories: total,
            active_memories: active,
            expired_memories: expired,
            decay_rate: self.decay_config.read_recover().decay_rate,
        }
    }
}

// v0.9.7 structural refactor (GLOBAL_CODE_REVIEW_REPORT P2-2/P2-4): the
// inline test island of memory_store.rs was extracted to
// src/memory_store_tests.rs and is re-included here via #[path]. Module name
// and test visibility are unchanged, so `cargo test` runs the same cases.
#[cfg(test)]
#[path = "memory_store_tests.rs"]
mod memory_store_tests;
