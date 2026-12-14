//! ============================================================
//! 许可证: Apache 2.0
//! 本文件实现记忆数据迁移与合并工具，属于公开层 (Layer 1)。
//! ============================================================
//!
//! v0.8.0 "归一" 专项：记忆数据迁移工具
//!
//! 功能：
//!   1. 扫描已知老路径（项目指纹目录、老版本路径）
//!   2. 按 memory.id 去重合并到 global 目录
//!   3. 原文件重命名 .bak，不删除
//!   4. 生成迁移报告
//!
//! 设计原则：
//!   - 按 JSON 层面操作，兼容老版本格式差异
//!   - 按 id 去重，保留最新 updated_at 的版本
//!   - 原文件保留 .bak 备份，确保数据安全
//!   - 龙老版本（G:\loong\data\memory\）格式不兼容，跳过

// v0.9.7（GLOBAL_CODE_REVIEW_REPORT P1-6）：迁移读取路径错误由 String 收敛为
// 带域分类的 LrcError（io / parse），失败原因可从 `kind` 判别。
use crate::errors::{LrcError, LrcResult};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 迁移源描述
#[derive(Debug, Clone)]
pub struct MigrationSource {
    /// 数据源路径（memories.json 所在目录）
    pub data_dir: PathBuf,
    /// 源类型描述
    pub source_type: String,
    /// 是否为 global 目录（global 不迁移，仅作为合并目标）
    pub is_global: bool,
}

/// 迁移结果报告
#[derive(Debug, Clone, serde::Serialize)]
pub struct MigrationReport {
    /// 扫描到的数据源数量
    pub sources_scanned: usize,
    /// 各源详情
    pub sources: Vec<SourceReport>,
    /// 合并前 global 记忆数
    pub global_before: usize,
    /// 合并后 global 记忆数
    pub global_after: usize,
    /// 新增记忆数（去重后）
    pub memories_added: usize,
    /// 跳过的重复记忆数
    pub duplicates_skipped: usize,
    /// 备份的文件数
    pub files_backed_up: usize,
    /// 是否成功
    pub success: bool,
    /// 错误信息（如有）
    pub error: Option<String>,
}

/// 单个数据源的迁移报告
#[derive(Debug, Clone, serde::Serialize)]
pub struct SourceReport {
    /// 数据目录路径
    pub data_dir: String,
    /// 源类型
    pub source_type: String,
    /// 该源的記憶数
    pub memory_count: usize,
    /// 该源新增的记忆数（去重后）
    pub added: usize,
    /// 该源重复的记忆数
    pub duplicates: usize,
    /// 是否已备份
    pub backed_up: bool,
    /// 处理状态
    pub status: String,
}

/// 扫描已知老路径，返回所有可能含记忆数据的目录
///
/// 扫描路径：
/// 1. ~/.loong-recall/projects/*/data/（项目指纹目录）
/// 2. G:\data\code-memory\（老版本路径）
/// 3. ~/.loong-recall/global/data/（global 目录，仅作为合并目标）
pub fn scan_legacy_sources() -> Vec<MigrationSource> {
    scan_legacy_sources_in(&home_dir_or_dot())
}

/// home 解析（`None` 时退当前目录，保持既有行为）
fn home_dir_or_dot() -> PathBuf {
    dirs_next::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// [`scan_legacy_sources`] 的**可注入家目录内核**（v0.9.11 / G7 / CR-45）。
///
/// 原实现把 `dirs_next::home_dir()` 写死在函数体内 ⇒ 一测就会去扫**真实**家目录，
/// 这条"迁移源发现"逻辑因此长期 0 覆盖。params 化后测试只指向临时目录。
fn scan_legacy_sources_in(home: &Path) -> Vec<MigrationSource> {
    let mut sources = Vec::new();
    let home = home.to_path_buf();

    // 1. 扫描项目指纹目录
    let projects_dir = home.join(".loong-recall").join("projects");
    if projects_dir.exists() {
        if let Ok(entries) = std::fs::read_dir(&projects_dir) {
            for entry in entries.flatten() {
                let fingerprint_dir = entry.path();
                let data_dir = fingerprint_dir.join("data");
                let memory_file = data_dir.join("memories.json");
                if memory_file.exists() {
                    sources.push(MigrationSource {
                        data_dir: data_dir.clone(),
                        source_type: format!(
                            "项目指纹({})",
                            fingerprint_dir
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default()
                        ),
                        is_global: false,
                    });
                }
            }
        }
    }

    // 2. 扫描老版本路径 G:\data\code-memory\
    let legacy_path = PathBuf::from(r"G:\data\code-memory");
    if legacy_path.join("memories.json").exists() {
        sources.push(MigrationSource {
            data_dir: legacy_path,
            source_type: "老版本路径(G:\\data\\code-memory)".to_string(),
            is_global: false,
        });
    }

    // 3. global 目录（仅作为合并目标，不迁移）
    let global_dir = home.join(".loong-recall").join("global").join("data");
    if global_dir.join("memories.json").exists() {
        sources.push(MigrationSource {
            data_dir: global_dir,
            source_type: "全局目录(global)".to_string(),
            is_global: true,
        });
    }

    sources
}

/// 从数据目录读取记忆列表（JSON 层面，兼容老版本格式）。
///
/// **必须合并追加日志**：迁移前若只读 `memories.json`，日志中尚未压实的新记忆
/// 会被静默丢弃；迁移完成后这些记忆只剩在旧目录的日志里，等于从活动库消失。
fn read_memories(data_dir: &Path) -> LrcResult<Vec<serde_json::Value>> {
    crate::persistence::json::load_memories_json_with_journal(data_dir)
        .map_err(|e| LrcError::parse(format!("读取 {} 的记忆数据失败: {e}", data_dir.display())))
}

/// 获取记忆的 id 和 updated_at（用于去重）
fn get_id_and_updated(mem: &serde_json::Value) -> (String, String) {
    let id = mem
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let updated = mem
        .get("updated_at")
        .and_then(|v| v.as_str())
        .or_else(|| mem.get("created_at").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    (id, updated)
}

/// 执行迁移与合并
///
/// 流程：
/// 1. 扫描所有数据源
/// 2. 读取 global 目录现有记忆作为基准
/// 3. 逐个读取其他源，按 id 去重合并
/// 4. 写入 global 目录
/// 5. 非 global 源文件重命名 .bak
pub fn execute_migration() -> MigrationReport {
    let report = execute_migration_in(&home_dir_or_dot());
    // 数据操作日志只在**真实**入口记录：`execute_migration_in` 会被测试以临时家目录调用，
    // 不应把测试运行写进用户的 `~/.loong-recall/data_operations.log`。
    if report.success {
        let details = format!(
            "扫描 {} 处源，合并 {} 条记忆至 global（新增 {}，备份 {} 文件）",
            report.sources_scanned,
            report.global_after,
            report.memories_added,
            report.files_backed_up
        );
        crate::data_log::log_operation(crate::data_log::OperationType::Migrate, &details);
    }
    report
}

/// [`execute_migration`] 的**可注入家目录内核**（v0.9.11 / G7 / CR-45）。
///
/// 迁移会**写** `global/data/memories.json` 并给迁移源打 `.json.bak` ——
/// 若不可注入，测试就会写真实的记忆库与备份，故必须先拆出本函数。
fn execute_migration_in(home: &Path) -> MigrationReport {
    let home = home.to_path_buf();
    let mut report = MigrationReport {
        sources_scanned: 0,
        sources: Vec::new(),
        global_before: 0,
        global_after: 0,
        memories_added: 0,
        duplicates_skipped: 0,
        files_backed_up: 0,
        success: false,
        error: None,
    };

    let sources = scan_legacy_sources_in(&home);
    report.sources_scanned = sources.len();

    // global 目录：既是合并基准的来源之一，也是最终写入目标。
    let global_dir = home.join(".loong-recall").join("global").join("data");
    if let Err(e) = std::fs::create_dir_all(&global_dir) {
        report.error = Some(format!("创建 global 目录失败: {}", e));
        return report;
    }
    // 整库重写 + 作废日志与增量追加共用同一把跨进程写锁（读取合并基准之前就要持有，
    // 否则"读基准 → 写基文件 → 作废日志"之间并发追加的记忆会被静默丢弃）。
    let _write_guard = match crate::persistence::json::acquire_write_guard_in(&global_dir) {
        Ok(guard) => guard,
        Err(e) => {
            report.error = Some(format!("获取 global 写入互斥失败: {}", e));
            return report;
        }
    };

    // 按 id 去重的记忆池：id -> (记忆, 来源, updated_at)
    let mut memory_pool: HashMap<String, (serde_json::Value, String, String)> = HashMap::new();

    // 逐个处理数据源
    for source in &sources {
        match read_memories(&source.data_dir) {
            Ok(memories) => {
                let count = memories.len();
                let mut added = 0usize;
                let mut duplicates = 0usize;

                for mem in &memories {
                    let (id, updated) = get_id_and_updated(mem);
                    if id.is_empty() {
                        // 无 id 的记忆直接保留
                        let fake_id = format!("no-id-{}", uuid::Uuid::new_v4());
                        memory_pool.insert(
                            fake_id,
                            (mem.clone(), source.source_type.clone(), updated.clone()),
                        );
                        added += 1;
                        continue;
                    }
                    match memory_pool.get(&id) {
                        Some(existing) => {
                            // 比较 updated_at，保留最新的
                            if updated > existing.2 {
                                memory_pool
                                    .insert(id, (mem.clone(), source.source_type.clone(), updated));
                            }
                            duplicates += 1;
                        }
                        None => {
                            memory_pool
                                .insert(id, (mem.clone(), source.source_type.clone(), updated));
                            added += 1;
                        }
                    }
                }

                if source.is_global {
                    report.global_before = count;
                }

                // v0.9.11（G7 / CR-45）：**新增测试当场抓到的真实缺陷** ——
                // `duplicates_skipped` 此前只在初始化时置 0、**从未被赋值**，
                // 于是对外 `/v1/migrate` 响应里"跳过多少重复"永远是 0（误导调用方以为没去重）。
                report.duplicates_skipped += duplicates;

                report.sources.push(SourceReport {
                    data_dir: source.data_dir.to_string_lossy().to_string(),
                    source_type: source.source_type.clone(),
                    memory_count: count,
                    added,
                    duplicates,
                    backed_up: false,
                    status: "已读取".to_string(),
                });
            }
            Err(e) => {
                report.sources.push(SourceReport {
                    data_dir: source.data_dir.to_string_lossy().to_string(),
                    source_type: source.source_type.clone(),
                    memory_count: 0,
                    added: 0,
                    duplicates: 0,
                    backed_up: false,
                    status: format!("读取失败: {}", e),
                });
                return report;
            }
        }
    }

    // 合并后的记忆列表（按 created_at 排序）
    let mut merged: Vec<serde_json::Value> = memory_pool.into_values().map(|(m, _, _)| m).collect();
    merged.sort_by(|a, b| {
        let a_time = a.get("created_at").and_then(|v| v.as_str()).unwrap_or("");
        let b_time = b.get("created_at").and_then(|v| v.as_str()).unwrap_or("");
        a_time.cmp(b_time)
    });

    report.global_after = merged.len();
    report.memories_added = report.global_after.saturating_sub(report.global_before);

    // 预检迁移源备份目标，避免写入 global 后才发现无法完成迁移。
    for source in &sources {
        if !source.is_global {
            let memory_file = source.data_dir.join("memories.json");
            let bak_file = memory_file.with_extension("json.bak");
            if memory_file.exists() && bak_file.exists() {
                report.error = Some(format!("迁移源备份目标已存在: {}", bak_file.display()));
                return report;
            }
        }
    }

    // 写入 global 目录（目录与写互斥已在扫描后取得）
    let global_file = global_dir.join("memories.json");
    let merged_json = match serde_json::to_string_pretty(&merged) {
        Ok(s) => s,
        Err(e) => {
            report.error = Some(format!("序列化合并记忆失败: {}", e));
            return report;
        }
    };
    if let Err(e) = crate::atomic_file::write_atomic(&global_file, merged_json.as_bytes()) {
        report.error = Some(format!("写入 global memories.json 失败: {}", e));
        return report;
    }
    // 基文件已整库重写 ⇒ 作废旧日志，避免启动重放把迁移结果覆盖回旧状态。
    crate::persistence::json::invalidate_journal_after_rewrite(&global_dir);

    // 非 global 源文件重命名 .bak；备份失败明确阻断迁移成功。
    for source in &sources {
        if source.is_global {
            continue;
        }
        let memory_file = source.data_dir.join("memories.json");
        if !memory_file.exists() {
            continue;
        }
        let bak_file = memory_file.with_extension("json.bak");
        match std::fs::rename(&memory_file, &bak_file) {
            Ok(()) => {
                report.files_backed_up += 1;
                // 日志同样必须退休：`read_memories` 已把日志内容并入 global，
                // 若把它留在源目录，基文件被改名后下次启动会单独重放日志，
                // 让已迁移的记忆在项目库"复活"（global + 项目各一份）。
                let source_journal = source.data_dir.join("memories.journal.jsonl");
                if source_journal.exists() {
                    let journal_bak = source_journal.with_extension("jsonl.bak");
                    if let Err(e) = std::fs::rename(&source_journal, &journal_bak) {
                        // 改名失败 ⇒ 至少作废，绝不留给启动重放
                        crate::persistence::json::invalidate_journal_after_rewrite(
                            &source.data_dir,
                        );
                        report.error = Some(format!("备份迁移源日志失败: {}", e));
                        for s in &mut report.sources {
                            if s.data_dir == source.data_dir.to_string_lossy() {
                                s.status = format!("日志备份失败: {}", e);
                            }
                        }
                        return report;
                    }
                }
                // 更新对应 source 的 backed_up 状态
                for s in &mut report.sources {
                    if s.data_dir == source.data_dir.to_string_lossy() {
                        s.backed_up = true;
                        s.status = "已备份(.bak)".to_string();
                    }
                }
            }
            Err(e) => {
                report.error = Some(format!("备份迁移源失败: {}", e));
                for s in &mut report.sources {
                    if s.data_dir == source.data_dir.to_string_lossy() {
                        s.status = format!("备份失败: {}", e);
                    }
                }
                return report;
            }
        }
    }

    // 清理空项目目录（只有 .lrc.lock，无 memories.json）
    let projects_dir = home.join(".loong-recall").join("projects");
    if projects_dir.exists() {
        if let Ok(entries) = std::fs::read_dir(&projects_dir) {
            for entry in entries.flatten() {
                let fp_dir = entry.path();
                let data_dir = fp_dir.join("data");
                let mem_file = data_dir.join("memories.json");
                let bak_file = data_dir.join("memories.json.bak");
                // 既无 memories.json 也无 .bak 时，只有"除锁文件外再无其他内容"
                // 才是可删的空项目目录。修前只检查锁文件存在就 remove_dir_all，
                // 会连带删除 chunks.json、meta.json（自定义项目名）与 lifecycle.json。
                if !mem_file.exists() && !bak_file.exists() {
                    // 读取失败（条目不可读）按"非空"处理，绝不当作可删空目录。
                    let only_runtime_locks = std::fs::read_dir(&data_dir)
                        .map(|mut entries| {
                            entries.all(|entry| match entry {
                                Ok(entry) => {
                                    let name = entry.file_name();
                                    let name = name.to_string_lossy();
                                    name == ".lrc.lock"
                                        || name == ".lrc.lock.guard"
                                        || name == ".lrc-dev.lock"
                                        || name.ends_with(".tmp")
                                }
                                Err(_) => false,
                            })
                        })
                        .unwrap_or(false);
                    if only_runtime_locks {
                        // 只删 data/ 层，再尝试删除**已空**的 fp_dir（非递归）。
                        // 直接 `remove_dir_all(&fp_dir)` 会连带删掉与 data/ 平级的
                        // `meta.json`（自定义项目名）——"空"的判定只看过 data/，
                        // 无权处置父层内容。
                        let _ = std::fs::remove_dir_all(&data_dir);
                        let _ = std::fs::remove_dir(&fp_dir);
                    }
                }
            }
        }
    }

    report.success = report.error.is_none();
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_id_and_updated() {
        let mem = serde_json::json!({
            "id": "test-001",
            "updated_at": "2026-07-29T10:00:00Z",
            "content": "测试"
        });
        let (id, updated) = get_id_and_updated(&mem);
        assert_eq!(id, "test-001");
        assert_eq!(updated, "2026-07-29T10:00:00Z");
    }

    #[test]
    fn test_get_id_fallback_to_created_at() {
        // 无 updated_at 时回退到 created_at
        let mem = serde_json::json!({
            "id": "test-002",
            "created_at": "2026-07-28T00:00:00Z"
        });
        let (id, updated) = get_id_and_updated(&mem);
        assert_eq!(id, "test-002");
        assert_eq!(updated, "2026-07-28T00:00:00Z");
    }

    #[test]
    fn test_get_id_empty() {
        let mem = serde_json::json!({"content": "无 id"});
        let (id, _) = get_id_and_updated(&mem);
        assert_eq!(id, "");
    }

    #[test]
    fn test_read_memories_array_format() {
        // 标准数组格式
        let dir = std::env::temp_dir().join("lrc_migration_test_array");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("memories.json"),
            r#"[{"id":"a","content":"A"},{"id":"b","content":"B"}]"#,
        )
        .unwrap();
        let memories = read_memories(&dir).unwrap();
        assert_eq!(memories.len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_read_memories_single_object_format() {
        // 龙老版本单对象格式
        let dir = std::env::temp_dir().join("lrc_migration_test_single");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("memories.json"),
            r#"{"id":"a","content":"A","long_term":true}"#,
        )
        .unwrap();
        let memories = read_memories(&dir).unwrap();
        assert_eq!(memories.len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_read_memories_nonexistent() {
        let dir = std::env::temp_dir().join("lrc_migration_test_nonexist");
        let memories = read_memories(&dir).unwrap();
        assert_eq!(memories.len(), 0);
    }

    // ════ v0.9.11（G7 / CR-45）：迁移的**端到端**用例（此前 `scan_legacy_sources` /
    // `execute_migration` 因把家目录写死而 0 覆盖）════

    /// 在家目录下造一个"项目指纹数据源"
    fn write_project_source(home: &Path, fingerprint: &str, json: &str) -> std::path::PathBuf {
        let data = home
            .join(".loong-recall")
            .join("projects")
            .join(fingerprint)
            .join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("memories.json"), json).unwrap();
        data
    }

    /// 扫描必须认出「项目指纹数据源」与「global 目录」，且 global 被标记为合并目标
    #[test]
    fn scan_legacy_sources_in_finds_project_and_global() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let data = write_project_source(home, "fp-abc", r#"[{"id":"a"}]"#);
        let global_data = home.join(".loong-recall").join("global").join("data");
        std::fs::create_dir_all(&global_data).unwrap();
        std::fs::write(global_data.join("memories.json"), r#"[{"id":"g"}]"#).unwrap();

        let sources = scan_legacy_sources_in(home);
        assert!(
            sources.iter().any(|s| s.data_dir == data && !s.is_global),
            "必须认出项目指纹数据源：{sources:?}"
        );
        assert!(
            sources
                .iter()
                .any(|s| s.data_dir == global_data && s.is_global),
            "global 目录必须被标记为合并目标（is_global=true）：{sources:?}"
        );
    }

    /// 空家目录 ⇒ 不得凭空造出数据源
    #[test]
    fn scan_legacy_sources_in_returns_empty_for_empty_home() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sources = scan_legacy_sources_in(tmp.path());
        // 机器上可能真的存在 G:\data\code-memory（硬编码的老路径），
        // 故只断言"不会凭空造出项目指纹/global 源"。
        assert!(
            !sources.iter().any(|s| s.is_global),
            "无 global/data/memories.json 时不得报告 global 源"
        );
        assert!(
            !sources.iter().any(|s| s.source_type.contains("项目指纹")),
            "无项目目录时不得报告项目指纹源：{sources:?}"
        );
    }

    /// 迁移必须：合并 legacy ∪ global、按 id 去重、legacy 源改名 `.json.bak`
    #[test]
    fn execute_migration_in_merges_dedups_and_backs_up_legacy() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let legacy = write_project_source(
            home,
            "fp-legacy",
            r#"[{"id":"a","content":"A","updated_at":"2026-01-01T00:00:00Z"},
                {"id":"b","content":"B","updated_at":"2026-01-02T00:00:00Z"}]"#,
        );
        let global_data = home.join(".loong-recall").join("global").join("data");
        std::fs::create_dir_all(&global_data).unwrap();
        // global 里已有一条**同 id** 的记忆 ⇒ 必须去重，不得变成 3 条
        std::fs::write(
            global_data.join("memories.json"),
            r#"[{"id":"a","content":"A-global","updated_at":"2026-01-03T00:00:00Z"}]"#,
        )
        .unwrap();

        let report = execute_migration_in(home);
        assert!(report.success, "迁移应成功：{:?}", report.error);
        assert_eq!(report.global_before, 1, "应识别出 global 原有 1 条");
        assert_eq!(report.global_after, 2, "合并去重后应为 2 条（a + b）");
        assert_eq!(report.duplicates_skipped, 1, "同 id 的 1 条应被记为重复");

        let merged: Vec<serde_json::Value> = serde_json::from_str(
            &std::fs::read_to_string(global_data.join("memories.json")).unwrap(),
        )
        .unwrap();
        let mut ids: Vec<String> = merged
            .iter()
            .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(str::to_string))
            .collect();
        ids.sort();
        assert_eq!(ids, vec!["a".to_string(), "b".to_string()]);

        assert!(
            !legacy.join("memories.json").exists(),
            "迁移后 legacy 源应被改名（避免下次迁移重复计入）"
        );
        assert!(
            legacy.join("memories.json.bak").exists(),
            "legacy 源必须留有 .json.bak 备份（可回滚）"
        );
    }

    /// 迁移源已有 `.json.bak` ⇒ **预检拒绝**（防止覆盖上一次迁移的备份）
    #[test]
    fn execute_migration_in_refuses_when_backup_target_already_exists() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let legacy = write_project_source(home, "fp-dup", r#"[{"id":"a"}]"#);
        std::fs::write(legacy.join("memories.json.bak"), r#"[{"id":"old"}]"#).unwrap();

        let report = execute_migration_in(home);
        assert!(!report.success, "备份目标已存在时必须拒绝迁移");
        assert!(
            report
                .error
                .as_deref()
                .unwrap_or("")
                .contains("备份目标已存在"),
            "应指明原因，实际 {:?}",
            report.error
        );
        assert!(
            legacy.join("memories.json").exists(),
            "拒绝之后 legacy 源必须原封不动"
        );
    }

    /// ★ 2026-12-15（独立复核 P1）：清理空项目目录只能删 `data/` 层，
    /// 不得连带删除与 `data/` 平级的 `meta.json`（自定义项目名）。
    #[test]
    fn execute_migration_in_keeps_project_meta_json() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let fp_dir = home.join(".loong-recall").join("projects").join("fp-empty");
        let data_dir = fp_dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(data_dir.join(".lrc.lock"), "123").unwrap();
        std::fs::write(fp_dir.join("meta.json"), r#"{"name":"我的项目"}"#).unwrap();

        let report = execute_migration_in(home);
        assert!(report.success, "迁移应成功：{:?}", report.error);
        assert!(!data_dir.exists(), "只有运行时锁的 data/ 应被清理");
        assert!(
            fp_dir.join("meta.json").exists(),
            "平级的 meta.json 不得被连带删除"
        );
    }

    /// ★ 2026-12-15（独立复核 P1）：源日志已并入 global 后必须随基文件一起退休，
    /// 否则基文件被改名后下次启动单独重放日志，记忆会在项目库"复活"（重复）。
    #[test]
    fn execute_migration_in_retires_source_journal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let legacy = write_project_source(home, "fp-journal", r#"[{"id":"a","content":"A"}]"#);
        std::fs::write(
            legacy.join("memories.journal.jsonl"),
            "{\"id\":\"b\",\"content\":\"B\",\"memory_type\":\"fact\",\"importance\":5,\
             \"created_at\":\"2026-01-01T00:00:00Z\",\"updated_at\":\"2026-01-02T00:00:00Z\",\
             \"last_accessed\":\"2026-01-02T00:00:00Z\"}\n",
        )
        .unwrap();

        let report = execute_migration_in(home);
        assert!(report.success, "迁移应成功：{:?}", report.error);
        assert!(
            !legacy.join("memories.journal.jsonl").exists(),
            "源日志必须退休，不得留在原目录"
        );
        assert!(
            legacy.join("memories.journal.jsonl.bak").exists(),
            "源日志应改名保留 .bak 备份"
        );
        let global = std::fs::read_to_string(
            home.join(".loong-recall")
                .join("global")
                .join("data")
                .join("memories.json"),
        )
        .unwrap();
        assert!(global.contains("\"b\""), "日志中的增量也必须迁入 global");
    }
}
