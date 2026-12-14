// ============================================================
// RRF 融合 — 倒数排名融合 (Reciprocal Rank Fusion)
//
// 从 server.rs 和 v1_api.rs 中提取的公共 RRF 融合逻辑。
// 用于将多路检索结果（快速通路 + 深度通路）合并为统一排序。
// ============================================================

// v0.9.11（G9 / CR-15）：改从**纯数据契约模块** `memory_store_types` 取类型，
// 而不是从存储实现模块 `memory_store`（后者只是 `pub use` 再导出同一类型）。
// 目的：切断 engine（Layer 2）→ memory_store（Layer 1 实现）的反向依赖边，
// 使引擎不再耦合于"存储怎么实现"，只依赖"数据长什么样"。
use crate::memory_store_types::RecallResult;
use crate::memory_types::Memory;
use std::collections::{HashMap, HashSet};

/// 默认 RRF 常数 k（控制排名对分数的敏感度，k 越大排名差异越小）
pub const RRF_DEFAULT_K: f32 = 60.0;

/// 查询中"具体线索词"的命中数（代码类问题优先 Deep 的判据）。
fn specific_term_count(query: &str) -> usize {
    let specific_terms = [
        "traceback",
        "module",
        "moduleNotFoundError",
        "borrow checker",
        "cargo",
        "500",
        "404",
        "超时",
        "错误",
        "报错",
        "异常",
        "依赖",
        "组件",
        "接口",
    ];
    specific_terms
        .iter()
        .filter(|term| query.to_lowercase().contains(&term.to_lowercase()))
        .count()
}

/// 是否为"具体线索"查询（代码/报错类）。
///
/// 要求**至少 2 个**具体线索词：单个「接口 / 组件 / 依赖」在中文记忆查询里
/// 过于常见（如「上次那个接口怎么改的」），若按 1 个词就保留深度路，
/// 会让本次「无语义时关闭深度路」的修复在大量中文查询上失效。
fn query_is_specific(query: &str) -> bool {
    specific_term_count(query) >= 2
}

/// 根据查询是否包含具体错误或组件线索调整检索通路权重。
/// 具体问题优先 Deep，泛化问题保持等权，避免泛化词污染结果。
pub fn query_path_weights(query: &str) -> (f32, f32) {
    let specific = specific_term_count(query);
    let (fast, deep) = if specific >= 2 {
        (0.8, 1.8)
    } else if specific == 1 {
        (1.0, 1.4)
    } else {
        // ★ 已标定（v0.9.12，LongMemEval oracle；库=306/top_k=100；生产配置 + 一致性加成）：
        //
        //   | (fast, deep) | R_sim | P_noise |
        //   |---|---|---|
        //   | **(1.0, 1.0) 现行** | **0.7486** | 0.8556 |
        //   | (2.0, 1.0) 偏向 BM25 | 0.7090 | 0.8633 |
        //   | (3.0, 1.0) | 0.7119 | 0.8633 |
        //   | (1.0, 2.0) 偏向 deep | 0.7147 | 0.8622 |
        //   | (0.5, 1.0) | 0.7147 | 0.8622 |
        //
        // ⇒ **等权已是局部最优**：任何偏移都掉 3.4~4.0pp。
        //   两个方向都被否证 ⇒ ①"把权重挪给 BM25"不成立（deep 在 BM25 之上确有增量）；
        //   ②"更偏 deep"也不成立。**已试过，勿再调**（旋钮已移除，保持源码=线上行为）。
        (1.0, 1.0)
    };
    // v0.9.17：深度路权重**可缩放**（A/B 用，默认 1.0 = 零行为变更）。
    //
    // 为什么需要这个旋钮：语义路（bge 句向量）接入后，深度路（洛书 9 维）
    // 与它**不是同一类证据**——前者读语义，后者不读（实测打乱字符顺序分类不变）。
    // 需要能单独把深度路权重降到 0，验证"语义路是否足以替代它"。
    let deep_scale = std::env::var("LRC_RRF_DEEP_WEIGHT")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(1.0);
    (fast, deep * deep_scale)
}

/// 语义路权重（环境变量 `LRC_RRF_SEMANTIC_WEIGHT`，默认 1.0）。
///
/// 与 `query_path_weights` 分开：语义路不随查询意图变化（它读的是语义本身），
/// 只作为全局可调项供 A/B 使用。
pub fn semantic_weight() -> f32 {
    std::env::var("LRC_RRF_SEMANTIC_WEIGHT")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(1.0)
}

/// 三路融合的最终权重 `(fast, deep, semantic)`。
///
/// # 语义可用时深度路默认降为 0（v0.9.17 实测定标）
///
/// 深度路（洛书 9 维）**不读语义**（打乱字符顺序分类不变），与语义路不是
/// 同一类证据。实测（LongMemEval oracle，5 题）：
///
/// | 配置 | R@10 | MRR@10 |
/// |---|---|---|
/// | BM25 only | 1.0000 | **0.9000** |
/// | fast + deep | 1.0000 | 0.8400 |
/// | fast + semantic | 1.0000 | 0.8667 |
/// | fast + deep + semantic | 1.0000 | 0.8400 |
///
/// ⇒ 深度路与语义路**等权并存**会把 MRR 拉回 0.84（两者互相稀释）；
/// 语义可用时把深度路降为 0，既保留语义收益，又避免无语义证据对撞。
/// 生产库 8 条查询实测：deep=0 与 deep=1 的 top1 **7/8 完全相同**，
/// 唯一差异项两者都无关 ⇒ 降为 0 不损失生产质量。
///
/// # 语义不可用时：通用自然语言查询也降为 0（2026-11-10 实测定标）
///
/// 非 ML 构建（语义索引为空）下，此前保留 deep=1.0 作为"冷启动兜底"。
/// 但同实例对照（LongMemEval 94 条，fast vs fusion）显示深度路**净负**：
///
/// | 指标 | fast | fusion(deep=1) | fusion(deep=0) |
/// |---|---|---|---|
/// | Session R@10 | 0.9574 | 0.9468 | **0.9574** |
/// | Turn R@10 | 0.8617 | 0.7979 | **0.8617** |
/// | Session MRR | 0.8921 | 0.7419 | **0.8921** |
/// | Turn MRR | 0.6212 | 0.3846 | **0.6212** |
///
/// ⇒ 通用自然语言查询下，深度路的 20 条几何候选把 fast 的正确结果挤下去
/// （Turn MRR −23.7pp）。`deep=0` 与 fast **逐位一致**。
///
/// **保留例外**：代码/报错类"具体线索"查询（`query_is_specific`）仍保留深度路，
/// 因为该场景下深度路是既有标定的一部分（见 `query_path_weights`）。
///
/// 显式设置 `LRC_RRF_DEEP_WEIGHT` 时**以显式值为准**（A/B 与回退用）。
pub fn fused_weights(query: &str, semantic_available: bool) -> (f32, f32, f32) {
    let (fast, deep) = query_path_weights(query);
    let explicit = std::env::var_os("LRC_RRF_DEEP_WEIGHT").is_some();
    let deep = if explicit {
        deep
    } else if semantic_available {
        // 语义可用：深度路与语义路对撞会互相稀释
        0.0
    } else if query_is_specific(query) {
        // 代码/报错类具体问题：保留深度路（既有标定）
        deep
    } else {
        // 通用自然语言 + 无语义：深度路实测净负，关闭
        0.0
    };
    (fast, deep, semantic_weight())
}

/// 单条记忆的通路贡献明细（阶段D 联想解释用，只观测不排序）。
///
/// 与 `RrfFusedResult` 的 memories/scores 平行，记录每个聚合桶在快速
/// 路径与深度路径上的 RRF 贡献分及各自排名，供面向用户的"为什么联想
/// 这条"解释；该数据不参与排序决策，仅为观测信息。
#[derive(Debug, Clone, Copy, Default)]
pub struct RrfContribution {
    /// 快速路径贡献分 = fast_weight / (k + fast_rank)
    pub fast_contrib: f32,
    /// 深度路径贡献分 = deep_weight / (k + deep_rank)
    pub deep_contrib: f32,
    /// 语义路径贡献分 = semantic_weight / (k + semantic_rank)
    pub semantic_contrib: f32,
    /// 在快速路径结果中的排名（1 起，未命中为 None）
    pub fast_rank: Option<usize>,
    /// 在深度路径结果中的排名（1 起，未命中为 None）
    pub deep_rank: Option<usize>,
    /// 在语义路径结果中的排名（1 起，未命中为 None）
    pub semantic_rank: Option<usize>,
}

impl RrfContribution {
    /// 真实融合贡献分（各路贡献之和，与排序无关，仅供观测/解释）
    pub fn fused_contrib(&self) -> f32 {
        self.fast_contrib + self.deep_contrib + self.semantic_contrib
    }

    /// 命中的检索通路列表（"fast"/"deep"/"semantic"）
    pub fn hit_paths(&self) -> Vec<&'static str> {
        let mut paths = Vec::with_capacity(3);
        if self.fast_rank.is_some() {
            paths.push("fast");
        }
        if self.deep_rank.is_some() {
            paths.push("deep");
        }
        if self.semantic_rank.is_some() {
            paths.push("semantic");
        }
        paths
    }
}

/// RRF 融合结果：按分数排序的记忆列表及对应的分数，含每条的路径贡献明细
pub struct RrfFusedResult {
    pub memories: Vec<Memory>,
    pub scores: Vec<f32>,
    pub total_candidates: usize,
    /// 与 memories 平行的每桶通路贡献（阶段D 联想解释，只观测）
    pub contributions: Vec<RrfContribution>,
}

/// 记忆内容指纹：对规范化内容（trim 去首尾空白）计算 FNV-1a 64 位稳定哈希。
/// 同内容跨 id/project 分裂时指纹一致，用于聚合键；不参与排序。
fn content_fingerprint(content: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in content.trim().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// RRF 融合聚合键：(source, 内容指纹)。
///
/// v0.9.6 t3 修复：同一物理内容（如 USER_GUIDE.md 片段）在库中按 project 分裂
/// 为不同 id 的记忆时，按 `m.id` 聚合无法合并 fast/deep 两路的 RRF 贡献
/// （各仅 1/(k+rank)），导致正确目标记忆跌出 fused top1。改用
/// (source, 内容指纹) 后，同源同内容的记忆聚到同一桶累加融合分；
/// 跨来源的同文本（source 不同）仍保持独立桶，不会误并。
fn fusion_key(memory: &Memory) -> String {
    let source = memory.source.as_deref().unwrap_or("");
    let fingerprint = content_fingerprint(&memory.content);
    format!("{}::{}", source, fingerprint)
}

/// 倒数排名融合 (RRF, Reciprocal Rank Fusion)
///
/// 将快速通路和深度通路的结果合并，使用 RRF 公式计算融合分数。
/// 公式: score = sum(1 / (k + rank_i))，其中 k = 60
///
/// 返回按融合分数降序排列的结果，最多取 top_k 条。
pub fn rrf_fuse(
    fast: &RecallResult,
    deep: &RecallResult,
    top_k: usize,
    rrf_k: f32,
) -> RrfFusedResult {
    rrf_fuse_weighted(fast, deep, top_k, rrf_k, 1.0, 1.0)
}

/// 带检索通路权重的 RRF 融合。
///
/// 权重用于表达查询意图：具体错误/组件查询提高深度路径权重，
/// 泛化查询保持快速路径和深度路径等权，避免破坏默认行为。
pub fn rrf_fuse_weighted(
    fast: &RecallResult,
    deep: &RecallResult,
    top_k: usize,
    rrf_k: f32,
    fast_weight: f32,
    deep_weight: f32,
) -> RrfFusedResult {
    rrf_fuse_paths(&[(fast, fast_weight), (deep, deep_weight)], top_k, rrf_k)
}

/// 三路 RRF 融合（快速 / 深度 / **语义**）。
///
/// # 为什么需要第三路（全局视角）
///
/// 快速路只认词面；深度路的洛书 9 维**不读语义**（实测打乱字符顺序分类不变）。
/// 语义路（bge 句向量余弦）是唯一能回答"重要日子 ↔ 结婚纪念日"这类
/// 词面零重叠、语义强相关的通路。三路融合让"词面命中"与"语义命中"
/// 各自贡献名次分，而不是让无语义的几何路与词面路等权对撞。
///
/// # 同分定序（与两路版保持同一纪律）
///
/// 1. fast 命中优先（词面证据最硬）；
/// 2. 其次 semantic 命中优先（稠密语义证据）；
/// 3. 最后按聚合键字典序（确定性，与质量无关）。
///
/// 深度路**不参与**同分定序：它的分值来自无语义的几何空间，
/// 用它定序等于把噪声当判据。
#[allow(clippy::too_many_arguments)] // 三路结果 + 三个权重 + 出口上限，拆结构体反而降低可读性
pub fn rrf_fuse_three(
    fast: &RecallResult,
    deep: &RecallResult,
    semantic: &RecallResult,
    top_k: usize,
    rrf_k: f32,
    fast_weight: f32,
    deep_weight: f32,
    semantic_weight: f32,
) -> RrfFusedResult {
    rrf_fuse_paths(
        &[
            (fast, fast_weight),
            (deep, deep_weight),
            (semantic, semantic_weight),
        ],
        top_k,
        rrf_k,
    )
}

/// 通用多路 RRF 融合实现。
///
/// 路径顺序固定为 `[fast, deep, semantic]`（调用方保证），
/// 贡献明细按该顺序写入对应字段。
fn rrf_fuse_paths(paths: &[(&RecallResult, f32)], top_k: usize, rrf_k: f32) -> RrfFusedResult {
    // 参数无效时返回空结果，避免 NaN/无穷分数污染排序。
    if !rrf_k.is_finite()
        || rrf_k < 0.0
        || paths
            .iter()
            .any(|(_, weight)| !weight.is_finite() || *weight < 0.0)
    {
        // 2026-09-01 修复(P2)：非法参数给出诊断日志，避免被误读为"无召回"
        eprintln!(
            "[rrf] 非法参数：rrf_k={} weights={:?}，已返回空融合结果",
            rrf_k,
            paths.iter().map(|(_, w)| *w).collect::<Vec<_>>()
        );
        return RrfFusedResult {
            memories: Vec::new(),
            scores: Vec::new(),
            total_candidates: 0,
            contributions: Vec::new(),
        };
    }
    // scores 是召回器的平行元数据；RRF 的排名以 memories 顺序为准，
    // 不因 scores 长度不一致而制造虚假条目，输出 scores 始终与 memories 对齐。
    // 聚合键升级：(source, 内容指纹)。同源同内容的记忆（即使因 project
    // 分裂为不同 id）合并为一桶累加各路贡献；跨来源同文本不误并。
    let mut fused_scores: HashMap<String, f32> = HashMap::new();
    let mut key_to_memory: HashMap<String, Memory> = HashMap::new();
    // 阶段D：每桶的各路贡献明细（联想解释用，只观测不参与排序）
    let mut key_contributions: HashMap<String, RrfContribution> = HashMap::new();

    for (path_idx, (result, weight)) in paths.iter().enumerate() {
        // 同一路径内同一聚合桶只计首次出现（rank 与贡献一致）：
        // 重复记录会导致分数被多次累加而 rank 仅保留末次，解释层无法还原。
        let mut seen: HashSet<String> = HashSet::new();
        for (rank, m) in result.memories.iter().enumerate() {
            let key = fusion_key(m);
            if !seen.insert(key.clone()) {
                continue; // 同路径重复桶：跳过，避免贡献与排名不一致
            }
            // RRF ranks are one-based; the enumeration index is zero-based.
            let score = weight / (rrf_k + (rank + 1) as f32);
            *fused_scores.entry(key.clone()).or_insert(0.0) += score;
            let contrib = key_contributions.entry(key.clone()).or_default();
            match path_idx {
                0 => {
                    contrib.fast_contrib += score;
                    contrib.fast_rank = Some(rank + 1);
                }
                1 => {
                    contrib.deep_contrib += score;
                    contrib.deep_rank = Some(rank + 1);
                }
                _ => {
                    contrib.semantic_contrib += score;
                    contrib.semantic_rank = Some(rank + 1);
                }
            }
            key_to_memory.entry(key).or_insert_with(|| m.clone());
        }
    }

    // 按融合分数排序；只保留有限结果，避免异常输入传播。
    //
    // ★ v0.9.13（确定性修复）：同分项必须按**聚合键字典序**定序。
    //   修前只按分数稳定排序，而输入来自 `HashMap::into_iter()` ⇒ 同分桶的先后
    //   取决于该进程的随机哈希种子；实测同一查询在同一进程重复调用、
    //   以及跨进程之间都会出现顺序抖动（集合一致、位置仅 47~61/100 相同），
    //   使 A/B 对照与回归基线无法逐字节比对。
    //   `key` 是 `(source, 内容指纹)`：与质量无关、只做确定性定序，
    //   因此**不改变任何一条记忆的融合分数，也不改变集合**（仅同分次序固定）。
    let mut scored: Vec<(f32, String)> = fused_scores
        .into_iter()
        .filter(|(_, score)| score.is_finite())
        .map(|(key, score)| (score, key))
        .collect();
    // S4.1 廉价改法（2026-11-03）：同分时优先"fast 命中且排名更靠前"的桶。
    //
    // 背景：等权 RRF 下两路各占 rank1 时融合分相同（1/(k+1)），原实现按聚合键
    // 字典序定序——与质量无关，实测 kubernetes 查询的 top1 会落到 deep 的无关笔记。
    // 本开关只改**同分次序**，不改任何分数、不改集合。
    //
    // 2026-11-03 实测（8 条查询 + 5 题 LongMemEval）：
    //   · R@10 / MRR@10 两臂完全相同（无回退）；
    //   · 8 条 top1 中 7 条不变，kubernetes 从"AML 参赛调研"（无关）变为
    //     "玄盾 Web Demo 部署架构"（相关）⇒ 严格改善、0 回退。
    // 故默认开启；设 LRC_RRF_FAST_TIEBREAK=0 可回退到旧的字典序定序。
    let fast_tiebreak = std::env::var("LRC_RRF_FAST_TIEBREAK")
        .map(|v| v != "0")
        .unwrap_or(true);
    // 三路时追加"语义命中优先"：语义证据强于无语义的几何证据。
    let semantic_tiebreak = paths.len() >= 3;
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                if !fast_tiebreak {
                    return std::cmp::Ordering::Equal;
                }
                let fa = key_contributions.get(&a.1).and_then(|c| c.fast_rank);
                let fb = key_contributions.get(&b.1).and_then(|c| c.fast_rank);
                match (fa, fb) {
                    (Some(ra), Some(rb)) => ra.cmp(&rb),
                    (Some(_), None) => std::cmp::Ordering::Less, // fast 命中优先
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                }
            })
            .then_with(|| {
                if !semantic_tiebreak {
                    return std::cmp::Ordering::Equal;
                }
                let sa = key_contributions.get(&a.1).and_then(|c| c.semantic_rank);
                let sb = key_contributions.get(&b.1).and_then(|c| c.semantic_rank);
                match (sa, sb) {
                    (Some(ra), Some(rb)) => ra.cmp(&rb),
                    (Some(_), None) => std::cmp::Ordering::Less, // 语义命中优先
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                }
            })
            .then_with(|| a.1.cmp(&b.1))
    });

    // 截取 top_k
    let total = key_to_memory.len();
    let top_scored = scored.iter().take(top_k);
    let mut result_memories = Vec::new();
    let mut result_scores = Vec::new();
    for (score, key) in top_scored {
        if let Some(memory) = key_to_memory.remove(key) {
            result_memories.push(memory);
            result_scores.push(*score);
        }
    }
    // 按 result_memories 相同顺序取出对应桶的贡献明细
    let result_contributions: Vec<RrfContribution> = scored
        .iter()
        .take(top_k)
        .filter_map(|(_, key)| key_contributions.remove(key))
        .collect();

    RrfFusedResult {
        memories: result_memories,
        scores: result_scores,
        total_candidates: total,
        contributions: result_contributions,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        fused_weights, fusion_key, query_path_weights, rrf_fuse_three, rrf_fuse_weighted,
        RRF_DEFAULT_K,
    };
    use crate::memory_store_types::RecallResult;
    use crate::memory_types::{Importance, Memory, MemoryType};

    fn make_memory(id: &str, content: &str, source: Option<&str>, project: Option<&str>) -> Memory {
        let mut m = Memory::new(
            content.to_string(),
            MemoryType::Fact,
            project.map(str::to_string),
            vec![],
            Importance::default(),
            None,
        );
        m.id = id.to_string();
        m.source = source.map(str::to_string);
        m
    }

    #[test]
    fn 具体错误查询提高深度权重() {
        let (fast, deep) = query_path_weights("Python ModuleNotFoundError traceback 怎么排查");
        assert!(deep > fast);
    }

    #[test]
    fn 泛化查询保持等权() {
        assert_eq!(query_path_weights("如何改善代码质量"), (1.0, 1.0));
    }

    /// 2026-11-10 实测定标：无语义 + 通用自然语言 ⇒ 深度路关闭（deep=0）。
    #[test]
    fn 无语义时通用查询关闭深度路() {
        let (fast, deep, semantic) = fused_weights("我上次说的数据库选型是什么", false);
        assert_eq!(fast, 1.0);
        assert_eq!(deep, 0.0, "通用查询在无语义时应关闭深度路");
        assert_eq!(semantic, 1.0);
    }

    /// 代码/报错类具体查询仍保留深度路（既有标定）。
    #[test]
    fn 无语义时具体代码查询保留深度路() {
        let (_, deep, _) = fused_weights("ModuleNotFoundError traceback 怎么排查", false);
        assert!(deep > 0.0, "具体代码查询应保留深度路");
    }

    /// 语义可用时深度路关闭（既有 v0.9.17 标定）。
    #[test]
    fn 有语义时深度路关闭() {
        let (_, deep, _) = fused_weights("我上次说的数据库选型是什么", true);
        assert_eq!(deep, 0.0);
    }

    /// t3 根因场景：同一物理内容（USER_GUIDE.md 片段）按 project 分裂为两条
    /// 不同 id 的记忆（fast 命中 v8、deep 命中 v7）。按 id 聚合时两路各得
    /// 1/(k+rank) 无法合并，正确目标跌出 fused top1；按 (source, 内容指纹)
    /// 聚合后双路贡献累加，应回到 top1（输出记忆保留 fast 路径那条）。
    #[test]
    fn 同源同内容跨id分裂的记忆在融合时聚为一桶() {
        let fast = RecallResult {
            memories: vec![
                make_memory(
                    "fast-id-a",
                    "Rust 编译失败 服务模块缺失 依赖版本过旧 建议更新",
                    Some("USER_GUIDE.md"),
                    Some("proj-x"),
                ),
                make_memory(
                    "fast-id-b",
                    "完全无关的干扰记忆内容",
                    Some("OTHER.md"),
                    Some("proj-x"),
                ),
            ],
            scores: vec![1.0, 0.8],
            total: 2,
            regression_evidence: std::collections::HashMap::new(),
        };
        let deep = RecallResult {
            memories: vec![
                // 与 fast-id-a 同内容同来源、但不同 id（跨 project 分裂）
                make_memory(
                    "deep-id-a",
                    "Rust 编译失败 服务模块缺失 依赖版本过旧 建议更新",
                    Some("USER_GUIDE.md"),
                    Some("proj-y"),
                ),
                make_memory("deep-id-b", "另一条干扰记忆", None, None),
            ],
            scores: vec![0.95, 0.7],
            total: 2,
            regression_evidence: std::collections::HashMap::new(),
        };
        let fused = rrf_fuse_weighted(&fast, &deep, 10, RRF_DEFAULT_K, 1.0, 1.8);
        assert_eq!(
            fused.total_candidates, 3,
            "应聚为 3 个唯一 (source, 指纹) 桶"
        );
        let top = &fused.memories[0];
        assert!(
            top.content.contains("Rust 编译失败"),
            "双路贡献合并后目标记忆应回到 fused top1，实际 top1: {}",
            top.content
        );
        assert_eq!(top.id, "fast-id-a", "同桶保留先到（fast 路径）的记忆对象");
        assert_eq!(
            fusion_key(top),
            fusion_key(&fast.memories[0]),
            "top1 应为 a 记忆所在桶"
        );
    }

    /// 保守性：不同来源的同文本不得误并（各保留独立桶）。
    #[test]
    fn 不同来源的同文本不被误并() {
        let fast = RecallResult {
            memories: vec![make_memory(
                "id1",
                "同一段完全相同的文本内容",
                Some("doc-a.md"),
                None,
            )],
            scores: vec![1.0],
            total: 1,
            regression_evidence: std::collections::HashMap::new(),
        };
        let deep = RecallResult {
            memories: vec![make_memory(
                "id2",
                "同一段完全相同的文本内容",
                Some("doc-b.md"),
                None,
            )],
            scores: vec![0.9],
            total: 1,
            regression_evidence: std::collections::HashMap::new(),
        };
        let fused = rrf_fuse_weighted(&fast, &deep, 10, RRF_DEFAULT_K, 1.0, 1.0);
        assert_eq!(fused.total_candidates, 2, "跨来源同文本应保持两条独立记忆");
        assert_eq!(fused.memories.len(), 2);
    }

    /// 同一路径内重复桶：只计首次出现的贡献与排名，避免分数累加但 rank 覆盖。
    #[test]
    fn 同路径重复桶只计一次贡献() {
        // fast 路径中同一 (source, 指纹) 桶出现两次（第 1、3 位）
        let fast = RecallResult {
            memories: vec![
                make_memory("dup-1", "Rust 编译失败 full", Some("doc.md"), None),
                make_memory("other", "无关记忆", Some("other.md"), None),
                make_memory("dup-2", "Rust 编译失败 full", Some("doc.md"), None),
            ],
            scores: vec![1.0, 0.5, 0.4],
            total: 3,
            regression_evidence: std::collections::HashMap::new(),
        };
        let deep = RecallResult {
            memories: vec![make_memory("deep-x", "无关深度记忆", Some("deep.md"), None)],
            scores: vec![0.8],
            total: 1,
            regression_evidence: std::collections::HashMap::new(),
        };
        let fused = rrf_fuse_weighted(&fast, &deep, 10, RRF_DEFAULT_K, 1.0, 1.0);
        // 只应出现 3 个唯一桶：dup、other、deep-x
        assert_eq!(fused.total_candidates, 3, "同路径重复桶应只聚为一个桶");
        // dup 桶（Rust 编译失败 full/doc.md）的融合分数应等于仅一次 fast 贡献
        let dup_key = fusion_key(&fast.memories[0]);
        let expected_dup_score = 1.0 / (RRF_DEFAULT_K + 1.0); // 第 1 位，未累积第 3 位
        let dup_score = fused
            .memories
            .iter()
            .zip(fused.scores.iter())
            .find(|(m, _)| fusion_key(m) == dup_key)
            .map(|(_, s)| *s);
        assert!(dup_score.is_some(), "dup 桶应出现在融合结果中");
        let dup_score = dup_score.unwrap();
        assert!(
            (dup_score - expected_dup_score).abs() < 1e-4,
            "重复桶分数应为单次贡献 {expected_dup_score}，实际 {dup_score}"
        );
        // rank 为 1 的贡献存在（深度路径的 deep-x 有 fast_rank=None，dup 桶 fast_rank=1）
        assert!(
            fused.contributions.iter().any(|c| c.fast_rank == Some(1)),
            "fast 路径第 1 位桶应有 rank=1 的贡献明细"
        );
    }

    /// 非法 RRF 参数应返回空结果而非 NaN 污染。
    #[test]
    fn 非法参数返回空结果() {
        let fast = RecallResult {
            memories: vec![make_memory("id", "内容", Some("a.md"), None)],
            scores: vec![1.0],
            total: 1,
            regression_evidence: std::collections::HashMap::new(),
        };
        let deep = RecallResult {
            memories: vec![],
            scores: vec![],
            total: 0,
            regression_evidence: std::collections::HashMap::new(),
        };
        let fused = rrf_fuse_weighted(&fast, &deep, 10, f32::NAN, 1.0, 1.0);
        assert!(fused.memories.is_empty(), "NaN rrf_k 应返回空结果");
        for score in fused.scores {
            assert!(score.is_finite(), "输出分数必须有限");
        }
    }

    /// 阶段D：贡献明细与 memories 平行，双路命中桶同时含两路排名与贡献分。
    #[test]
    fn 双路命中的桶贡献明细可观测() {
        let fast = RecallResult {
            memories: vec![
                make_memory(
                    "fast-a",
                    "Rust 编译失败 依赖缺失 更新建议",
                    Some("GUIDE.md"),
                    None,
                ),
                make_memory("fast-b", "干扰内容 B", Some("OTHER.md"), None),
            ],
            scores: vec![1.0, 0.8],
            total: 2,
            regression_evidence: std::collections::HashMap::new(),
        };
        let deep = RecallResult {
            memories: vec![
                make_memory(
                    "deep-a",
                    "Rust 编译失败 依赖缺失 更新建议",
                    Some("GUIDE.md"),
                    None,
                ),
                make_memory("deep-c", "深度命中的另一条", Some("DEEP.md"), None),
            ],
            scores: vec![0.95, 0.6],
            total: 2,
            regression_evidence: std::collections::HashMap::new(),
        };
        let (fw, dw) = (1.0, 1.8);
        let fused = rrf_fuse_weighted(&fast, &deep, 10, RRF_DEFAULT_K, fw, dw);
        assert_eq!(
            fused.memories.len(),
            fused.contributions.len(),
            "贡献明细必须与结果平行"
        );

        // 找到双路命中的桶（a 记忆所在桶）
        let idx = fused
            .memories
            .iter()
            .position(|m| m.content.contains("Rust 编译失败"))
            .expect("a 记忆应在融合结果中");
        let c = fused.contributions[idx];
        assert_eq!(c.fast_rank, Some(1), "a 在 fast 路径排第 1");
        assert_eq!(c.deep_rank, Some(1), "a 在 deep 路径排第 1");
        assert_eq!(c.hit_paths(), vec!["fast", "deep"], "双路均应命中");

        let expected_fast = fw / (RRF_DEFAULT_K + 1.0);
        let expected_deep = dw / (RRF_DEFAULT_K + 1.0);
        assert!(
            (c.fast_contrib - expected_fast).abs() < 1e-5,
            "fast 贡献分应等于 fw/(k+1)，实际 {}",
            c.fast_contrib
        );
        assert!(
            (c.deep_contrib - expected_deep).abs() < 1e-5,
            "deep 贡献分应等于 dw/(k+1)，实际 {}",
            c.deep_contrib
        );
        assert!(
            (c.fused_contrib() - (expected_fast + expected_deep)).abs() < 1e-5,
            "真实融合贡献分应为两路之和"
        );
    }

    /// 阶段D：单路命中的桶，另一路排名与贡献应为空/0。
    #[test]
    fn 无效参数返回空结果且不产生非有限分数() {
        let empty = RecallResult {
            memories: vec![],
            scores: vec![],
            total: 0,
            regression_evidence: std::collections::HashMap::new(),
        };
        for (k, fw, dw) in [
            (f32::NAN, 1.0, 1.0),
            (-1.0, 1.0, 1.0),
            (1.0, f32::INFINITY, 1.0),
            (1.0, 1.0, -1.0),
        ] {
            let fused = rrf_fuse_weighted(&empty, &empty, 10, k, fw, dw);
            assert!(fused.memories.is_empty());
            assert!(fused.scores.iter().all(|score| score.is_finite()));
        }
    }

    #[test]
    fn 分数长度不一致时结果仍保持对齐() {
        let fast = RecallResult {
            memories: vec![make_memory("a", "内容", None, None)],
            scores: vec![],
            total: 1,
            regression_evidence: std::collections::HashMap::new(),
        };
        let empty = RecallResult {
            memories: vec![],
            scores: vec![],
            total: 0,
            regression_evidence: std::collections::HashMap::new(),
        };
        let fused = rrf_fuse_weighted(&fast, &empty, 10, 60.0, 1.0, 1.0);
        assert_eq!(fused.memories.len(), fused.scores.len());
    }

    #[test]
    fn 单路命中的桶仅一路有贡献() {
        let fast = RecallResult {
            memories: vec![make_memory(
                "only-fast",
                "仅快速命中内容",
                Some("FAST.md"),
                None,
            )],
            scores: vec![1.0],
            total: 1,
            regression_evidence: std::collections::HashMap::new(),
        };
        let deep = RecallResult {
            memories: vec![],
            scores: vec![],
            total: 0,
            regression_evidence: std::collections::HashMap::new(),
        };
        let fused = rrf_fuse_weighted(&fast, &deep, 10, RRF_DEFAULT_K, 1.0, 1.8);
        let c = &fused.contributions[0];
        assert_eq!(c.fast_rank, Some(1));
        assert_eq!(c.deep_rank, None, "deep 未命中该桶");
        assert_eq!(c.deep_contrib, 0.0);
        assert_eq!(c.hit_paths(), vec!["fast"]);
    }

    /// v0.9.13 确定性修复：同分桶必须按聚合键字典序定序，且同进程重复调用结果逐位一致。
    ///
    /// 构造两个融合分完全相同的桶（fast 第 1 位 与 deep 第 1 位，权重等），
    /// 修复前它们的先后取决于 HashMap 的随机种子；修复后必须**确定性**。
    ///
    /// v0.9.17 更新：S4.1 起同分定序规则为「fast 命中优先 → 语义命中优先 →
    /// 聚合键字典序」。本用例的 fast 桶有 fast_rank、deep 桶没有 ⇒
    /// fast 桶必须在前（这正是 S4.1 要修的场景），且重复调用逐位一致。
    #[test]
    fn 同分桶按聚合键定序且重复调用完全一致() {
        let fast = RecallResult {
            memories: vec![make_memory("fast-z", "快速独有内容 Z", Some("z.md"), None)],
            scores: vec![1.0],
            total: 1,
            regression_evidence: std::collections::HashMap::new(),
        };
        let deep = RecallResult {
            memories: vec![make_memory("deep-a", "深度独有内容 A", Some("a.md"), None)],
            scores: vec![1.0],
            total: 1,
            regression_evidence: std::collections::HashMap::new(),
        };
        // 两桶分数都是 1/(k+1)，属于同分
        let first = rrf_fuse_weighted(&fast, &deep, 10, RRF_DEFAULT_K, 1.0, 1.0);
        assert_eq!(first.memories.len(), 2);
        assert!(
            (first.scores[0] - first.scores[1]).abs() < 1e-6,
            "构造前提：两桶应同分，实际 {} vs {}",
            first.scores[0],
            first.scores[1]
        );
        let keys: Vec<String> = first.memories.iter().map(fusion_key).collect();
        // S4.1：fast 命中优先（与质量无关的字典序只在"同为 fast 或同为非 fast"时生效）
        assert_eq!(
            keys[0],
            fusion_key(&fast.memories[0]),
            "同分时 fast 命中桶必须在前"
        );

        // 同进程重复 20 次，序列必须逐位一致（修复前会因 HashMap 种子抖动）
        for i in 0..20 {
            let again = rrf_fuse_weighted(&fast, &deep, 10, RRF_DEFAULT_K, 1.0, 1.0);
            let again_keys: Vec<String> = again.memories.iter().map(fusion_key).collect();
            assert_eq!(again_keys, keys, "第 {} 次重复调用顺序与首次不一致", i + 1);
        }
    }

    /// 三路融合：语义命中在同分时优先于无语义的深度命中。
    #[test]
    fn 三路融合语义命中优先于深度命中() {
        let empty = RecallResult {
            memories: vec![],
            scores: vec![],
            total: 0,
            regression_evidence: std::collections::HashMap::new(),
        };
        let deep = RecallResult {
            memories: vec![make_memory("deep-a", "深度独有内容 A", Some("a.md"), None)],
            scores: vec![1.0],
            total: 1,
            regression_evidence: std::collections::HashMap::new(),
        };
        let semantic = RecallResult {
            memories: vec![make_memory("sem-z", "语义独有内容 Z", Some("z.md"), None)],
            scores: vec![0.9],
            total: 1,
            regression_evidence: std::collections::HashMap::new(),
        };
        let fused = rrf_fuse_three(&empty, &deep, &semantic, 10, RRF_DEFAULT_K, 1.0, 1.0, 1.0);
        assert_eq!(fused.memories.len(), 2);
        assert_eq!(
            fused.memories[0].id, "sem-z",
            "同分时语义命中应排在深度命中之前"
        );
        assert_eq!(fused.contributions[0].semantic_rank, Some(1));
        assert_eq!(fused.contributions[0].deep_rank, None);
    }
}
