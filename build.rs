// Loong Recall (L-RC / 忆) 构建脚本
// =======================================
// 在编译时生成完整性校验哈希，用于运行时防篡改检测。
//
// 许可证: Apache License 2.0（见仓库根目录 LICENSE）

use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());

    let mut hasher = Sha256::new();

    let src_dir = manifest_dir.join("src");
    if src_dir.exists() {
        hash_directory(&src_dir, &mut hasher);
    }

    // 2026-12-15：核心引擎源码已并入仓库，必须一并纳入防篡改哈希，
    // 否则修改 core/lrc-algo 下的引擎代码不会改变完整性指纹。
    let core_dir = manifest_dir.join("core").join("lrc-algo").join("src");
    if core_dir.exists() {
        hash_directory(&core_dir, &mut hasher);
    }

    let cargo_toml = manifest_dir.join("Cargo.toml");
    if cargo_toml.exists() {
        let content = fs::read_to_string(&cargo_toml).unwrap_or_default();
        hasher.update(content.as_bytes());
    }

    let source_hash = format!("{:x}", hasher.finalize());

    let guard_rs = out_dir.join("integrity_hash.rs");
    let code = format!(
        "// 自动生成，请勿手动编辑\n\
         pub const SOURCE_INTEGRITY_HASH: &str = \"{source_hash}\";\n"
    );
    fs::write(&guard_rs, code).expect("写入完整性哈希失败");

    // v0.9.1 修复：Windows 平台嵌入应用图标
    // 根因：sidecar 裸二进制（code-memory-server.exe）无 Windows 图标资源，
    // 导致下载的 exe 在资源管理器中显示为默认图标
    #[cfg(windows)]
    {
        let icon_path = manifest_dir.join("desktop/src-tauri/icons/icon.ico");
        if icon_path.exists() {
            let mut res = winres::WindowsResource::new();
            // winres 0.1.12 的 set_icon 接受 &str 路径
            res.set_icon(icon_path.to_str().expect("图标路径含非法 UTF-8"));
            res.compile().expect("嵌入 Windows 图标失败");
            println!("cargo:rerun-if-changed=desktop/src-tauri/icons/icon.ico");
        } else {
            println!("cargo:warning=未找到图标文件 {icon_path:?}，跳过图标嵌入");
        }
    }

    println!("cargo:rerun-if-changed=src/");
    // 核心引擎源码已并入仓库：不声明它，改动 core/ 不会触发本脚本重跑，
    // SOURCE_INTEGRITY_HASH 会停留在旧值（防篡改校验失去灵敏度）。
    println!("cargo:rerun-if-changed=core/");
    println!("cargo:rerun-if-changed=Cargo.toml");
}

fn hash_directory(dir: &PathBuf, hasher: &mut Sha256) {
    let mut entries: Vec<_> = fs::read_dir(dir).unwrap().filter_map(Result::ok).collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);

    for entry in entries {
        let path = entry.path();
        let file_name = entry.file_name();

        hasher.update(file_name.to_string_lossy().as_bytes());

        if path.is_dir() {
            hash_directory(&path, hasher);
        } else if path
            .extension()
            .is_some_and(|ext| ext == "rs" || ext == "toml")
        {
            let content = fs::read_to_string(&path).unwrap_or_default();
            hasher.update(content.as_bytes());
        }
    }
}
