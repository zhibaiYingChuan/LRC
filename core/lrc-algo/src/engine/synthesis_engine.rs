// ============================================================
// 许可证: Apache License 2.0（见仓库根目录 LICENSE）
// 本文件按 Apache-2.0 开源许可授权，可自由使用、修改与分发。
// ============================================================
//
// 合成引擎 (SynthesisEngine)
//
// 从 memory_store.rs 中提取的合成逻辑，降低单文件复杂度。
//
// 职责：
//   - 记忆簇发现（并查集聚类）
//   - 合成摘要生成（模板法）
//   - 洛书驱动递归合成（RecursiveCompose）
//   - 合成去重
//
// 不负责：
//   - 记忆存储（由 Persistence trait 负责）
//   - 检索（由 trapped_focus_recall / recall 负责）
//   - 调节（由 DaoRegulator 负责）
// ============================================================

use crate::engine::dao_metrics::DaoMetrics;
use crate::engine::luoshu_encoder::LuoShuVector;
use crate::engine::mirror_trapezoid::{mirror_project, recursive_compose};
use crate::engine::synthesis_journal::SynthesisJournal;
use crate::graph_store::{EdgeType, GraphMemoryStore};
use crate::memory_types::{Importance, Memory, MemoryType};
use crate::persistence::Persistence;
use std::sync::atomic::{AtomicBool, Ordering};

/// 协作式取消检查粒度（v0.9.7）
///
/// `cluster_from_all` 的 O(n²) 全对 Jaccard 比较最坏约 12.5 万次（n 上限 500）。
/// 若每轮内层循环都读一次原子标志，检查开销会显著侵蚀计算本身；
/// 每 64 次探测检查一次，兼顾"响应及时"（最多多算 63 次比较，微秒级）
/// 与"开销可忽略"。取值理由与 `memory_store.rs` 的取消检查点同源。
const CANCEL_CHECK_INTERVAL: usize = 64;

/// 读取取消标志（缺失/未置位 = 不取消）
///
/// 内存序用 `Acquire`，与写入端的 `Release` 配对——保证置位前一瞬的
/// 副作用对读到 `true` 的线程可见（与 v0.9.7 r15 统一的内存序口径一致）。
#[inline]
fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Acquire))
}

/// 洛书合成·跨卦相似合并阈值（组质心余弦）
///
/// 硬八卦分类把「内容敏感」的洛书向量按 argmax 落到 8 个离散卦位。两条高度相似
/// 的记忆若恰分居分类边界两侧（实测：近义文本余弦 ≈ 0.94，却分落「离」「坎」），
/// 就会各自不足 `min_cluster` 而被漏合成——近义记忆退回 Jaccard 兜底，
/// 削弱洛书几何合成这条**本体路径**的真实能力。
///
/// 因此对「不足 `min_cluster`」的卦组，按**组质心余弦**并入最相近的卦组：
/// 只补回被硬分类切开的高相似记忆，达标卦组的既有合成结果不受影响。
///
/// 取值 0.75：显著高于「无关对」的洛书余弦（实测约 0.56），又低于「近义对」
/// （实测约 0.94），可稳定分离二者。属 `enc-1c 阈值重标定`的校准对象，
/// 后续按真实语料分布复核。
const LUOSHU_NEIGHBOR_MERGE_COSINE: f32 = 0.75;

/// 计算卦组质心向量（成员 `luoshu_vector` 的逐维均值；无有效向量返回 None）
fn group_centroid(group: &[&Memory]) -> Option<LuoShuVector> {
    let mut acc = [0.0f32; 9];
    let mut n = 0usize;
    for m in group {
        if let Some(v) = m.luoshu_vector {
            for (a, b) in acc.iter_mut().zip(v.iter()) {
                *a += *b;
            }
            n += 1;
        }
    }
    if n == 0 {
        return None;
    }
    for a in acc.iter_mut() {
        *a /= n as f32;
    }
    Some(LuoShuVector { values: acc })
}

/// 两卦组的质心余弦（任一组无有效向量时返回 0）
fn centroid_cosine(a: &[&Memory], b: &[&Memory]) -> f32 {
    match (group_centroid(a), group_centroid(b)) {
        (Some(ca), Some(cb)) => ca.cosine_similarity(&cb),
        _ => 0.0,
    }
}

/// 把「不足 `min_cluster`」的高相似卦组并回最相近的卦组。
///
/// 纯数据驱动、无副作用。卦组最多 8 个，故最坏开销 O(8² × 轮数) 可忽略。
/// 合并方向：小组合并进大组（保留大组的卦位键，用于后续类别标签）。
fn merge_undersized_bagua_groups(
    mut groups: std::collections::HashMap<u8, Vec<&Memory>>,
    min_cluster: usize,
) -> std::collections::HashMap<u8, Vec<&Memory>> {
    loop {
        let keys: Vec<u8> = groups.keys().copied().collect();
        let mut best: Option<(u8, u8, f32)> = None;
        for i in 0..keys.len() {
            for j in (i + 1)..keys.len() {
                let (a, b) = (keys[i], keys[j]);
                if groups[&a].len() >= min_cluster && groups[&b].len() >= min_cluster {
                    continue; // 两组都达标：保持原样，不改动既有合成
                }
                let cos = centroid_cosine(&groups[&a], &groups[&b]);
                if cos >= LUOSHU_NEIGHBOR_MERGE_COSINE && best.map_or(true, |(_, _, c)| cos > c) {
                    best = Some((a, b, cos));
                }
            }
        }
        let Some((a, b, _)) = best else { break };
        let (keep, remove) = if groups[&a].len() >= groups[&b].len() {
            (a, b)
        } else {
            (b, a)
        };
        let moved = groups.remove(&remove).expect("刚查过的组必然存在");
        groups.get_mut(&keep).expect("保留组必然存在").extend(moved);
    }
    groups
}

/// 合成触发阈值的**单一真源**（v0.9.11 / G9 / CR-24）。
///
/// 修前该默认值 `3` 在 **8 个文件、13 处**各自硬编码
/// （`memory_store.rs`、`consolidation.rs`、`bin/server.rs`、`arch_config.rs`、
/// `engine/synthesis_engine.rs`、`engine/dao_regulator.rs` …）
/// ⇒ 前台 `/consolidate` 与后台结晶一旦改漏一处，就会**静默分歧**：
/// 同一份记忆在两条链路上被判定为"够不够合成"的结论不同，且没有任何报错。
pub const DEFAULT_MIN_CLUSTER: usize = 3;

/// 合成相似度阈值的**单一真源**（v0.9.11 / G9 / CR-24）。理由同 [`DEFAULT_MIN_CLUSTER`]。
pub const DEFAULT_SIMILARITY: f32 = 0.4;

/// 合成引擎配置
#[derive(Debug, Clone)]
pub struct SynthesisConfig {
    /// 合成触发阈值：相似记忆数量达到此值时才触发合成（默认 [`DEFAULT_MIN_CLUSTER`]）
    pub min_cluster: usize,
    /// 合成相似度阈值：Jaccard 相似度超过此值归入同一簇（默认 [`DEFAULT_SIMILARITY`]）
    pub similarity: f32,
}

impl Default for SynthesisConfig {
    fn default() -> Self {
        Self {
            min_cluster: DEFAULT_MIN_CLUSTER,
            similarity: DEFAULT_SIMILARITY,
        }
    }
}

/// 合成记忆承载的标签上限。
///
/// ## 为什么必须设上限（实测数据）
///
/// 修前是「全组成员标签的**无界并集**」。本机 LRC 真实库实测：
/// 1089 条洛书合成记忆的 `tags` 长度 **中位数 449、最大 5512**，
/// 而它们的 `content` 只有 17~46 字（纯标题）。后果：
/// 1. 一条合成记忆就带几百上千个标签 ⇒ 按标签过滤时它几乎必然被命中，
///    「标签检索」退化为「全库检索」；
/// 2. 每条记忆序列化体积从几百字节涨到几十 KB，`memories.json` 被撑大；
/// 3. 标签对合成记忆**没有语义定位价值** —— 它描述的是「成员各是什么」，
///    而不是「这条摘要是什么」。
///
/// 取 16：足够概括簇的主题（实测同卦簇的公共标签通常 3~8 个），
/// 又不至于让单条记忆的元数据失控。按**频次降序**取，保证留下的是
/// 多数成员共有的标签，而不是某个成员独有的一次性标签。
pub const SYNTHESIS_TAG_LIMIT: usize = 16;

/// 合成摘要里最多列几条成员预览。
///
/// 与 [`build_synthesis_summary`] 的 `take(3)` 一致：3 条足以让接手方
/// 判断「这条摘要讲的是哪件事」，再多就退化成了「把原文搬过来」。
pub const SYNTHESIS_SNIPPET_LIMIT: usize = 3;

/// 单条成员预览的字符上限。
pub const SYNTHESIS_SNIPPET_CHARS: usize = 80;

/// 从簇成员统计标签，取**出现频次最高的前 N 个**。
///
/// ## 与无界并集的区别
///
/// 无界并集（`if !all_tags.contains(tag) { push }`）会把「只有一条成员
/// 提到的临时标签」也收进来 —— 实测一条合成记忆攒到 5512 个标签，
/// 其中绝大多数只出现一次。按频次降序取前 N，语义上只保留
/// 「这个簇共同在说的事」。
fn top_tags(members: &[&Memory], limit: usize) -> Vec<String> {
    let mut freq: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for m in members {
        // 同一成员重复标签只计一次（标签是集合语义）
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for tag in &m.tags {
            if seen.insert(tag.as_str()) {
                *freq.entry(tag.as_str()).or_insert(0) += 1;
            }
        }
    }
    let mut sorted: Vec<(&str, usize)> = freq.into_iter().collect();
    // 频次降序；同频按字典序，保证输出**确定**（同输入必得同输出）
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    sorted
        .into_iter()
        .take(limit)
        .map(|(tag, _)| tag.to_string())
        .collect()
}

/// 构造**带成员内容**的合成摘要。
///
/// ## 为什么不能只有标题（这是本函数存在的唯一理由）
///
/// 修前洛书路径的摘要是一句写死的标题：
/// ```text
/// 「洛书合成·变动触发」823 条相关记忆的几何融合结果。
/// ```
/// 实测全库 1089 条合成记忆**全部**是这个形态（17~46 字），且
/// `importance = 8` —— 它们一旦被召回，注入上下文的是**零信息**，
/// 却占掉了 13.6% 的库位和 50% 的 `importance=8` 名额。
///
/// 现在摘要必须包含每个成员的**实际内容预览**，否则「合成」只是
/// 把 N 条碎片换成 1 条空壳，碎片化问题反而被掩盖。
fn build_luoshu_summary(category: &str, members: &[&Memory]) -> String {
    let mut out = format!(
        "「洛书合成·{}」{} 条记忆的融合结果。",
        category,
        members.len()
    );
    if members.is_empty() {
        return out;
    }
    out.push('\n');
    for m in members.iter().take(SYNTHESIS_SNIPPET_LIMIT) {
        // 折叠换行：摘要里的条目必须逐条可读，不能把一条里多行混进别的条目
        let flat: String = m.content.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview: String = flat.chars().take(SYNTHESIS_SNIPPET_CHARS).collect();
        out.push_str("- ");
        out.push_str(preview.trim());
        if flat.chars().count() > SYNTHESIS_SNIPPET_CHARS {
            out.push('…');
        }
        out.push('\n');
    }
    if members.len() > SYNTHESIS_SNIPPET_LIMIT {
        out.push_str(&format!(
            "（另有 {} 条未列出）",
            members.len() - SYNTHESIS_SNIPPET_LIMIT
        ));
    }
    out.trim_end().to_string()
}

/// 二层聚类：语义向量阈值（余弦）。
///
/// ## 为什么是 0.88（实测标定，非拍脑袋）
///
/// 本机 LRC 真实库（6349 条去重后非合成记忆的 768 维 bge 向量）实测：
/// ```text
/// 随机对余弦  p50=0.787  p90=0.872  p99=0.909
///   ≥0.85: 20.0%   ≥0.88: 10.8%   ≥0.90: 2.0%
/// ```
/// 取 0.88 = 落在 p90 与 p99 之间：既让「同一次排查的连续结论」聚到一起
/// （实测 dsh 数据上 0.88 时 133 个 ≥3 条簇），又不把整体话题（p50≈0.75~0.79）
/// 全吞进一簇。
pub const SEMANTIC_CLUSTER_COSINE: f32 = 0.88;

/// 二层聚类：单簇成员上限。
///
/// ## 为什么必须设上限（这是二层聚类存在的核心目的）
///
/// 修前 `plan_luoshu` 用 `bagua_index`（**仅 8 个值**）分组，等于把全库切成
/// 8 堆。实测：
/// ```text
/// 卦位「依附关联」5809 条 / 「变动触发」1407 条
/// 合成记忆的 source_ids 中位数 205、p90 922、max 5321
/// 每条合成记忆的来源跨项目数中位数 13、最大 34
/// ```
/// 这不是「把相关几条收成一条」，而是「把全库一半搅成一坨」——
/// 摘要只能列 3 条成员，剩下 5300 条等于没被表达。
///
/// 取 8：实测在 0.88 阈值下，上限 8 与上限 12/20 的簇质量差别很小，
/// 但 8 能保证「一条摘要讲一件事」——3 条预览 + 5 条支撑，
/// 再多就开始混杂多个主题。
pub const SEMANTIC_CLUSTER_MAX_SIZE: usize = 8;

/// 记忆 id → 语义向量（768 维 bge 等）。缺失的 id 走原卦位分组。
pub type SemanticVectorMap = std::collections::HashMap<String, Vec<f32>>;

/// 判断语义向量是否可用于聚类（维度一致且非零）。
fn usable_vectors(vectors: &SemanticVectorMap) -> Option<usize> {
    // 取出现最多的维度作为基准：容器里若混有多种维度的向量（换过模型），
    // 只保留与基准一致的，其余当缺失处理 —— 混维度算余弦是**未定义**行为。
    let mut dims: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for v in vectors.values() {
        if v.len() >= 8 {
            *dims.entry(v.len()).or_insert(0) += 1;
        }
    }
    dims.into_iter()
        .max_by_key(|(_, n)| *n)
        .map(|(d, _)| d)
        .filter(|_| vectors.len() >= 2)
}

fn cosine_unit(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for i in 0..a.len() {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    if na <= 1e-12 || nb <= 1e-12 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// 用一个**半径约束的贪心聚类**把一个大卦组切成语义子簇。
///
/// ## 为什么不用单链连通分量（实测否决）
///
/// 在真实 6349 条数据上，单链（任意一对 ≥ 阈值即连通）在 0.88 阈值下
/// 仍产生 **6166 条的超大簇** —— 相似关系通过长链条传递，把无关内容串起来。
/// 半径约束（成员只需与**种子**相似，不需两两相似）才能切出有界的语义簇。
///
/// ## 输出契约
/// - 返回的每个子簇**只含提供了可用向量的成员**；无向量的成员不参与第二层，
///   由调用方并入原卦位组（保持既有行为，不因缺向量而丢数据）。
/// - 每个子簇长度 ≤ `max_size`，且 ≥ `min_size`；不足 `min_size` 的子簇
///   会被丢弃（调用方把它们并回主组）。
/// - 输出**确定**：同一输入必然产生同一划分（按输入顺序取种子，不依赖哈希序）。
fn split_by_semantics<'a>(
    group: &[&'a Memory],
    vectors: &SemanticVectorMap,
    base_dim: usize,
    threshold: f32,
    min_size: usize,
    max_size: usize,
) -> Vec<Vec<&'a Memory>> {
    // 只取有向量且维度匹配的成员（保持输入顺序 ⇒ 输出确定）
    let usable: Vec<(&'a Memory, &Vec<f32>)> = group
        .iter()
        .filter_map(|m| {
            let v = vectors.get(&m.id)?;
            if v.len() != base_dim {
                return None;
            }
            Some((*m, v))
        })
        .collect();
    if usable.len() < min_size {
        return Vec::new();
    }

    // 预归一化，避免在 O(n²) 循环里重复开方
    let normalized: Vec<Vec<f32>> = usable
        .iter()
        .map(|(_, v)| {
            let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if n <= 1e-12 {
                vec![0.0; v.len()]
            } else {
                v.iter().map(|x| x / n).collect()
            }
        })
        .collect();

    let n = usable.len();
    let mut assigned = vec![false; n];
    let mut clusters: Vec<Vec<&Memory>> = Vec::new();

    for seed in 0..n {
        if assigned[seed] {
            continue;
        }
        assigned[seed] = true;
        let mut members: Vec<&Memory> = vec![usable[seed].0];
        for j in (seed + 1)..n {
            if members.len() >= max_size {
                break;
            }
            if assigned[j] {
                continue;
            }
            if cosine_unit(&normalized[seed], &normalized[j]) >= threshold {
                assigned[j] = true;
                members.push(usable[j].0);
            }
        }
        if members.len() >= min_size {
            clusters.push(members);
        }
    }
    clusters
}

/// 合成计划（纯计算结果，不含持久化与内存副作用）
///
/// 三阶段锁解耦（v0.9.1）的核心数据结构，消除合成在计算期间长时间持有全局锁：
///   - Phase 1（持锁读快照）：`MemoryStore::synthesis_snapshot()`
///   - Phase 2（无锁计算）：`SynthesisEngine::plan_luoshu` / `plan_jaccard` 产出本结构
///   - Phase 3（持锁写回）：`MemoryStore::apply_synthesis_plan()`
#[derive(Debug, Default)]
pub struct SynthesisPlan {
    /// 待写入的合成记忆
    pub batch: Vec<Memory>,
    /// 待写入的图边：(synthesis_id, source_ids, confidence)
    pub graph_edges: Vec<(String, Vec<String>, f32)>,
    /// 待记录的合成日志
    pub journal_entries: Vec<SynthesisJournalEntry>,
    /// 合成数量
    pub synthesized: usize,
}

/// 合成日志条目（延迟到 apply 阶段写入，避免计算阶段持锁）
#[derive(Debug, Clone)]
pub struct SynthesisJournalEntry {
    pub synthesis_id: String,
    pub trigger_source: String,
    pub bagua_category: String,
    pub bagua_index: u8,
    pub source_ids: Vec<String>,
    pub confidence: f32,
    pub member_count: usize,
}

/// 合成引擎
///
/// 负责记忆的自动合成，支持两种模式：
/// 1. Jaccard 文本相似度聚类（try_synthesize）
/// 2. 洛书几何分类合成（luoshu_synthesize）
pub struct SynthesisEngine {
    config: SynthesisConfig,
}

/// Jaccard 比较用的预计算集合（词集 + 字符 bigram）。
///
/// **为什么需要**：`find_similar` 的全库扫描里，查询文本会被重复处理 N 次
/// （每次 `to_lowercase` + 建集合）。7048 条实测单次扫描约 100ms，其中查询侧
/// 的重复预处理占相当比例。预计算一次后，扫描只处理候选侧。
///
/// **等价性**：字符 bigram 用 `(char, char)` 而非 `String`，与
/// `format!("{}{}", a, b)` 一一对应，交集/并集计数完全相同 ⇒ 结果逐位一致。
#[derive(Debug, Clone)]
pub struct JaccardTerms {
    has_cjk: bool,
    bigrams: std::collections::HashSet<(char, char)>,
    /// 词集：仅**不含 CJK** 时构建（CJK 模式只用 bigram，避免无谓的字符串分配）
    words: Option<std::collections::HashSet<String>>,
}

impl JaccardTerms {
    /// 从文本构建预计算集合（小写归一 + 字符 bigram + 按需词集）
    pub fn new(text: &str) -> Self {
        let lower = text.to_lowercase();
        let has_cjk = lower
            .chars()
            .any(|c| (c as u32) >= 0x4E00 && (c as u32) <= 0x9FFF);
        let bigrams = lower
            .chars()
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[0], w[1]))
            .collect();
        let words = if has_cjk {
            None
        } else {
            Some(lower.split_whitespace().map(String::from).collect())
        };
        Self {
            has_cjk,
            bigrams,
            words,
        }
    }

    /// 是否含 CJK 字符
    pub fn has_cjk(&self) -> bool {
        self.has_cjk
    }
}

/// 用预计算集合计算 Jaccard（与 `compute_jaccard` 逐位一致）。
///
/// 模式选择与原实现相同：**任一**文本含 CJK ⇒ 字符 bigram；否则词集。
pub fn jaccard_with_terms(a: &JaccardTerms, b: &JaccardTerms) -> f32 {
    if a.has_cjk || b.has_cjk {
        if a.bigrams.is_empty() && b.bigrams.is_empty() {
            return 1.0;
        }
        let intersection = a.bigrams.intersection(&b.bigrams).count();
        let union = a.bigrams.union(&b.bigrams).count();
        if union == 0 {
            return 0.0;
        }
        intersection as f32 / union as f32
    } else {
        // 非 CJK 模式下两者都含词集（构造时已保证）
        let (Some(wa), Some(wb)) = (&a.words, &b.words) else {
            return 0.0;
        };
        if wa.is_empty() && wb.is_empty() {
            return 1.0;
        }
        let intersection = wa.intersection(wb).count();
        let union = wa.union(wb).count();
        if union == 0 {
            return 0.0;
        }
        intersection as f32 / union as f32
    }
}

impl SynthesisEngine {
    pub fn new(config: SynthesisConfig) -> Self {
        Self { config }
    }

    /// 计算 Jaccard 词集相似度（与 MemoryStore 中的实现一致）
    pub fn compute_jaccard(&self, a: &str, b: &str) -> f32 {
        jaccard_with_terms(&JaccardTerms::new(a), &JaccardTerms::new(b))
    }

    /// 从记忆快照中查找相似记忆簇（纯计算，不依赖 persistence）
    ///
    /// 三阶段锁解耦：此方法仅做 CPU 聚类计算，可在锁外调用。
    pub fn cluster_from_all(&self, all: &[Memory]) -> Vec<Vec<Memory>> {
        self.cluster_from_all_cancellable(all, None).0
    }

    /// `cluster_from_all` 的**可取消**版本（v0.9.7 新增）。
    ///
    /// 背景（GLOBAL_CODE_REVIEW_REPORT 第五节第 7 项「`spawn_blocking` 超时后应可中断或补偿」）：
    ///   `run_cycle` 用 `timeout(CYCLE_TIMEOUT, ...)` 包裹结晶流程，但 `spawn_blocking`
    ///   提交的任务**无法被 tokio 强杀**——超时后该任务仍会在后台线程跑完 O(n²) 聚类。
    ///   报告原文要求"可中断**或补偿**"，此处实现**协作式取消（补偿路径）**：
    ///   调用方在超时/关闭时置位 `cancel`，计算方在循环内周期性自查后**提前返回**，
    ///   从而把"超时后仍跑满 12.5 万次比较"降为"最多多跑 63 次"。
    ///
    /// 语义保证：`cancel` 为 `None` 时行为与 `cluster_from_all` **逐字节一致**（含返回值与顺序），
    /// 故既有调用方与测试零影响。
    ///
    /// 返回 `(clusters, cancelled)`：`cancelled=true` 表示因取消而提前返回，
    /// 此时 `clusters` 为**不完整结果**，调用方**不应**据此写回数据（须丢弃并保留待重试标记）。
    pub fn cluster_from_all_cancellable(
        &self,
        all: &[Memory],
        cancel: Option<&AtomicBool>,
    ) -> (Vec<Vec<Memory>>, bool) {
        let mut candidates: Vec<&Memory> = all
            .iter()
            .filter(|m| !m.is_expired() && m.memory_type != MemoryType::Synthesis)
            .collect();

        // v0.8.45 性能修复：限制候选数，避免 O(n²) 全对比较导致 CPU 耗尽
        // 根因：全局数据量大（数千条记忆）时，全对 Jaccard 比较耗时数百秒，
        //       且持锁期间导致 lock_busy 长期为 true，阻塞用户访问记忆数据。
        // 修复：仅对重要性最高的前 MAX_CLUSTER_CANDIDATES 条记忆做聚类，
        //       高重要性记忆更可能形成高价值合成，复杂度从 O(N²) 降至 O(K²)。
        const MAX_CLUSTER_CANDIDATES: usize = 500;
        if candidates.len() > MAX_CLUSTER_CANDIDATES {
            candidates.sort_by_key(|b| std::cmp::Reverse(b.importance.value()));
            candidates.truncate(MAX_CLUSTER_CANDIDATES);
        }

        if candidates.len() < self.config.min_cluster {
            return (Vec::new(), false);
        }

        let n = candidates.len();
        let mut parent: Vec<usize> = (0..n).collect();
        let mut rank = vec![0usize; n];

        fn find(parent: &mut [usize], x: usize) -> usize {
            if parent[x] != x {
                parent[x] = find(parent, parent[x]);
            }
            parent[x]
        }

        fn union(parent: &mut [usize], rank: &mut [usize], x: usize, y: usize) {
            let rx = find(parent, x);
            let ry = find(parent, y);
            if rx == ry {
                return;
            }
            if rank[rx] < rank[ry] {
                parent[rx] = ry;
            } else if rank[rx] > rank[ry] {
                parent[ry] = rx;
            } else {
                parent[ry] = rx;
                rank[rx] += 1;
            }
        }

        let mut probes: usize = 0;
        for i in 0..n {
            for j in (i + 1)..n {
                // 协作式取消：每 CANCEL_CHECK_INTERVAL 次比较检查一次标志
                probes += 1;
                if probes % CANCEL_CHECK_INTERVAL == 0 && is_cancelled(cancel) {
                    return (Vec::new(), true);
                }
                let sim = self.compute_jaccard(&candidates[i].content, &candidates[j].content);
                if sim >= self.config.similarity {
                    union(&mut parent, &mut rank, i, j);
                }
            }
        }

        let mut groups: std::collections::HashMap<usize, Vec<usize>> =
            std::collections::HashMap::new();
        for i in 0..n {
            let root = find(&mut parent, i);
            groups.entry(root).or_default().push(i);
        }

        (
            groups
                .into_values()
                .filter(|indices| indices.len() >= self.config.min_cluster)
                .map(|indices| indices.into_iter().map(|i| candidates[i].clone()).collect())
                .collect(),
            false,
        )
    }

    /// 查找相似记忆簇（用于递归合成）
    ///
    /// 使用并查集算法，将所有 Jaccard 相似度 ≥ config.similarity 的记忆
    /// 归入同一簇。返回所有大小 ≥ config.min_cluster 的簇。
    ///
    /// 兼容旧接口：加载全量记忆后委托给纯计算的 cluster_from_all。
    pub fn find_synthesis_clusters<P: Persistence>(
        &self,
        persistence: &P,
    ) -> Result<Vec<Vec<Memory>>, crate::persistence::PersistenceError> {
        let all = persistence.load_all_memories()?;
        Ok(self.cluster_from_all(&all))
    }

    /// 道枢映射: 坤卦·地 (☷) — 厚德载物，合成摘要是记忆凝练的土壤
    /// 构建合成摘要（模板法，不依赖 LLM）
    pub fn build_synthesis_summary(&self, cluster: &[Memory]) -> String {
        let type_counts: std::collections::HashMap<String, usize> = {
            let mut map = std::collections::HashMap::new();
            for m in cluster {
                *map.entry(m.memory_type.as_str().to_string()).or_insert(0) += 1;
            }
            map
        };

        let mut word_freq: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for m in cluster {
            let words: Vec<&str> = m.content.split_whitespace().collect();
            let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for w in words {
                if w.len() >= 3 && seen.insert(w) {
                    *word_freq.entry(w.to_lowercase()).or_insert(0) += 1;
                }
            }
        }
        let mut common_words: Vec<String> = word_freq
            .into_iter()
            .filter(|(_, c)| *c >= 2)
            .map(|(w, _)| w)
            .collect();
        common_words.sort();

        let snippets: Vec<String> = cluster
            .iter()
            .take(3)
            .map(|m| {
                let preview: String = m.content.chars().take(60).collect();
                let ellipsis = if m.content.chars().count() > 60 {
                    "…"
                } else {
                    ""
                };
                format!("- {}", preview.trim()) + ellipsis
            })
            .collect();

        let type_desc: Vec<String> = type_counts
            .iter()
            .map(|(t, c)| format!("{c} 条 {t}"))
            .collect();

        let mut summary = format!("「合成知识」{} 条相关记忆的融合结果。", cluster.len());
        if !type_desc.is_empty() {
            summary.push_str(&format!(" 类型分布：{}。", type_desc.join("，")));
        }
        if !common_words.is_empty() {
            summary.push_str(&format!(" 共同主题：{}。", common_words.join("、")));
        }
        summary.push('\n');
        summary.push_str(&snippets.join("\n"));

        summary
    }

    /// 从簇构建合成记忆（纯计算，不写 persistence）
    ///
    /// 三阶段锁解耦：此方法仅构建 Memory 结构，可在锁外调用。
    pub fn build_synthesis_memory(&self, cluster: &[Memory]) -> Memory {
        let source_ids: Vec<String> = cluster.iter().map(|m| m.id.clone()).collect();

        let cluster_size = cluster.len() as f32;
        let avg_similarity: f32 = {
            let mut total = 0.0f32;
            let mut count = 0usize;
            for i in 0..cluster.len() {
                for j in (i + 1)..cluster.len() {
                    total += self.compute_jaccard(&cluster[i].content, &cluster[j].content);
                    count += 1;
                }
            }
            if count > 0 {
                total / count as f32
            } else {
                0.0
            }
        };
        let confidence = avg_similarity * (cluster_size.log2() / 5.0).min(1.0);

        let summary = self.build_synthesis_summary(cluster);

        // ★2026-11-17：与洛书路径同口径，标签按频次取前 N（见 `top_tags`）。
        // 修前是无界并集，实测单条合成记忆最多带 5512 个标签。
        let members: Vec<&Memory> = cluster.iter().collect();
        let all_tags = top_tags(&members, SYNTHESIS_TAG_LIMIT);

        let max_importance = cluster
            .iter()
            .map(|m| m.importance)
            .max()
            .unwrap_or(Importance::new(7));

        let mut synthesis = Memory::new(
            summary,
            MemoryType::Synthesis,
            cluster.first().and_then(|m| m.project.clone()),
            all_tags,
            max_importance,
            None,
        );
        synthesis.source = Some("recursive_synthesis".into());
        synthesis.source_ids = source_ids;
        synthesis.confidence = Some(confidence);
        synthesis.information_gain = Some(avg_similarity); // Jaccard 合成以平均相似度作为信息增量
        synthesis.resolution = "synthesized".to_string(); // 质疑二：标记为合成记忆
        synthesis
    }

    /// 道枢映射: 震卦·雷 (☳) — 震惊百里，合成簇如雷霆之后的新生
    /// 对单个记忆簇执行递归合成
    pub fn synthesize_cluster<P: Persistence>(
        &self,
        cluster: &[Memory],
        persistence: &P,
    ) -> Result<Memory, crate::persistence::PersistenceError> {
        let synthesis = self.build_synthesis_memory(cluster);
        persistence.save_memory(&synthesis)?;
        Ok(synthesis)
    }

    /// Jaccard 合成纯计算（三阶段锁解耦·Phase 2）
    ///
    /// 接收全量记忆快照，产出 SynthesisPlan（不含持久化）。
    pub fn plan_jaccard(&self, all: &[Memory]) -> SynthesisPlan {
        self.plan_jaccard_cancellable(all, None).0
    }

    /// `plan_jaccard` 的**可取消**版本（v0.9.7 新增，见 `cluster_from_all_cancellable` 的说明）。
    ///
    /// 返回 `(plan, cancelled)`：`cancelled=true` 时 `plan` 为**不完整计划**，
    /// 调用方**不得**写回（否则会把只算了一半的聚类结果落盘）。
    pub fn plan_jaccard_cancellable(
        &self,
        all: &[Memory],
        cancel: Option<&AtomicBool>,
    ) -> (SynthesisPlan, bool) {
        let (clusters, cancelled) = self.cluster_from_all_cancellable(all, cancel);
        if cancelled {
            return (SynthesisPlan::default(), true);
        }
        if clusters.is_empty() {
            return (SynthesisPlan::default(), false);
        }

        let existing_sources: std::collections::HashSet<Vec<String>> = all
            .iter()
            .filter(|m| m.memory_type == MemoryType::Synthesis && !m.source_ids.is_empty())
            .map(|m| {
                let mut ids = m.source_ids.clone();
                ids.sort();
                ids
            })
            .collect();

        let mut plan = SynthesisPlan::default();

        for cluster in &clusters {
            // 簇级取消检查：簇数远小于 O(n²)，此处逐簇检查代价可忽略
            if is_cancelled(cancel) {
                return (SynthesisPlan::default(), true);
            }
            let mut cluster_ids: Vec<String> = cluster.iter().map(|m| m.id.clone()).collect();
            cluster_ids.sort();

            if existing_sources.contains(&cluster_ids) {
                continue;
            }

            let synthesis = self.build_synthesis_memory(cluster);
            plan.graph_edges.push((
                synthesis.id.clone(),
                synthesis.source_ids.clone(),
                synthesis.confidence.unwrap_or(0.5),
            ));
            plan.batch.push(synthesis);
            plan.synthesized += 1;
        }

        (plan, false)
    }

    /// 道枢映射: 震卦·雷 (☳) — 万物出乎震，合成如春雷唤醒新生，信息增益阈值是萌发的门槛
    ///
    /// 尝试执行 Jaccard 递归合成（兼容旧接口，内部委托 plan_jaccard）。
    ///
    /// ## ★保留理由（2026-09-18 审查明确）
    ///
    /// 本方法**无生产调用方**，但**有 4 个单测在用**（见文件末 `tests` 模块），
    /// 它们是 Jaccard 合成路径的**唯一测试载体**。删除会连带删掉这些测试，
    /// 使该路径彻底失去覆盖。
    ///
    /// ⇒ 判定为「**测试专用入口**」而非死代码：保留，但**显式标注**用途，
    ///   避免下次审计又把它当成"零调用点"重复讨论。
    ///   生产路径请走三阶段：`synthesis_snapshot` + `plan_jaccard` +
    ///   `apply_synthesis_plan`（避免计算阶段持锁）。
    ///
    /// 返回本次新生成的合成记忆数量。
    pub fn try_synthesize<P: Persistence>(
        &self,
        persistence: &P,
        graph_store: &mut Option<GraphMemoryStore>,
        dao_metrics: &mut DaoMetrics,
    ) -> Result<usize, crate::persistence::PersistenceError> {
        let all = persistence.load_all_memories()?;
        let plan = self.plan_jaccard(&all);

        for memory in &plan.batch {
            persistence.save_memory(memory)?;
        }
        for (synthesis_id, source_ids, confidence) in &plan.graph_edges {
            if let Some(ref mut graph) = graph_store {
                for source_id in source_ids {
                    let _ = graph.add_edge(
                        synthesis_id,
                        source_id,
                        EdgeType::SynthesizesFrom,
                        *confidence,
                    );
                }
            }
        }
        for _ in 0..plan.synthesized {
            dao_metrics.record_composition();
        }

        Ok(plan.synthesized)
    }

    /// 洛书合成纯计算（三阶段锁解耦·Phase 2）
    ///
    /// 接收全量记忆快照，产出 SynthesisPlan（不含持久化与内存副作用）。
    /// 可在锁外调用，避免 CPU 密集的 recursive_compose 持有全局锁。
    pub fn plan_luoshu(&self, all: &[Memory], information_gain_threshold: f32) -> SynthesisPlan {
        self.plan_luoshu_cancellable(all, information_gain_threshold, None)
            .0
    }

    /// 带**语义二阶聚类**的洛书合成计划。
    ///
    /// ## 为什么需要这一层（实测决定）
    ///
    /// 原 `plan_luoshu` 用 `bagua_index`（仅 8 个值）当聚类键 ⇒ 全库被切成 8 堆。
    /// 本机真实库实测：卦位「依附关联」5809 条、合成记忆的 `source_ids`
    /// 中位数 205 / p90 922 / max 5321，来源跨项目数中位数 13、最大 34。
    /// 那不是「把相关几条收成一条」，而是「把全库一半搅成一坨」。
    ///
    /// 本方法在原卦位分组**之后**，用 768 维语义向量做第二层切分：
    /// 每个卦组按 [`SEMANTIC_CLUSTER_COSINE`] 切成 ≤ [`SEMANTIC_CLUSTER_MAX_SIZE`]
    /// 条的子簇，逐个合成。无向量的成员仍走原路径（不因缺向量而丢数据）。
    ///
    /// ## 参数
    /// - `vectors`：`memory_id → 语义向量`。为空时**完全等价于** `plan_luoshu_cancellable`
    ///   （行为零变更），便于灰度与回滚。
    pub fn plan_luoshu_with_semantics(
        &self,
        all: &[Memory],
        vectors: &SemanticVectorMap,
        information_gain_threshold: f32,
        cancel: Option<&AtomicBool>,
    ) -> (SynthesisPlan, bool) {
        let base_dim = usable_vectors(vectors);
        self.plan_luoshu_inner(
            all,
            information_gain_threshold,
            cancel,
            base_dim.map(|d| (vectors, d)),
        )
    }

    /// `plan_luoshu` 的**可取消**版本（v0.9.7 新增，见 `cluster_from_all_cancellable` 的说明）。
    ///
    /// 取消检查点设于**每个八卦分组**的开头：`recursive_compose` 单组耗时通常为毫秒级，
    /// 组内不设检查点可避免侵入核心算法内部循环；组间检查已足以把
    /// "超时后跑完所有分组"降为"最多多跑一个分组"。
    ///
    /// 分组在原始八卦分组基础上做一次**跨卦相似合并**：把「成员不足 `min_cluster`」
    /// 且与某组质心余弦 ≥ `LUOSHU_NEIGHBOR_MERGE_COSINE` 的小组并回该组，
    /// 以修复硬八卦分类在边界翻转时把近义记忆拆散、导致漏合成的问题。
    ///
    /// 返回 `(plan, cancelled)`：`cancelled=true` 时 `plan` 为**不完整计划**，调用方不得写回。
    pub fn plan_luoshu_cancellable(
        &self,
        all: &[Memory],
        information_gain_threshold: f32,
        cancel: Option<&AtomicBool>,
    ) -> (SynthesisPlan, bool) {
        self.plan_luoshu_inner(all, information_gain_threshold, cancel, None)
    }

    /// 洛书合成的**唯一实现**（`plan_luoshu_cancellable` 与
    /// `plan_luoshu_with_semantics` 都走这里）。
    ///
    /// @param semantics - 可选的 `(语义向量表, 基准维度)`。`None` 时不做第二层切分，
    ///                    行为与引入二层聚类前**逐字一致**。
    fn plan_luoshu_inner(
        &self,
        all: &[Memory],
        information_gain_threshold: f32,
        cancel: Option<&AtomicBool>,
        semantics: Option<(&SemanticVectorMap, usize)>,
    ) -> (SynthesisPlan, bool) {
        let candidates: Vec<&Memory> = all
            .iter()
            .filter(|m| {
                !m.is_expired()
                    && m.memory_type != MemoryType::Synthesis
                    && m.luoshu_vector.is_some()
            })
            .collect();

        if candidates.len() < self.config.min_cluster {
            return (SynthesisPlan::default(), false);
        }

        let mut groups: std::collections::HashMap<u8, Vec<&Memory>> =
            std::collections::HashMap::new();
        for m in &candidates {
            if let Some(idx) = m.bagua_index {
                groups.entry(idx).or_default().push(m);
            }
        }

        // 跨卦相似合并：硬八卦分类会把「内容高度相似」的记忆按 argmax 切到
        // 不同卦位（分类边界翻转），使近义记忆各自不足 min_cluster 而被漏合成。
        // 此处按组质心余弦把「不足 min_cluster」的小组并回最相近的卦组，
        // 只补回被硬分类切开的高相似记忆，达标卦组的既有合成结果不受影响。
        let groups = merge_undersized_bagua_groups(groups, self.config.min_cluster);

        // 去重集合：提前构建，避免循环内重复构建（性能优化 P1-4）
        let existing_sources: std::collections::HashSet<Vec<String>> = all
            .iter()
            .filter(|m| m.memory_type == MemoryType::Synthesis && !m.source_ids.is_empty())
            .map(|m| {
                let mut ids = m.source_ids.clone();
                ids.sort();
                ids
            })
            .collect();

        let mut plan = SynthesisPlan::default();

        for (bagua_idx, group) in &groups {
            // v0.9.7 协作式取消：每个八卦分组开头检查一次（组内 recursive_compose
            // 在内部循环期间不检查取消，因此在外层按分组检查）
            if is_cancelled(cancel) {
                return (SynthesisPlan::default(), true);
            }
            if group.len() < self.config.min_cluster {
                continue;
            }

            // ── 第二层：语义切分（未提供向量时 groups_for_synthesis == [group]） ──
            //
            // 卦位只有 8 个，一个卦组可能有几千条（实测最大 5809）。直接对整组
            // `recursive_compose` 等于「把全库一半搅成一坨」。这里先用语义向量
            // 把它切成 ≤ SEMANTIC_CLUSTER_MAX_SIZE 条的子簇，逐个合成。
            let subclusters: Vec<Vec<&Memory>> = match semantics {
                Some((vectors, dim)) => {
                    let mut parts = split_by_semantics(
                        group,
                        vectors,
                        dim,
                        SEMANTIC_CLUSTER_COSINE,
                        self.config.min_cluster,
                        SEMANTIC_CLUSTER_MAX_SIZE,
                    );
                    // 有向量但没进任何子簇的成员（以及无向量的成员）：
                    // 仍按原卦组合成一次，保证「不因缺向量而丢数据」。
                    let clustered: std::collections::HashSet<&str> =
                        parts.iter().flatten().map(|m| m.id.as_str()).collect();
                    let rest: Vec<&Memory> = group
                        .iter()
                        .copied()
                        .filter(|m| !clustered.contains(m.id.as_str()))
                        .collect();
                    if rest.len() >= self.config.min_cluster {
                        parts.push(rest);
                    }
                    parts
                }
                None => vec![group.clone()],
            };

            for subgroup in &subclusters {
                if subgroup.len() < self.config.min_cluster {
                    continue;
                }
                let group = subgroup;

                let vectors: Vec<LuoShuVector> = group
                    .iter()
                    .filter_map(|m| m.luoshu_vector.map(|v| LuoShuVector { values: v }))
                    .collect();

                if vectors.len() < self.config.min_cluster {
                    continue;
                }

                let result = recursive_compose(&vectors);

                if result.confidence < 0.3 {
                    continue;
                }

                // 质疑二：信息增量阈值检查（防止模式坍塌）
                if result.information_gain < information_gain_threshold {
                    eprintln!(
                    "[LRC·合成·守卫] 阻止八卦类别 {} 的合成：信息增量 {:.4} 低于阈值 {:.4}（疑似空洞抽象）",
                    bagua_idx, result.information_gain, information_gain_threshold
                );
                    continue;
                }

                let source_ids: Vec<String> = group.iter().map(|m| m.id.clone()).collect();

                let mut cluster_ids = source_ids.clone();
                cluster_ids.sort();
                if existing_sources.contains(&cluster_ids) {
                    continue;
                }

                let category = crate::engine::mirror_trapezoid::BAGUA_CATEGORIES
                    .get(*bagua_idx as usize)
                    .copied()
                    .unwrap_or("未知");
                // ★2026-11-17：摘要必须含成员内容（修前只有一句标题，实测 1089 条
                // 合成记忆全是空壳：17~46 字、importance=8、tags 中位 449 个）。
                let summary = build_luoshu_summary(category, group);

                // ★2026-11-17：标签按频次取前 N，不再做无界并集
                // （实测最大 5512 个标签，使按标签过滤退化为全库命中）。
                let all_tags = top_tags(group, SYNTHESIS_TAG_LIMIT);

                let mut synthesis = Memory::new(
                    summary,
                    MemoryType::Synthesis,
                    group.first().and_then(|m| m.project.clone()),
                    all_tags,
                    Importance::new(8),
                    None,
                );
                synthesis.source = Some("luoshu_recursive_compose".into());
                synthesis.source_ids = source_ids.clone();
                synthesis.confidence = Some(result.confidence);
                synthesis.information_gain = Some(result.information_gain);
                synthesis.resolution = "synthesized".to_string();
                synthesis.luoshu_vector = Some(result.vector.values);

                let proj = mirror_project(&result.vector);
                synthesis.bagua_index = Some(proj.best_index as u8);
                synthesis.bagua_category = Some(proj.best_category.to_string());

                plan.graph_edges.push((
                    synthesis.id.clone(),
                    source_ids.clone(),
                    synthesis.confidence.unwrap_or(0.5),
                ));
                plan.journal_entries.push(SynthesisJournalEntry {
                    synthesis_id: synthesis.id.clone(),
                    trigger_source: "luoshu_auto".to_string(),
                    bagua_category: category.to_string(),
                    bagua_index: *bagua_idx,
                    source_ids: cluster_ids.clone(),
                    confidence: result.confidence,
                    member_count: group.len(),
                });
                plan.batch.push(synthesis);
                plan.synthesized += 1;
            } // 内层：子簇循环
        } // 外层：卦组循环

        (plan, false)
    }

    /// 洛书驱动递归合成（M.T.R. RecursiveCompose 增强版）
    ///
    /// 兼容旧接口：内部委托给 plan_luoshu 纯计算 + 写回。
    /// 三阶段解耦后，外部调用者应改用 `MemoryStore::synthesis_snapshot` +
    /// `plan_luoshu` + `apply_synthesis_plan` 以避免计算阶段持锁。
    pub fn luoshu_synthesize<P: Persistence>(
        &self,
        persistence: &P,
        graph_store: &mut Option<GraphMemoryStore>,
        dao_metrics: &mut DaoMetrics,
        synthesis_journal: &SynthesisJournal,
        information_gain_threshold: f32,
    ) -> Result<usize, crate::persistence::PersistenceError> {
        let all = persistence.load_all_memories()?;
        let plan = self.plan_luoshu(&all, information_gain_threshold);

        // 批量写入所有合成记忆（单次序列化 + 单次磁盘写入）
        if !plan.batch.is_empty() {
            persistence.save_memories(&plan.batch)?;
        }
        for (synthesis_id, source_ids, confidence) in &plan.graph_edges {
            if let Some(ref mut graph) = graph_store {
                for sid in source_ids {
                    let _ =
                        graph.add_edge(synthesis_id, sid, EdgeType::SynthesizesFrom, *confidence);
                }
            }
        }
        for entry in &plan.journal_entries {
            synthesis_journal.record_synthesis(
                entry.synthesis_id.clone(),
                &entry.trigger_source,
                &entry.bagua_category,
                entry.bagua_index,
                entry.source_ids.clone(),
                entry.confidence,
                entry.member_count,
            );
        }
        for _ in 0..plan.synthesized {
            dao_metrics.record_composition();
        }

        Ok(plan.synthesized)
    }
}

impl Default for SynthesisEngine {
    fn default() -> Self {
        Self::new(SynthesisConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_types::{Importance, Memory, MemoryType};
    use crate::persistence::json::JsonPersistence;
    use tempfile::TempDir;

    /// P3 回归：`jaccard_with_terms` 必须与旧实现（`HashSet<String>`）逐位一致。
    ///
    /// 旧实现保留为测试内副本，作为**独立对照**——不能只调用 `compute_jaccard`
    /// （它已改为委托新实现，自证无意义）。
    #[test]
    fn test_jaccard_terms_equivalent_to_legacy() {
        fn legacy(a: &str, b: &str) -> f32 {
            let a_lower = a.to_lowercase();
            let b_lower = b.to_lowercase();
            let has_cjk = a_lower
                .chars()
                .any(|c| (c as u32) >= 0x4E00 && (c as u32) <= 0x9FFF)
                || b_lower
                    .chars()
                    .any(|c| (c as u32) >= 0x4E00 && (c as u32) <= 0x9FFF);
            if has_cjk {
                let ba: std::collections::HashSet<String> = a_lower
                    .chars()
                    .collect::<Vec<_>>()
                    .windows(2)
                    .map(|w| format!("{}{}", w[0], w[1]))
                    .collect();
                let bb: std::collections::HashSet<String> = b_lower
                    .chars()
                    .collect::<Vec<_>>()
                    .windows(2)
                    .map(|w| format!("{}{}", w[0], w[1]))
                    .collect();
                if ba.is_empty() && bb.is_empty() {
                    return 1.0;
                }
                let i = ba.intersection(&bb).count();
                let u = ba.union(&bb).count();
                if u == 0 {
                    return 0.0;
                }
                i as f32 / u as f32
            } else {
                let wa: std::collections::HashSet<&str> = a_lower.split_whitespace().collect();
                let wb: std::collections::HashSet<&str> = b_lower.split_whitespace().collect();
                if wa.is_empty() && wb.is_empty() {
                    return 1.0;
                }
                let i = wa.intersection(&wb).count();
                let u = wa.union(&wb).count();
                if u == 0 {
                    return 0.0;
                }
                i as f32 / u as f32
            }
        }

        let cases = [
            ("数据库连接池参数调优", "数据库连接池参数调优与空闲超时"),
            ("数据库连接池参数调优", "前端 React 组件渲染"),
            ("The cat sat on the mat", "the cat sat on a mat"),
            ("The cat sat on the mat", "完全不同的中文内容"),
            ("混合 mixed 文本 text", "混合 mixed 内容 content"),
            ("", ""),
            ("abc", ""),
            ("中文", "english"),
            ("a", "a"),
            ("a", "b"),
        ];
        for (a, b) in cases {
            let expected = legacy(a, b);
            let actual = jaccard_with_terms(&JaccardTerms::new(a), &JaccardTerms::new(b));
            assert_eq!(expected, actual, "a={a:?} b={b:?}");
        }
    }

    /// 创建测试用记忆
    fn make_memory(content: &str, tags: Vec<&str>) -> Memory {
        Memory::new(
            content.to_string(),
            MemoryType::Fact,
            Some("test".to_string()),
            tags.iter().map(|s| s.to_string()).collect(),
            Importance::new(5),
            None,
        )
    }

    /// 创建合成类型测试用记忆
    ///
    /// v0.9.7 核实：移除实验证明该 allow 非冗余（仍报 `never used`）。
    #[allow(dead_code)]
    fn make_synthesis_memory(source_ids: Vec<&str>) -> Memory {
        let mut m = Memory::new(
            "合成测试".to_string(),
            MemoryType::Synthesis,
            Some("test".to_string()),
            vec![],
            Importance::new(7),
            None,
        );
        m.source_ids = source_ids.iter().map(|s| s.to_string()).collect();
        m
    }

    #[test]
    fn test_config_defaults() {
        let config = SynthesisConfig::default();
        assert_eq!(config.min_cluster, 3);
        assert!(config.similarity >= 0.3 && config.similarity <= 0.5);
    }

    #[test]
    fn test_compute_jaccard_identical() {
        let engine = SynthesisEngine::default();
        let sim = engine.compute_jaccard("hello world", "hello world");
        assert!(
            (sim - 1.0).abs() < 0.001,
            "相同文本应返回 1.0，实际: {}",
            sim
        );
    }

    #[test]
    fn test_compute_jaccard_completely_different() {
        let engine = SynthesisEngine::default();
        let sim = engine.compute_jaccard("hello world", "foo bar baz");
        assert!(sim < 0.01, "完全不同的文本应接近 0，实际: {}", sim);
    }

    #[test]
    fn test_compute_jaccard_partial_overlap() {
        let engine = SynthesisEngine::default();
        let sim = engine.compute_jaccard("hello world foo", "hello world bar");
        assert!(
            sim > 0.4 && sim < 0.8,
            "部分重叠应在 0.4-0.8 之间，实际: {}",
            sim
        );
    }

    #[test]
    fn test_compute_jaccard_cjk() {
        let engine = SynthesisEngine::default();
        let sim = engine.compute_jaccard("你好世界", "你好世界");
        assert!(
            (sim - 1.0).abs() < 0.001,
            "相同 CJK 文本应返回 1.0，实际: {}",
            sim
        );

        let sim_diff = engine.compute_jaccard("你好世界", "再见朋友");
        assert!(
            sim_diff < 0.5,
            "不同 CJK 文本相似度应较低，实际: {}",
            sim_diff
        );
    }

    #[test]
    fn test_compute_jaccard_empty() {
        let engine = SynthesisEngine::default();
        let sim = engine.compute_jaccard("", "");
        assert!((sim - 1.0).abs() < 0.001, "两个空字符串应返回 1.0");
    }

    #[test]
    fn test_build_synthesis_summary_single_memory() {
        let engine = SynthesisEngine::default();
        let cluster = vec![make_memory("这是一条测试记忆", vec!["test"])];
        let summary = engine.build_synthesis_summary(&cluster);
        assert!(summary.contains("合成知识"));
        assert!(summary.contains("测试记忆"));
    }

    #[test]
    fn test_build_synthesis_summary_multi_memory() {
        let engine = SynthesisEngine::default();
        let cluster = vec![
            make_memory("项目上线需要准备文档", vec!["deploy"]),
            make_memory("部署文档已完成编写", vec!["deploy"]),
            make_memory("文档需要经过审核", vec!["review"]),
        ];
        let summary = engine.build_synthesis_summary(&cluster);
        assert!(summary.contains("合成知识"));
        assert!(summary.contains("3 条相关记忆"));
        // 共同主题应包含"文档"（出现 3 次）
        assert!(
            summary.contains("文档"),
            "应包含共同主题词，实际: {}",
            summary
        );
    }

    /// ★2026-11-17 回归：洛书合成摘要**必须包含成员内容**。
    ///
    /// ## 这条测试守的是什么
    ///
    /// 修前 `plan_luoshu_cancellable` 的摘要是写死的一句标题
    /// `「洛书合成·X」N 条相关记忆的几何融合结果。`，实测全库 1089 条
    /// 合成记忆**全部**是这个形态、`importance=8` —— 召回时注入零信息。
    ///
    /// 因此断言三条：
    /// 1. 摘要里必须出现成员的实际内容（不只是类别名与计数）
    /// 2. 摘要长度必须显著大于标题句（标题句约 30 字）
    /// 3. 超过 3 条成员时要显式标注未列出条数（不静默丢）
    #[test]
    fn test_luoshu_summary_contains_member_content() {
        let members = [
            make_memory("存储锁从 Mutex 改为 RwLock 以提升读并发", vec!["lrc"]),
            make_memory(
                "默认嵌入模型改为 bge-small-zh-v1.5 省内存",
                vec!["embedder"],
            ),
            make_memory("侧车 3099 端口被占用导致启动失败", vec!["ops"]),
            make_memory(
                "道体状态机每步转移都会写入 memory_state.json",
                vec!["daoti"],
            ),
        ];
        let refs: Vec<&Memory> = members.iter().collect();
        let summary = build_luoshu_summary("变动触发", &refs);

        assert!(
            summary.contains("存储锁"),
            "摘要必须含首条成员内容，实际: {}",
            summary
        );
        assert!(
            summary.contains("RwLock"),
            "摘要必须含成员的关键取值，实际: {}",
            summary
        );
        assert!(
            summary.chars().count() > 60,
            "摘要不能只是标题句（修前 30 字左右），实际 {} 字: {}",
            summary.chars().count(),
            summary
        );
        // 4 条成员 → 列 3 条，标注「另有 1 条」
        assert!(
            summary.contains("另有 1 条"),
            "超出上限的部分必须显式标注，实际: {}",
            summary
        );
        // 旧格式（2026-11-17 前）是单行标题，措辞为「条相关记忆的几何融合结果」；
        // 当前格式必须带成员预览。两者一旦混淆，数据治理会把新产物当旧空壳归档。
        assert!(
            summary.contains("条记忆的融合结果。"),
            "新格式措辞必须与旧格式区分，实际: {}",
            summary
        );
        assert!(
            !summary.contains("条相关记忆的几何融合结果。"),
            "不得再产出旧格式空壳标题，实际: {}",
            summary
        );
        assert!(summary.contains('\n'), "新格式必须带成员预览行: {summary}");
        // 空簇不得 panic
        assert!(build_luoshu_summary("未知", &[]).contains("0 条"));
    }

    /// ★2026-11-17 回归：标签必须**有界**且按频次取。
    ///
    /// 修前是全组标签的无界并集，实测单条合成记忆最多带 **5512** 个标签
    /// （中位 449），使按标签过滤退化为「全库命中」，且把 memories.json 撑大。
    #[test]
    fn test_top_tags_bounded_and_frequency_ordered() {
        // 5 条成员：`common` 出现在全部 5 条，`half` 出现 2 条，其余各 1 条
        let mut members = Vec::new();
        for i in 0..5 {
            let mut tags = vec!["common"];
            if i < 2 {
                tags.push("half");
            }
            // 每条一个独有标签，模拟「一次性标签污染」
            tags.push(match i {
                0 => "only-0",
                1 => "only-1",
                2 => "only-2",
                3 => "only-3",
                _ => "only-4",
            });
            members.push(make_memory(&format!("成员 {} 的内容", i), tags));
        }
        let refs: Vec<&Memory> = members.iter().collect();
        let tags = top_tags(&refs, SYNTHESIS_TAG_LIMIT);

        assert!(
            tags.len() <= SYNTHESIS_TAG_LIMIT,
            "标签数必须有界，实际 {}",
            tags.len()
        );
        assert_eq!(
            tags[0], "common",
            "频次最高的标签必须排第一，实际: {:?}",
            tags
        );
        assert_eq!(tags[1], "half", "频次次高的排第二，实际: {:?}", tags);

        // 上限生效：把上限压到 2 时只留前两名
        let limited = top_tags(&refs, 2);
        assert_eq!(limited.len(), 2, "上限必须真正截断，实际: {:?}", limited);
        assert_eq!(limited, vec!["common".to_string(), "half".to_string()]);
    }

    /// ★2026-11-17：同一成员的重复标签只计一次（标签是集合语义）。
    ///
    /// 否则一条成员里 tag 重复 N 次就会把频次刷到 N，压倒真正的公共标签。
    #[test]
    fn test_top_tags_dedupes_within_member() {
        let members = [
            make_memory("a", vec!["dup", "dup", "dup", "other"]),
            make_memory("b", vec!["other"]),
        ];
        let refs: Vec<&Memory> = members.iter().collect();
        let tags = top_tags(&refs, SYNTHESIS_TAG_LIMIT);
        // `dup` 只应计 1 次、`other` 计 2 次 ⇒ other 排第一
        assert_eq!(tags[0], "other", "频次应按成员去重后统计，实际: {:?}", tags);
    }

    /// ★2026-11-17：二层聚类必须把大卦组切成有界的小簇。
    ///
    /// ## 这条测试守的是什么
    ///
    /// 修前 `plan_luoshu` 用 `bagua_index`（仅 8 个值）分组，实证：
    /// 卦位「依附关联」5809 条、合成记忆 `source_ids` 中位数 205 / max 5321。
    /// 二层聚类把每个大组按语义余弦切成 ≤ `SEMANTIC_CLUSTER_MAX_SIZE` 条。
    #[test]
    fn test_split_by_semantics_bounds_cluster_size() {
        let mut members = Vec::new();
        let mut vectors = SemanticVectorMap::default();
        // 20 条记忆：前 10 条语义相同（向量 e0），后 10 条语义相同（向量 e1）。
        // e0 与 e1 正交 ⇒ 余弦 0，远低于阈值 ⇒ 应切成两个簇。
        for i in 0..20 {
            let mut m = make_memory(&format!("记忆 {}", i), vec!["t"]);
            m.id = format!("m{}", i);
            if i >= 10 {
                m.bagua_index = Some(1);
            }
            members.push(m);
        }
        for i in 0..20 {
            let mut v = vec![0.0f32; 16];
            v[if i < 10 { 0 } else { 1 }] = 1.0;
            vectors.insert(format!("m{}", i), v);
        }
        let refs: Vec<&Memory> = members.iter().collect();
        // 第一步：不设上限，验证语义切分本身正确
        let parts = split_by_semantics(&refs, &vectors, 16, SEMANTIC_CLUSTER_COSINE, 3, 20);
        assert_eq!(
            parts.len(),
            2,
            "正交的两组必须切成 2 簇，实际 {}",
            parts.len()
        );
        assert_eq!(parts[0].len(), 10, "第一簇应含 10 条");
        assert_eq!(parts[1].len(), 10, "第二簇应含 10 条");

        // 第二步：设上限 8，每簇不得超过 8 条
        let parts = split_by_semantics(&refs, &vectors, 16, SEMANTIC_CLUSTER_COSINE, 3, 8);
        assert!(!parts.is_empty(), "设上限后仍应产出簇");
        for p in &parts {
            assert!(
                p.len() <= SEMANTIC_CLUSTER_MAX_SIZE,
                "单簇不得超过 {} 条，实际 {}",
                SEMANTIC_CLUSTER_MAX_SIZE,
                p.len()
            );
        }
    }

    /// ★2026-11-17：无向量的记忆**不得丢失**，且空向量表时行为零变更。
    #[test]
    fn test_plan_luoshu_with_semantics_degrades_to_original() {
        let engine = SynthesisEngine::default();
        let members: Vec<Memory> = (0..5)
            .map(|i| make_memory(&format!("PostgreSQL 数据库配置 {}", i), vec!["db"]))
            .collect();

        // 空向量表 ⇒ 必须与原 `plan_luoshu` 逐项一致
        let (with_empty, _) =
            engine.plan_luoshu_with_semantics(&members, &SemanticVectorMap::default(), 0.01, None);
        let (original, _) = engine.plan_luoshu_cancellable(&members, 0.01, None);
        assert_eq!(
            with_empty.synthesized, original.synthesized,
            "空向量表时必须退化为原行为（synthesized 应相同）"
        );
        for (a, b) in with_empty.batch.iter().zip(original.batch.iter()) {
            assert_eq!(a.content, b.content, "空向量表时摘要必须与原路径逐字一致");
            assert_eq!(a.source_ids.len(), b.source_ids.len());
        }
    }

    /// ★2026-11-17：混合情形（部分有向量、部分没有）不得丢成员。
    ///
    /// 无向量的成员应被并回剩余组继续合成，而不是被静默丢弃 ——
    /// 这是「宁重不漏」在聚类层的体现。
    #[test]
    fn test_split_by_semantics_skips_missing_vectors() {
        let mut members = Vec::new();
        let mut vectors = SemanticVectorMap::default();
        for i in 0..6 {
            let mut m = make_memory(&format!("记忆 {}", i), vec!["t"]);
            m.id = format!("m{}", i);
            members.push(m);
        }
        // 只给前 3 条提供向量
        for i in 0..3 {
            let mut v = vec![0.0f32; 8];
            v[0] = 1.0;
            vectors.insert(format!("m{}", i), v);
        }
        let refs: Vec<&Memory> = members.iter().collect();
        let parts = split_by_semantics(&refs, &vectors, 8, SEMANTIC_CLUSTER_COSINE, 3, 8);
        let covered: usize = parts.iter().map(|p| p.len()).sum();
        assert_eq!(
            covered, 3,
            "只有提供向量的 3 条进入第二层，实际 {}",
            covered
        );
        // 无向量的 3 条不在任何子簇里 ⇒ 调用方会并回剩余组
        let ids: Vec<&str> = parts.iter().flatten().map(|m| m.id.as_str()).collect();
        for i in 3..6 {
            assert!(
                !ids.contains(&format!("m{}", i).as_str()),
                "无向量成员不应进子簇"
            );
        }
    }

    #[test]
    fn test_find_synthesis_clusters_empty() {
        let engine = SynthesisEngine::default();
        let dir = TempDir::new().expect("创建临时目录失败");
        let persistence =
            JsonPersistence::new(dir.path().to_str().unwrap()).expect("创建 JSON 持久化失败");
        let clusters = engine
            .find_synthesis_clusters(&persistence)
            .expect("查找簇失败");
        assert!(clusters.is_empty(), "空记忆库应返回空簇");
    }

    #[test]
    fn test_find_synthesis_clusters_below_min_cluster() {
        let engine = SynthesisEngine::default();
        let dir = TempDir::new().expect("创建临时目录失败");
        let persistence =
            JsonPersistence::new(dir.path().to_str().unwrap()).expect("创建 JSON 持久化失败");

        // 只添加 2 条记忆，低于 min_cluster=3
        persistence
            .save_memory(&make_memory("记忆 A", vec!["test"]))
            .expect("保存记忆 A 失败");
        persistence
            .save_memory(&make_memory("记忆 B", vec!["test"]))
            .expect("保存记忆 B 失败");

        let clusters = engine
            .find_synthesis_clusters(&persistence)
            .expect("查找簇失败");
        assert!(
            clusters.is_empty(),
            "低于最小簇大小时应返回空，实际: {} 簇",
            clusters.len()
        );
    }

    #[test]
    fn test_find_synthesis_clusters_similar() {
        let engine = SynthesisEngine::default();
        let dir = TempDir::new().expect("创建临时目录失败");
        let persistence =
            JsonPersistence::new(dir.path().to_str().unwrap()).expect("创建 JSON 持久化失败");

        // 添加 3 条相似记忆
        persistence
            .save_memory(&make_memory("部署到生产环境", vec!["deploy"]))
            .expect("保存失败");
        persistence
            .save_memory(&make_memory("生产环境部署步骤", vec!["deploy"]))
            .expect("保存失败");
        persistence
            .save_memory(&make_memory("部署到生产的方法", vec!["deploy"]))
            .expect("保存失败");

        let clusters = engine
            .find_synthesis_clusters(&persistence)
            .expect("查找簇失败");
        // 3 条相似记忆应形成至少 1 个簇
        assert!(!clusters.is_empty(), "相似记忆应形成簇");
    }

    #[test]
    fn test_try_synthesize_empty() {
        let engine = SynthesisEngine::default();
        let dir = TempDir::new().expect("创建临时目录失败");
        let persistence =
            JsonPersistence::new(dir.path().to_str().unwrap()).expect("创建 JSON 持久化失败");

        let mut graph_store: Option<GraphMemoryStore> = None;
        let mut dao_metrics = DaoMetrics::default();
        let count = engine
            .try_synthesize(&persistence, &mut graph_store, &mut dao_metrics)
            .expect("合成失败");
        assert_eq!(count, 0, "空记忆库应返回 0 条合成");
    }

    #[test]
    fn test_try_synthesize_with_similar() {
        let engine = SynthesisEngine::default();
        let dir = TempDir::new().expect("创建临时目录失败");
        let persistence =
            JsonPersistence::new(dir.path().to_str().unwrap()).expect("创建 JSON 持久化失败");

        // 添加 3 条相似记忆
        persistence
            .save_memory(&make_memory("Python 性能优化技巧", vec!["python"]))
            .expect("保存失败");
        persistence
            .save_memory(&make_memory("Python 代码优化方法", vec!["python"]))
            .expect("保存失败");
        persistence
            .save_memory(&make_memory("优化 Python 程序性能", vec!["python"]))
            .expect("保存失败");

        let mut graph_store: Option<GraphMemoryStore> = None;
        let mut dao_metrics = DaoMetrics::default();
        let count = engine
            .try_synthesize(&persistence, &mut graph_store, &mut dao_metrics)
            .expect("合成失败");
        // 相似记忆应触发合成
        assert!(count > 0, "相似记忆应触发合成，实际: {} 条", count);

        // 验证合成记忆已保存
        let all = persistence.load_all_memories().expect("加载失败");
        let synthesis_count = all
            .iter()
            .filter(|m| m.memory_type == MemoryType::Synthesis)
            .count();
        assert!(
            synthesis_count > 0,
            "应存在合成记忆，实际: {} 条",
            synthesis_count
        );
    }

    #[test]
    fn test_synthesize_is_idempotent() {
        let engine = SynthesisEngine::default();
        let dir = TempDir::new().expect("创建临时目录失败");
        let persistence =
            JsonPersistence::new(dir.path().to_str().unwrap()).expect("创建 JSON 持久化失败");

        // 添加 3 条相似记忆
        persistence
            .save_memory(&make_memory("Rust 所有权规则", vec!["rust"]))
            .expect("保存失败");
        persistence
            .save_memory(&make_memory("Rust 所有权和借用", vec!["rust"]))
            .expect("保存失败");
        persistence
            .save_memory(&make_memory("理解 Rust 所有权", vec!["rust"]))
            .expect("保存失败");

        let mut graph_store: Option<GraphMemoryStore> = None;
        let mut dao_metrics = DaoMetrics::default();

        // 第一次合成
        let count1 = engine
            .try_synthesize(&persistence, &mut graph_store, &mut dao_metrics)
            .expect("第一次合成失败");

        // 第二次合成 — 应不再产生新合成记忆（幂等）
        let count2 = engine
            .try_synthesize(&persistence, &mut graph_store, &mut dao_metrics)
            .expect("第二次合成失败");

        assert!(count1 > 0, "第一次应产生合成记忆");
        assert_eq!(
            count2, 0,
            "第二次合成应为幂等（无新簇），实际: {} 条",
            count2
        );
    }
}
