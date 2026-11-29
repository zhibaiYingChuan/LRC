// ============================================================
// 许可证: Apache 2.0
// 本文件实现 PostgreSQL 持久化后端，属于公开层 (Layer 1)。
// ============================================================
//
// PostgreSQL 持久化后端
//
// PostgreSQL 持久化后端：
//   存储原始对话日志、时间戳、会话 ID 等，
//   支持审计、回溯原始证据。
//
// 使用 `sqlx` 进行异步 PostgreSQL 连接。
// 需要 `postgres` feature flag + 运行中的 PostgreSQL 服务。

use crate::chunker::CodeChunk;
// v0.9.7（GLOBAL_CODE_REVIEW_REPORT P1-6）：环境变量配置缺失错误由不可判别的
// `String` 收敛为带域分类的 [`crate::errors::LrcError`]（config）。
// `Display` 仅输出 message，故调用方/log 文案**零漂移**。
use crate::errors::{LrcError, LrcResult};
use crate::memory_types::{Importance, Memory, MemoryType, PrivacyLevel};
use crate::persistence::{AssocFrequency, Persistence, PersistenceError};
// v0.9.8：状态持久化需要 MemoryState（此前本后端未实现该组方法）
use crate::memory_state_machine::MemoryState;
use chrono::{DateTime, Utc};

/// PostgreSQL 持久化配置
#[derive(Debug, Clone)]
pub struct PostgresConfig {
    /// 数据库连接 URL
    /// 格式: postgres://user:password@host:port/database
    pub database_url: String,
    /// 连接池最大连接数
    pub max_connections: u32,
    /// 表名前缀（默认 "lrc_"）
    pub table_prefix: String,
    /// 是否在启动时自动创建表
    pub auto_migrate: bool,
}

impl Default for PostgresConfig {
    fn default() -> Self {
        Self {
            database_url: String::new(),
            max_connections: 5,
            table_prefix: "lrc_".to_string(),
            auto_migrate: true,
        }
    }
}

impl PostgresConfig {
    /// 从环境变量创建配置
    ///
    /// 环境变量：
    /// - `DATABASE_URL` 或 `LRC_PG_URL`：数据库连接 URL
    pub fn from_env() -> LrcResult<Self> {
        let database_url = std::env::var("LRC_PG_URL")
            .or_else(|_| std::env::var("DATABASE_URL"))
            .map_err(|_| {
                LrcError::config("未设置数据库 URL，请设置 LRC_PG_URL 或 DATABASE_URL 环境变量")
            })?;
        Ok(Self {
            database_url,
            ..Default::default()
        })
    }
}

/// PostgreSQL 持久化后端
///
/// 实现 `Persistence` trait，使用 PostgreSQL 存储记忆和代码片段。
///
/// 表结构：
/// ```sql
/// CREATE TABLE lrc_memories (
///     id TEXT PRIMARY KEY,
///     content TEXT NOT NULL,
///     memory_type TEXT NOT NULL,
///     project TEXT,
///     tags JSONB DEFAULT '[]',
///     importance INTEGER DEFAULT 5,
///     version INTEGER DEFAULT 1,
///     created_at TIMESTAMPTZ NOT NULL,
///     last_accessed TIMESTAMPTZ NOT NULL,
///     ttl_days INTEGER,
///     expires_at TIMESTAMPTZ,
///     luoshu_vector JSONB,
///     bagua_index SMALLINT,
///     bagua_category TEXT,
///     topological_depth REAL DEFAULT 0.5,
///     privacy_level TEXT DEFAULT 'user',
///     session_id TEXT,
///     user_id TEXT,
///     source TEXT,
///     source_ids JSONB DEFAULT '[]',
///     correction_history JSONB DEFAULT '[]',
///     metadata JSONB DEFAULT '{}'
/// );
/// ```
#[cfg(feature = "postgres")]
pub struct PostgresPersistence {
    pool: sqlx::PgPool,
    table_prefix: String,
}

#[cfg(feature = "postgres")]
impl PostgresPersistence {
    /// 创建新的 PostgreSQL 持久化后端
    pub async fn new(config: PostgresConfig) -> Result<Self, PersistenceError> {
        // v0.5.4 修复：table_prefix 白名单校验，防止 SQL 注入
        // 仅允许 ASCII 字母、数字和下划线，长度 1-30 字符
        // v0.7.1 P3-1 加固：is_alphanumeric() → is_ascii_alphanumeric()，拒绝 Unicode 字母
        if config.table_prefix.is_empty() || config.table_prefix.len() > 30 {
            return Err(PersistenceError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "table_prefix 长度必须在 1-30 之间，当前值: '{}'",
                    config.table_prefix
                ),
            )));
        }
        if !config
            .table_prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(PersistenceError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "table_prefix 仅允许字母、数字和下划线，当前值: '{}'",
                    config.table_prefix
                ),
            )));
        }

        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(config.max_connections)
            .connect(&config.database_url)
            .await
            .map_err(|e| {
                PersistenceError::Io(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    format!("PostgreSQL 连接失败: {}", e),
                ))
            })?;

        let this = Self {
            pool,
            table_prefix: config.table_prefix,
        };

        if config.auto_migrate {
            this.migrate().await?;
        }

        Ok(this)
    }

    /// 自动创建表（幂等操作）
    async fn migrate(&self) -> Result<(), PersistenceError> {
        // v0.9.11（G2）：DDL 改由**单一真源** `persistence::fields` 派生。
        // 手写列清单曾导致 `information_gain` / `resolution` / `daoti_preview_*`
        // 这 5 个字段**从未建列**（CR-08），且 `source_ids` / `version_history`
        // 的默认值被 `format!` 误渲染成 `'{}'`（空**对象**，而实际承载数组）。
        let memories_table =
            crate::persistence::fields::create_table_sql(&format!("{}memories", self.table_prefix));

        // v0.9.11（G2）：`CREATE TABLE IF NOT EXISTS` **不会给已存在的表补列**
        // ⇒ 必须逐列 `ADD COLUMN IF NOT EXISTS`，否则老部署永远拿不到新字段
        //   （这是 `information_gain` 等 5 列"从未生效"的第二个原因）。
        // 语句由同一真源派生，且 `IF NOT EXISTS` 幂等 ⇒ 可安全重复执行。
        // **注意顺序**：必须在 `CREATE TABLE` **执行之后**（否则表不存在会报错）。
        let add_columns = crate::persistence::fields::add_missing_columns_sql(&format!(
            "{}memories",
            self.table_prefix
        ));

        let chunks_table = format!(
            "CREATE TABLE IF NOT EXISTS {}chunks (\
                id TEXT PRIMARY KEY, \
                name TEXT NOT NULL, \
                content TEXT NOT NULL, \
                language TEXT NOT NULL, \
                file_path TEXT NOT NULL, \
                start_line INTEGER NOT NULL, \
                end_line INTEGER NOT NULL, \
                chunk_type TEXT NOT NULL\
            )",
            self.table_prefix
        );

        sqlx::query(&memories_table)
            .execute(&self.pool)
            .await
            .map_err(|e| {
                PersistenceError::Io(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("创建 memories 表失败: {}", e),
                ))
            })?;

        // v0.9.11（G2）：建表后**逐列补列**（幂等），保证老库也能拿到新字段。
        for stmt in &add_columns {
            sqlx::query(stmt).execute(&self.pool).await.map_err(|e| {
                PersistenceError::Io(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("补充 memories 表列失败: {}", e),
                ))
            })?;
        }

        sqlx::query(&chunks_table)
            .execute(&self.pool)
            .await
            .map_err(|e| {
                PersistenceError::Io(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("创建 chunks 表失败: {}", e),
                ))
            })?;

        // v0.9.8：状态表（键值对）。
        //
        // **为什么必须新增**：`load/save_memory_state` 与
        // `load/save_assoc_frequency` 此前**只有 JsonPersistence 实现**，
        // Postgres/Qdrant 走 trait 默认实现（返回空 + 忽略保存）——即
        // **静默降级**：用户在本后端下，B 通路的活性状态与"语义吸铁石"
        // 压制统计**每次进程重启全部归零**，且没有任何提示。
        //
        // **类型选 TEXT 而非 JSONB**：本 crate 的 sqlx 只启用了
        // `runtime-tokio, postgres, chrono`（**未启用 `json` feature**），
        // 绑定 `serde_json::Value` / 用 query_as 解码 Value 都不成立。
        // 故与既有代码同款做法：**序列化为字符串后绑定**（见 save_memory
        // 对 tags/entities 的处理）。读取时自行反序列化。
        let state_table = format!(
            "CREATE TABLE IF NOT EXISTS {}state (\
                key TEXT PRIMARY KEY, \
                value TEXT NOT NULL, \
                updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()\
            )",
            self.table_prefix
        );
        sqlx::query(&state_table)
            .execute(&self.pool)
            .await
            .map_err(|e| {
                PersistenceError::Io(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("创建 state 表失败: {}", e),
                ))
            })?;

        Ok(())
    }

    /// 将 Memory 序列化为数据库行
    fn memory_to_row(memory: &Memory) -> serde_json::Value {
        serde_json::json!({
            "id": memory.id,
            "content": memory.content,
            "memory_type": memory.memory_type.as_str(),
            "project": memory.project,
            "tags": memory.tags,
            "importance": memory.importance.value(),
            "version": memory.version,
            "created_at": memory.created_at.to_rfc3339(),
            "updated_at": memory.updated_at.to_rfc3339(),
            "last_accessed": memory.last_accessed.to_rfc3339(),
            "ttl_days": memory.ttl_days,
            "luoshu_vector": memory.luoshu_vector,
            "bagua_index": memory.bagua_index,
            "bagua_category": memory.bagua_category,
            "topological_depth": memory.topological_depth,
            "privacy_level": memory.privacy_level.as_str(),
            "session_id": memory.session_id,
            "user_id": memory.user_id,
            "event_id": memory.event_id,
            "entities": memory.entities,
            "source": memory.source,
            "source_ids": memory.source_ids,
            "confidence": memory.confidence,
            "version_history": memory.version_history.iter().map(|v| {
                serde_json::json!({
                    "version": v.version,
                    "content": v.content,
                    "updated_at": v.updated_at.to_rfc3339(),
                    "reason": v.reason,
                })
            }).collect::<Vec<_>>(),
            // v0.9.11（G2）：以下 5 个字段此前**未参与持久化**（写不落库、读不回来）
            "information_gain": memory.information_gain,
            "resolution": memory.resolution,
            "daoti_preview_gua": memory.daoti_preview_gua,
            "daoti_preview_bagua": memory.daoti_preview_bagua,
            "daoti_preview_version": memory.daoti_preview_version,
            // v0.11.7 多模态：字段必须与 `fields::MEMORY_FIELDS` 末尾顺序一致
            "modality": memory.modality,
            "asset_hash": memory.asset_hash,
            "asset_mime": memory.asset_mime,
            "asset_size": memory.asset_size.map(|v| v as i64),
            "asset_uri": memory.asset_uri,
            "caption": memory.caption,
            "clip_vector": memory.clip_vector,
        })
    }

    /// 从数据库行反序列化为 Memory
    fn row_to_memory(row: &sqlx::postgres::PgRow) -> Result<Memory, PersistenceError> {
        use sqlx::Row;

        let id: String = row.try_get("id").unwrap_or_default();
        let content: String = row.try_get("content").unwrap_or_default();
        let memory_type_str: String = row.try_get("memory_type").unwrap_or_else(|_| "fact".into());
        let memory_type = MemoryType::try_parse(&memory_type_str).unwrap_or(MemoryType::Fact);
        let project: Option<String> = row.try_get("project").ok();
        let tags_json: Option<serde_json::Value> = row.try_get("tags").ok();
        let tags: Vec<String> = tags_json
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let importance_val: Option<i16> = row.try_get("importance").ok();
        let importance = Importance::new(importance_val.unwrap_or(5) as u8);
        let version: Option<i32> = row.try_get("version").ok();
        let created_at: Option<DateTime<Utc>> = row.try_get("created_at").ok();
        let updated_at: Option<DateTime<Utc>> = row.try_get("updated_at").ok();
        let last_accessed: Option<DateTime<Utc>> = row.try_get("last_accessed").ok();
        let ttl_days: Option<i32> = row.try_get("ttl_days").ok();
        let luoshu_vector: Option<serde_json::Value> = row.try_get("luoshu_vector").ok();
        let luoshu_vec: Option<[f32; 9]> =
            luoshu_vector.and_then(|v| serde_json::from_value(v).ok());
        let bagua_index: Option<i16> = row.try_get("bagua_index").ok();
        let bagua_category: Option<String> = row.try_get("bagua_category").ok();
        let topological_depth: Option<f32> = row.try_get("topological_depth").ok();
        let privacy_str: Option<String> = row.try_get("privacy_level").ok();
        let privacy_level = privacy_str
            .as_deref()
            .and_then(PrivacyLevel::try_parse)
            .unwrap_or_default();
        let session_id: Option<String> = row.try_get("session_id").ok();
        let user_id: Option<String> = row.try_get("user_id").ok();
        // 事件维度：旧库可能无这两列，故用 .ok() 容错（等价于取默认值）
        let event_id: Option<String> = row.try_get("event_id").ok().flatten();
        let entities_json: Option<serde_json::Value> = row.try_get("entities").ok();
        let entities: Vec<crate::memory_types::EventEntity> = entities_json
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let source: Option<String> = row.try_get("source").ok();
        let source_ids_json: Option<serde_json::Value> = row.try_get("source_ids").ok();
        let source_ids: Vec<String> = source_ids_json
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let confidence: Option<f32> = row.try_get("confidence").ok();
        let version_history_json: Option<serde_json::Value> = row.try_get("version_history").ok();
        let version_history: Vec<crate::memory_types::MemoryVersion> = version_history_json
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        // v0.9.11（G2）：补读此前未持久化的 5 个字段（旧库无此列时 `.ok()` 落回默认）
        let information_gain: Option<f32> = row.try_get("information_gain").ok().flatten();
        let resolution: Option<String> = row.try_get("resolution").ok().flatten();
        let daoti_preview_gua: Option<String> = row.try_get("daoti_preview_gua").ok().flatten();
        let daoti_preview_bagua: Option<String> = row.try_get("daoti_preview_bagua").ok().flatten();
        let daoti_preview_version: Option<String> =
            row.try_get("daoti_preview_version").ok().flatten();
        // v0.11.7 多模态：旧库无这些列时 `.ok()` 落回 None（向后兼容）
        let modality: Option<String> = row.try_get("modality").ok().flatten();
        let asset_hash: Option<String> = row.try_get("asset_hash").ok().flatten();
        let asset_mime: Option<String> = row.try_get("asset_mime").ok().flatten();
        let asset_size: Option<i64> = row.try_get("asset_size").ok().flatten();
        let asset_uri: Option<String> = row.try_get("asset_uri").ok().flatten();
        let caption: Option<String> = row.try_get("caption").ok().flatten();
        let clip_vector_json: Option<serde_json::Value> = row.try_get("clip_vector").ok().flatten();
        let clip_vector: Option<Vec<f32>> =
            clip_vector_json.and_then(|v| serde_json::from_value(v).ok());

        let mut memory = Memory::new(
            content,
            memory_type,
            project,
            tags,
            importance,
            ttl_days.map(|d| d as u32),
        );
        memory.id = id;
        memory.version = version.unwrap_or(1) as u32;
        memory.created_at = created_at.unwrap_or_else(Utc::now);
        memory.updated_at = updated_at.unwrap_or_else(Utc::now);
        memory.last_accessed = last_accessed.unwrap_or_else(Utc::now);
        memory.luoshu_vector = luoshu_vec;
        memory.bagua_index = bagua_index.map(|i| i as u8);
        memory.bagua_category = bagua_category;
        memory.topological_depth = topological_depth.unwrap_or(0.5);
        memory.privacy_level = privacy_level;
        memory.session_id = session_id;
        memory.user_id = user_id;
        memory.event_id = event_id;
        memory.entities = entities;
        memory.source = source;
        memory.source_ids = source_ids;
        memory.confidence = confidence;
        memory.version_history = version_history;
        // v0.9.11（G2）：补齐此前未持久化的 5 个字段
        memory.information_gain = information_gain;
        if let Some(r) = resolution {
            memory.resolution = r;
        }
        memory.daoti_preview_gua = daoti_preview_gua;
        memory.daoti_preview_bagua = daoti_preview_bagua;
        memory.daoti_preview_version = daoti_preview_version;
        memory.modality = modality;
        memory.asset_hash = asset_hash;
        memory.asset_mime = asset_mime;
        memory.asset_size = asset_size.and_then(|v| u64::try_from(v).ok());
        memory.asset_uri = asset_uri;
        memory.caption = caption;
        memory.clip_vector = clip_vector;

        Ok(memory)
    }
}

#[cfg(feature = "postgres")]
impl PostgresPersistence {
    /// 在当前 tokio 运行时中执行异步操作
    ///
    /// PostgreSQL 后端需要异步执行，但 `Persistence` trait 是同步接口。
    /// 此方法桥接同步与异步：获取当前 tokio 运行时句柄并阻塞执行 future。
    ///
    /// v0.5.4 修复：使用 `block_in_place` 包裹 `block_on`，
    /// 通知 tokio 运行时当前线程即将阻塞，允许运行时将其他任务迁移到备用线程，
    /// 避免阻塞整个异步运行时。
    ///
    /// # Errors
    /// 如果不在 tokio 运行时上下文中调用，返回错误。
    fn block_on_async<F, T>(&self, future: F) -> Result<T, PersistenceError>
    where
        F: std::future::Future<Output = Result<T, PersistenceError>> + Send,
        T: Send,
    {
        let handle = tokio::runtime::Handle::try_current().map_err(|_| {
            PersistenceError::Io(std::io::Error::new(
                std::io::ErrorKind::Other,
                "PostgresPersistence 需要在 tokio 运行时上下文中使用。\
                 请确保在 #[tokio::main] 或 tokio::runtime::Runtime 中调用。",
            ))
        })?;
        // v0.5.4 修复：block_in_place 通知 tokio 当前线程将阻塞
        tokio::task::block_in_place(|| handle.block_on(future))
    }

    /// 读取状态表中的一个 JSON 值（v0.9.8）
    ///
    /// 键不存在 ⇒ 返回 `Ok(None)`（正常情况，首次运行无状态）。
    /// 存储为 TEXT（见 `migrate` 的说明），此处自行反序列化。
    fn load_state_value(&self, key: &str) -> Result<Option<serde_json::Value>, PersistenceError> {
        use sqlx::Row;
        let pool = self.pool.clone();
        let table = format!("{}state", self.table_prefix);
        let key = key.to_string();
        self.block_on_async(async move {
            // 与 load_all_memories 同款：用 sqlx::query + Row::try_get，
            // 不依赖 query_as 的 FromRow 推断（本项目 sqlx 未启用宏特性）
            let row = sqlx::query(&format!("SELECT value FROM {} WHERE key = $1", table))
                .bind(&key)
                .fetch_optional(&pool)
                .await
                .map_err(|e| {
                    PersistenceError::Io(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("读取状态 {} 失败: {}", key, e),
                    ))
                })?;
            let Some(row) = row else {
                return Ok(None);
            };
            let raw: String = row.try_get("value").map_err(|e| {
                PersistenceError::Io(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("状态 {} 的 value 列读取失败: {}", key, e),
                ))
            })?;
            // 解析失败降级为 None（视同无状态）：一个损坏的状态不应
            // 阻断整个记忆系统启动——状态是可再生的，启动不可阻断。
            Ok(serde_json::from_str(&raw).ok())
        })
    }

    /// 写入状态表中的一个 JSON 值（v0.9.8，upsert 幂等）
    fn save_state_value(
        &self,
        key: &str,
        value: &serde_json::Value,
    ) -> Result<(), PersistenceError> {
        let pool = self.pool.clone();
        let table = format!("{}state", self.table_prefix);
        let key = key.to_string();
        // 与既有代码同款：序列化为字符串后绑定（sqlx 未启用 json feature）
        let payload = serde_json::to_string(value)?;
        self.block_on_async(async move {
            sqlx::query(&format!(
                "INSERT INTO {} (key, value, updated_at) VALUES ($1, $2, NOW()) \
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = NOW()",
                table
            ))
            .bind(&key)
            .bind(&payload)
            .execute(&pool)
            .await
            .map_err(|e| {
                PersistenceError::Io(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("写入状态 {} 失败: {}", key, e),
                ))
            })?;
            Ok(())
        })
    }
}

#[cfg(feature = "postgres")]
impl Persistence for PostgresPersistence {
    fn save_memory(&self, memory: &Memory) -> Result<(), PersistenceError> {
        let pool = self.pool.clone();
        let row = Self::memory_to_row(memory);
        let table = format!("{}memories", self.table_prefix);

        self.block_on_async(async move {
            // v0.9.11（G2）：列清单 / 占位符 / upsert 的 SET 子句**全部由单一真源派生**。
            // 此前 SET 子句**手写且只覆盖 10 列** ⇒ 更新既有记忆时
            // `project`/`tags`/`created_at`/`privacy_level`/`session_id`/`user_id`/
            // `source`/`source_ids`/`confidence`/`version_history` 等**静默丢弃**（CR-07）。
            // 派生后"漏列"在构造上不可能发生。
            let sql = format!(
                "INSERT INTO {} ({}) VALUES ({}) ON CONFLICT ({}) DO UPDATE SET {}",
                table,
                crate::persistence::fields::insert_columns_sql(),
                crate::persistence::fields::insert_placeholders_sql(),
                crate::persistence::fields::MEMORY_PRIMARY_KEY,
                crate::persistence::fields::upsert_set_clause_sql(),
            );
            sqlx::query(&sql)
                .bind(row["id"].as_str().unwrap_or(""))
                .bind(row["content"].as_str().unwrap_or(""))
                .bind(row["memory_type"].as_str().unwrap_or("fact"))
                .bind(row["project"].as_str())
                .bind(serde_json::to_string(&row["tags"]).unwrap_or_default())
                .bind(row["importance"].as_i64().unwrap_or(5) as i16)
                .bind(row["version"].as_i64().unwrap_or(1) as i32)
                .bind(row["created_at"].as_str().map(|s| s.to_string()))
                .bind(row["updated_at"].as_str().map(|s| s.to_string()))
                .bind(row["last_accessed"].as_str().map(|s| s.to_string()))
                .bind(row["ttl_days"].as_i64().map(|v| v as i32))
                .bind(serde_json::to_string(&row["luoshu_vector"]).unwrap_or_default())
                .bind(row["bagua_index"].as_i64().map(|v| v as i16))
                .bind(row["bagua_category"].as_str().map(|s| s.to_string()))
                .bind(row["topological_depth"].as_f64().unwrap_or(0.5) as f32)
                .bind(row["privacy_level"].as_str().unwrap_or("user"))
                .bind(row["session_id"].as_str().map(|s| s.to_string()))
                .bind(row["user_id"].as_str().map(|s| s.to_string()))
                .bind(row["event_id"].as_str().map(|s| s.to_string()))
                .bind(serde_json::to_string(&row["entities"]).unwrap_or_default())
                .bind(row["source"].as_str().map(|s| s.to_string()))
                .bind(serde_json::to_string(&row["source_ids"]).unwrap_or_default())
                .bind(row["confidence"].as_f64().map(|v| v as f32))
                .bind(serde_json::to_string(&row["version_history"]).unwrap_or_default())
                // v0.9.11（G2）追加：单一真源末尾新增的 5 个字段。
                // **绑定顺序必须与 `fields::MEMORY_FIELDS` 完全一致**，否则会写到错列
                // （守卫测试 `insert_columns_and_placeholders_are_aligned` 校验数量一致）。
                .bind(row["information_gain"].as_f64().map(|v| v as f32))
                .bind(row["resolution"].as_str().unwrap_or("detailed"))
                .bind(row["daoti_preview_gua"].as_str().map(|s| s.to_string()))
                .bind(row["daoti_preview_bagua"].as_str().map(|s| s.to_string()))
                .bind(row["daoti_preview_version"].as_str().map(|s| s.to_string()))
                // v0.11.7 多模态追加（顺序同 MEMORY_FIELDS 末尾）
                .bind(row["modality"].as_str().map(|s| s.to_string()))
                .bind(row["asset_hash"].as_str().map(|s| s.to_string()))
                .bind(row["asset_mime"].as_str().map(|s| s.to_string()))
                .bind(row["asset_size"].as_i64())
                .bind(row["asset_uri"].as_str().map(|s| s.to_string()))
                .bind(row["caption"].as_str().map(|s| s.to_string()))
                .bind(serde_json::to_string(&row["clip_vector"]).unwrap_or_default())
                .execute(&pool)
                .await
                .map_err(|e| {
                    PersistenceError::Io(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("保存记忆失败: {}", e),
                    ))
                })?;
            Ok(())
        })
    }

    fn load_all_memories(&self) -> Result<Vec<Memory>, PersistenceError> {
        let pool = self.pool.clone();
        let table = format!("{}memories", self.table_prefix);

        self.block_on_async(async move {
            let rows = sqlx::query(&format!("SELECT * FROM {}", table))
                .fetch_all(&pool)
                .await
                .map_err(|e| {
                    PersistenceError::Io(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("加载记忆失败: {}", e),
                    ))
                })?;

            let mut memories = Vec::with_capacity(rows.len());
            for row in &rows {
                match Self::row_to_memory(row) {
                    Ok(m) => memories.push(m),
                    Err(e) => {
                        eprintln!("[LRC·PG] 反序列化记忆失败: {}", e);
                    }
                }
            }
            Ok(memories)
        })
    }

    fn delete_memory(&self, id: &str) -> Result<bool, PersistenceError> {
        let pool = self.pool.clone();
        let id_owned = id.to_string();
        let table = format!("{}memories", self.table_prefix);

        self.block_on_async(async move {
            let result = sqlx::query(&format!("DELETE FROM {} WHERE id = $1", table))
                .bind(&id_owned)
                .execute(&pool)
                .await
                .map_err(|e| {
                    PersistenceError::Io(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("删除记忆失败: {}", e),
                    ))
                })?;
            Ok(result.rows_affected() > 0)
        })
    }

    fn replace_all_memories(&self, memories: &[Memory]) -> Result<(), PersistenceError> {
        let pool = self.pool.clone();
        let table = format!("{}memories", self.table_prefix);
        let rows: Vec<_> = memories.iter().map(Self::memory_to_row).collect();

        self.block_on_async(async move {
            let mut tx = pool.begin().await.map_err(|e| {
                PersistenceError::Other(format!("开始 PostgreSQL 全量替换事务失败: {}", e))
            })?;
            sqlx::query(&format!("DELETE FROM {}", table))
                .execute(&mut *tx)
                .await
                .map_err(|e| PersistenceError::Other(format!("事务内清空记忆失败: {}", e)))?;
            // v0.11.7：列清单/占位符改为**单一真源派生**。修前这里是硬编码的 24 列，
            // v0.9.11 新增的 5 个字段与 v0.11.7 的 7 个多模态字段都会被静默丢弃
            //（INSERT 未列出的列取默认值）⇒ 全量替换后"记忆还在、字段没了"。
            let insert_sql = format!(
                "INSERT INTO {} ({}) VALUES ({})",
                table,
                crate::persistence::fields::insert_columns_sql(),
                crate::persistence::fields::insert_placeholders_sql(),
            );
            for row in rows {
                sqlx::query(&insert_sql)
                    .bind(row["id"].as_str().unwrap_or(""))
                    .bind(row["content"].as_str().unwrap_or(""))
                    .bind(row["memory_type"].as_str().unwrap_or("fact"))
                    .bind(row["project"].as_str())
                    .bind(serde_json::to_string(&row["tags"]).unwrap_or_default())
                    .bind(row["importance"].as_i64().unwrap_or(5) as i16)
                    .bind(row["version"].as_i64().unwrap_or(1) as i32)
                    .bind(row["created_at"].as_str().map(str::to_owned))
                    .bind(row["updated_at"].as_str().map(str::to_owned))
                    .bind(row["last_accessed"].as_str().map(str::to_owned))
                    .bind(row["ttl_days"].as_i64().map(|v| v as i32))
                    .bind(serde_json::to_string(&row["luoshu_vector"]).unwrap_or_default())
                    .bind(row["bagua_index"].as_i64().map(|v| v as i16))
                    .bind(row["bagua_category"].as_str().map(str::to_owned))
                    .bind(row["topological_depth"].as_f64().unwrap_or(0.5) as f32)
                    .bind(row["privacy_level"].as_str().unwrap_or("user"))
                    .bind(row["session_id"].as_str().map(str::to_owned))
                    .bind(row["user_id"].as_str().map(str::to_owned))
                    .bind(row["event_id"].as_str().map(str::to_owned))
                    .bind(serde_json::to_string(&row["entities"]).unwrap_or_default())
                    .bind(row["source"].as_str().map(str::to_owned))
                    .bind(serde_json::to_string(&row["source_ids"]).unwrap_or_default())
                    .bind(row["confidence"].as_f64().map(|v| v as f32))
                    .bind(serde_json::to_string(&row["version_history"]).unwrap_or_default())
                    .bind(row["information_gain"].as_f64().map(|v| v as f32))
                    .bind(row["resolution"].as_str().unwrap_or("detailed"))
                    .bind(row["daoti_preview_gua"].as_str().map(str::to_owned))
                    .bind(row["daoti_preview_bagua"].as_str().map(str::to_owned))
                    .bind(row["daoti_preview_version"].as_str().map(str::to_owned))
                    .bind(row["modality"].as_str().map(str::to_owned))
                    .bind(row["asset_hash"].as_str().map(str::to_owned))
                    .bind(row["asset_mime"].as_str().map(str::to_owned))
                    .bind(row["asset_size"].as_i64())
                    .bind(row["asset_uri"].as_str().map(str::to_owned))
                    .bind(row["caption"].as_str().map(str::to_owned))
                    .bind(serde_json::to_string(&row["clip_vector"]).unwrap_or_default())
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| PersistenceError::Other(format!("事务内写入记忆失败: {}", e)))?;
            }
            tx.commit().await.map_err(|e| {
                PersistenceError::Other(format!("提交 PostgreSQL 全量替换事务失败: {}", e))
            })?;
            Ok(())
        })
    }

    fn clear_memories(&self) -> Result<(), PersistenceError> {
        let pool = self.pool.clone();
        let table = format!("{}memories", self.table_prefix);

        self.block_on_async(async move {
            sqlx::query(&format!("DELETE FROM {}", table))
                .execute(&pool)
                .await
                .map_err(|e| {
                    PersistenceError::Io(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("清空记忆失败: {}", e),
                    ))
                })?;
            Ok(())
        })
    }

    fn save_chunks(&self, _chunks: &[CodeChunk]) -> Result<(), PersistenceError> {
        // v0.5.4 修复：不再静默返回 Ok，明确告知调用方操作不支持
        Err(PersistenceError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "PostgreSQL 后端暂不支持代码片段存储，请使用 JSON 文件方案",
        )))
    }

    fn load_chunks(&self) -> Result<Vec<CodeChunk>, PersistenceError> {
        Err(PersistenceError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "PostgreSQL 后端暂不支持代码片段加载，请使用 JSON 文件方案",
        )))
    }

    fn clear_chunks(&self) -> Result<(), PersistenceError> {
        Err(PersistenceError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "PostgreSQL 后端暂不支持代码片段清除，请使用 JSON 文件方案",
        )))
    }

    fn size_bytes(&self) -> Result<u64, PersistenceError> {
        let pool = self.pool.clone();
        self.block_on_async(async move {
            let size: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())")
                .fetch_one(&pool)
                .await
                .map_err(|e| {
                    PersistenceError::Other(format!("查询 PostgreSQL 数据库大小失败: {}", e))
                })?;
            u64::try_from(size)
                .map_err(|_| PersistenceError::Other("PostgreSQL 返回了负的数据库大小".to_string()))
        })
    }

    fn load_archived_memories(&self) -> Result<Vec<Memory>, PersistenceError> {
        Err(PersistenceError::Other(
            "PostgreSQL 后端不支持归档记忆接口".to_string(),
        ))
    }

    fn save_archived_memories(&self, _memories: &[Memory]) -> Result<(), PersistenceError> {
        Err(PersistenceError::Other(
            "PostgreSQL 后端不支持归档记忆接口".to_string(),
        ))
    }

    fn add_to_archive(&self, _memories: &[Memory]) -> Result<(), PersistenceError> {
        Err(PersistenceError::Other(
            "PostgreSQL 后端不支持归档记忆接口".to_string(),
        ))
    }

    fn delete_from_archive(&self, _id: &str) -> Result<bool, PersistenceError> {
        Err(PersistenceError::Other(
            "PostgreSQL 后端不支持归档记忆接口".to_string(),
        ))
    }

    // ── v0.9.8：状态持久化（此前缺失导致**静默降级**）──
    //
    // 这两个状态此前只有 JsonPersistence 实现，本后端走 trait 默认实现
    // （返回空 + 忽略保存）⇒ 用户在本后端下：
    //   · 联想活性状态（B 通路"近期在想什么"）每次重启归零
    //   · "语义吸铁石"压制统计（LRC_ASSOC_DEBIAS）每次重启归零
    // **且没有任何提示**——用户只会感觉"联想时好时坏"。
    // 现在用 state 表承载，行为与 JSON 后端对齐。

    fn load_memory_state(&self) -> Result<MemoryState, PersistenceError> {
        match self.load_state_value("memory_state")? {
            Some(v) => Ok(serde_json::from_value(v).unwrap_or_default()),
            // 键不存在 = 首次运行（非错误）；解析失败也降级为默认，
            // 不让一个损坏的状态文件阻断整个记忆系统启动
            None => Ok(MemoryState::default()),
        }
    }

    fn save_memory_state(&self, state: &MemoryState) -> Result<(), PersistenceError> {
        let v = serde_json::to_value(state)?;
        self.save_state_value("memory_state", &v)
    }

    fn load_assoc_frequency(&self) -> Result<AssocFrequency, PersistenceError> {
        match self.load_state_value("assoc_frequency")? {
            Some(v) => Ok(serde_json::from_value(v).unwrap_or_default()),
            None => Ok(AssocFrequency::default()),
        }
    }

    fn save_assoc_frequency(&self, state: &AssocFrequency) -> Result<(), PersistenceError> {
        let v = serde_json::to_value(state)?;
        self.save_state_value("assoc_frequency", &v)
    }

    /// v0.9.8：本后端已实现状态持久化（state kv 表）
    fn supports_state_persistence(&self) -> bool {
        true
    }
}

// === 无 postgres feature 时的占位实现 ===
// 确保在未启用 postgres feature 时类型仍然可见（用于 MultiPersistence 枚举）

/// 当 `postgres` feature 未启用时的占位类型
#[cfg(not(feature = "postgres"))]
#[derive(Debug, Clone)]
pub struct PostgresPersistence;

#[cfg(not(feature = "postgres"))]
impl PostgresPersistence {
    /// 占位构造（永远返回错误）
    pub async fn new(_config: PostgresConfig) -> Result<Self, PersistenceError> {
        Err(PersistenceError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "PostgreSQL 后端未启用，请在编译时启用 `postgres` feature",
        )))
    }
}

#[cfg(test)]
#[cfg(feature = "postgres")]
mod tests {
    use super::*;

    /// 测试：Memory ↔ 数据库行 序列化往返
    /// 注意：此测试需要运行中的 PostgreSQL，仅在 CI 中启用
    #[tokio::test]
    #[ignore = "需要 PostgreSQL 服务"]
    async fn test_postgres_roundtrip() {
        let config = PostgresConfig {
            database_url: std::env::var("TEST_PG_URL")
                .unwrap_or_else(|_| "postgres://localhost:5432/lrc_test".into()),
            max_connections: 1,
            table_prefix: "test_".to_string(),
            auto_migrate: true,
        };

        let pg = PostgresPersistence::new(config).await.expect("连接应成功");

        let memory = Memory::new(
            "测试记忆".to_string(),
            MemoryType::Fact,
            Some("test_project".into()),
            vec!["test".into()],
            Importance::new(7),
            None,
        );

        pg.save_memory(&memory).expect("保存应成功");

        let all = pg.load_all_memories().expect("加载应成功");
        assert!(!all.is_empty());
        assert!(all.iter().any(|m| m.content.contains("测试记忆")));

        // 清理
        pg.clear_memories().expect("清理应成功");
    }
}
