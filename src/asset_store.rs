//! ============================================================
//! 许可证: Apache 2.0
//! 本文件实现多模态图片资产存储，属于公开层 (Layer 1)。
//! ============================================================
//!
//! 图片资产存储（内容寻址）
//!
//! ## 设计约束（每条都对应一个真实失败模式）
//!
//! 1. **内容寻址**：文件名 = SHA-256，同一张图重复写入只占一份磁盘；
//!    记忆里只存哈希，不存绝对路径 ⇒ 换机器/换目录后仍可解析。
//! 2. **不信任客户端**：MIME 与扩展名由**魔数嗅探**得出，客户端声明的
//!    `mime` 一律忽略；否则 `image/png` 可以塞任意二进制，后续解码器
//!    会拿到未预期格式。
//! 3. **路径穿越防护**：对外只接受 64 位十六进制哈希，且只允许在资产目录
//!    内按 `<hash>.<ext>` 查找；不接受任何路径分隔符。
//! 4. **有界**：单文件上限 [`MAX_ASSET_BYTES`]；超限直接拒绝，不落盘。
//! 5. **原子写**：先写临时文件再 rename，避免进程崩溃留下半张图
//!    （半张图的内容哈希仍能对上，但解码会失败——这是最隐蔽的坏状态）。
//!
//! ## 与记忆的关系
//!
//! `Memory.asset_hash` 是**唯一引用**。资产删除不做自动回收：
//! 相似合并可能让多条记忆共享同一资产，贸然删除会让别的记忆丢图。
//! 需要清理时由维护页显式执行（后续版本）。

use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

/// 单张图片的最大字节数（10 MiB）。
///
/// 依据：手机照片常见 2~8 MiB；10 MiB 足以覆盖截图与压缩后的相机图，
/// 又不会让 base64 请求体膨胀到需要放宽全局 2 MiB 限制之外太多。
pub const MAX_ASSET_BYTES: usize = 10 * 1024 * 1024;

/// 已落盘的资产元数据
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAsset {
    /// SHA-256 十六进制（小写，64 字符）
    pub hash: String,
    /// 嗅探得到的 MIME
    pub mime: String,
    /// 字节数
    pub size: u64,
    /// 相对数据根目录的路径（`assets/<hash>.<ext>`）
    pub uri: String,
    /// 绝对路径（仅本地可信域使用，不对外暴露）
    pub path: PathBuf,
}

/// 资产根目录。
///
/// 优先级：`LRC_ASSETS_DIR` > `~/.loong-recall/assets` > `./assets`。
/// 与模型目录（`~/.loong-recall/models`）同级，便于用户整体备份。
pub fn assets_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("LRC_ASSETS_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .map(|home| PathBuf::from(home).join(".loong-recall").join("assets"))
        .unwrap_or_else(|| PathBuf::from("assets"))
}

/// 嗅探图片格式：返回 `(mime, 扩展名)`。
///
/// 只接受本产品**确实能解码**的四种格式（与 `image` crate 启用的 codec 对齐）。
/// 返回 `None` 表示不是受支持的图片，调用方必须拒绝。
pub fn sniff_image_mime(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some(("image/png", "png"));
    }
    if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] {
        return Some(("image/jpeg", "jpg"));
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some(("image/gif", "gif"));
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("image/webp", "webp"));
    }
    None
}

/// 校验并规范化资产哈希：只接受 64 位十六进制。
///
/// 返回小写形式；任何其它字符（含 `/`、`\`、`.`、`..`）一律拒绝。
pub fn normalize_hash(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("资产哈希必须是 64 位十六进制字符串".to_string());
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// 保存图片（使用默认资产目录）。
pub fn save_image(bytes: &[u8]) -> Result<StoredAsset, String> {
    save_image_at(&assets_dir(), bytes)
}

/// 保存图片到指定目录（测试与显式迁移用）。
pub fn save_image_at(dir: &Path, bytes: &[u8]) -> Result<StoredAsset, String> {
    if bytes.is_empty() {
        return Err("图片内容为空".to_string());
    }
    if bytes.len() > MAX_ASSET_BYTES {
        return Err(format!(
            "图片过大：{} 字节，上限 {} 字节",
            bytes.len(),
            MAX_ASSET_BYTES
        ));
    }
    let (mime, ext) = sniff_image_mime(bytes)
        .ok_or_else(|| "不支持的图片格式（仅支持 PNG/JPEG/GIF/WEBP）".to_string())?;

    let hash = hex_sha256(bytes);
    std::fs::create_dir_all(dir).map_err(|e| format!("创建资产目录失败: {e}"))?;
    let path = dir.join(format!("{hash}.{ext}"));

    if let Ok(meta) = std::fs::metadata(&path) {
        return Ok(StoredAsset {
            hash: hash.clone(),
            mime: mime.to_string(),
            size: meta.len(),
            uri: format!("assets/{hash}.{ext}"),
            path,
        });
    }

    // 原子写：临时文件 → rename。临时名带进程号与时间戳，避免并发写同名。
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let tmp = dir.join(format!(".{hash}.{ext}.{nonce}.tmp"));
    let write_result = (|| -> Result<(), String> {
        let mut file = std::fs::File::create(&tmp).map_err(|e| format!("创建临时文件失败: {e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("同步临时文件失败: {e}"))?;
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    match std::fs::rename(&tmp, &path) {
        Ok(()) => {}
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            // 并发写入同一张图：另一个线程已先落盘，按成功处理。
            if path.exists() {
                if let Ok(meta) = std::fs::metadata(&path) {
                    return Ok(StoredAsset {
                        hash: hash.clone(),
                        mime: mime.to_string(),
                        size: meta.len(),
                        uri: format!("assets/{hash}.{ext}"),
                        path,
                    });
                }
            }
            return Err(format!("落盘失败: {e}"));
        }
    }

    let size = std::fs::metadata(&path)
        .map(|m| m.len())
        .unwrap_or(bytes.len() as u64);
    Ok(StoredAsset {
        hash: hash.clone(),
        mime: mime.to_string(),
        size,
        uri: format!("assets/{hash}.{ext}"),
        path,
    })
}

/// 按哈希查找资产绝对路径。
pub fn find_asset(hash: &str) -> Result<PathBuf, String> {
    find_asset_in(&assets_dir(), hash)
}

/// 在指定目录按哈希查找资产（测试用）。
pub fn find_asset_in(dir: &Path, hash: &str) -> Result<PathBuf, String> {
    let hash = normalize_hash(hash)?;
    // 直接按受支持扩展名探测（O(1)），不遍历目录：
    // 资产只可能由本模块以这四种扩展名写入，遍历目录会让每次取图
    // 随资产数量线性变慢。
    for ext in ["png", "jpg", "jpeg", "gif", "webp"] {
        let candidate = dir.join(format!("{hash}.{ext}"));
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!("资产不存在: {hash}"))
}

/// 读取资产内容与 MIME（MIME 由扩展名反推，扩展名在落盘时已由魔数确定）。
pub fn read_asset(hash: &str) -> Result<(Vec<u8>, String), String> {
    let path = find_asset(hash)?;
    let bytes = std::fs::read(&path).map_err(|e| format!("读取资产失败: {e}"))?;
    let mime = match path.extension().and_then(|s| s.to_str()).unwrap_or("") {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    };
    Ok((bytes, mime.to_string()))
}

/// 资产目录的总字节数与文件数（供维护页展示占用）。
pub fn usage() -> (u64, usize) {
    let dir = assets_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return (0, 0);
    };
    let mut bytes = 0u64;
    let mut count = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("tmp") {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                bytes += meta.len();
                count += 1;
            }
        }
    }
    (bytes, count)
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_1PX: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00,
    ];

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lrc_asset_test_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn sniff_recognizes_supported_formats() {
        assert_eq!(sniff_image_mime(PNG_1PX), Some(("image/png", "png")));
        assert_eq!(
            sniff_image_mime(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(("image/jpeg", "jpg"))
        );
        assert_eq!(sniff_image_mime(b"GIF89a...."), Some(("image/gif", "gif")));
        assert_eq!(
            sniff_image_mime(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            Some(("image/webp", "webp"))
        );
        assert_eq!(sniff_image_mime(b"not an image"), None);
    }

    #[test]
    fn save_is_content_addressed_and_deduped() {
        let dir = temp_dir("dedupe");
        let first = save_image_at(&dir, PNG_1PX).expect("首次保存应成功");
        let second = save_image_at(&dir, PNG_1PX).expect("重复保存应命中已有文件");
        assert_eq!(first.hash, second.hash);
        assert_eq!(first.path, second.path);
        assert_eq!(first.mime, "image/png");
        assert_eq!(first.uri, format!("assets/{}.png", first.hash));
        assert!(first.path.exists());

        let found = find_asset_in(&dir, &first.hash).expect("应能按哈希找到");
        assert_eq!(found, first.path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_rejects_oversize_and_non_image() {
        let dir = temp_dir("reject");
        assert!(save_image_at(&dir, b"plain text").is_err());
        assert!(save_image_at(&dir, &[]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_rejects_oversize_image() {
        let dir = temp_dir("oversize");
        let mut bytes = vec![0u8; MAX_ASSET_BYTES + 1];
        bytes[..8].copy_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert!(save_image_at(&dir, &bytes).is_err(), "超限图片必须拒绝");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 并发写同一张图：要么命中已有文件，要么 rename 竞态后回退，
    /// 任何线程都不得报错或产生第二个哈希。
    #[test]
    fn concurrent_same_image_is_safe() {
        let dir = temp_dir("concurrent");
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let dir = dir.clone();
                std::thread::spawn(move || save_image_at(&dir, PNG_1PX))
            })
            .collect();
        let results: Vec<_> = handles
            .into_iter()
            .map(|h| h.join().expect("线程不应 panic"))
            .collect();
        assert!(
            results.iter().all(|r| r.is_ok()),
            "并发写同一图不应失败: {:?}",
            results.iter().filter(|r| r.is_err()).collect::<Vec<_>>()
        );
        let hashes: std::collections::HashSet<_> = results
            .iter()
            .map(|r| r.as_ref().unwrap().hash.clone())
            .collect();
        assert_eq!(hashes.len(), 1, "同一内容只能有一个哈希");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hash_validation_blocks_path_traversal() {
        assert!(normalize_hash("../../etc/passwd").is_err());
        assert!(normalize_hash(&"g".repeat(64)).is_err());
        assert!(normalize_hash(&"a".repeat(63)).is_err());
        let ok = normalize_hash(&"A".repeat(64)).expect("大写十六进制应被接受");
        assert_eq!(ok, "a".repeat(64));
    }

    #[test]
    fn find_asset_rejects_traversal_hash() {
        let dir = temp_dir("traversal");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(find_asset_in(&dir, "../../secret").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
