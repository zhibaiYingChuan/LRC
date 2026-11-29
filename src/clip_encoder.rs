//! ============================================================
//! 许可证: Apache 2.0
//! 本文件实现 CLIP 跨模态编码器（多模态 v1），属于公开层 (Layer 1)。
//! ============================================================
//!
//! CLIP 跨模态编码器
//!
//! ## 为什么选 CLIP ViT-B/32 而不是 MobileCLIP / Chinese-CLIP
//!
//! | 方案 | 磁盘 | 单图 CPU 推理 | candle 支持 | 结论 |
//! |---|---|---|---|---|
//! | **CLIP ViT-B/32** | ~577 MB | 约 0.3~1.5 s | 一等支持（`clip` 模块） | **v1 采用** |
//! | MobileCLIP-S1 | ~100 MB | 更快 | 权重为 open_clip 命名，键名不匹配 | 后续评估 |
//! | Chinese-CLIP ViT-B/16 | ~750 MB | 约 2~5 s | 支持，但 512×512 输入偏重 | 低配机器不友好 |
//!
//! 因此 v1 的策略是：**CLIP 负责"英文/通用语义"的跨模态召回，
//! 中文检索由用户填写的 caption 走 BM25 兜底**。不宣称 CLIP 能理解中文查询。
//!
//! ## 生命周期（用户可控，不静默下载）
//!
//! 1. 安装包**不含权重**（0 字节模型文件）；
//! 2. 用户在「维护 → 视觉模型」点"下载"后才拉取（约 577 MB）；
//! 3. 首次使用时懒加载；未下载/被禁用时所有入口自动回退到文本检索；
//! 4. 可随时"禁用"（写 `~/.lrc/clip_disabled` 标记）或"删除模型"释放磁盘。
//!
//! ## 线程模型
//!
//! 模型加载是同步阻塞（读 577 MB 权重 + 建图，约数秒），调用方必须放在
//! `spawn_blocking` 里；本模块内部用 `LOAD_LOCK` 保证并发首用只加载一次。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, RwLock};

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::clip::{ClipConfig, ClipModel};
use tokenizers::Tokenizer;

/// 模型 ID（下载源；hf-mirror 镜像同样适用）。
pub const CLIP_MODEL_ID: &str = "laion/CLIP-ViT-B-32-laion2B-s34B-b79K";
/// 本地目录名（`/` → `--`，与既有模型目录约定一致）。
pub const CLIP_MODEL_DIR_NAME: &str = "laion--CLIP-ViT-B-32-laion2B-s34B-b79K";
/// 权重文件名。
pub const CLIP_WEIGHTS_FILE: &str = "model.safetensors";
/// 分词器文件名。
pub const CLIP_TOKENIZER_FILE: &str = "tokenizer.json";
/// 权重文件大小（用于下载进度与"是否完整"判断；**必须精确相等**）。
///
/// 早期实现留了 ±2% 容差，理由是"镜像 Content-Length 可能不同"；但该文件在
/// HF 仓库中大小固定，容差只会让**截断的下载**（2% ≈ 12 MB 权重缺失）被误判
/// 为就绪：加载时才报错，而下载入口又会因"已就绪"拒绝重下，用户无法自愈。
pub const CLIP_WEIGHTS_BYTES: u64 = 605_157_884;
/// 输入图像边长（ViT-B/32 固定 224）。
pub const CLIP_IMAGE_SIZE: usize = 224;
/// 文本最大 token 数（CLIP 位置编码固定 77）。
pub const CLIP_MAX_TOKENS: usize = 77;
/// CLIP 的 pad token（`<|endoftext|>`）。
const CLIP_PAD_TOKEN_ID: u32 = 49407;
/// 输出向量维度。
pub const CLIP_EMBED_DIM: usize = 512;

/// 估算内存占用（MB）：权重 577 MB + 前向激活/临时张量约 300~700 MB。
pub const CLIP_ESTIMATED_RAM_MB: u32 = 1024;

/// CLIP 图像归一化参数（OpenAI CLIP 官方常量）。
const CLIP_MEAN: [f32; 3] = [0.481_454_66, 0.457_827_5, 0.408_210_73];
const CLIP_STD: [f32; 3] = [0.268_629_54, 0.261_302_6, 0.275_777_1];

static DISABLED: AtomicBool = AtomicBool::new(false);
static DISABLED_INIT: Once = Once::new();
static LOAD_LOCK: Mutex<()> = Mutex::new(());

struct EncoderState {
    loaded: Option<Arc<ClipEncoder>>,
    error: Option<String>,
}

static STATE: RwLock<EncoderState> = RwLock::new(EncoderState {
    loaded: None,
    error: None,
});

/// 视觉模型状态快照（供 `/api/clip/status` 与维护页展示）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ClipStatus {
    /// `disabled` | `not_downloaded` | `ready` | `loaded` | `error`
    pub state: &'static str,
    pub model_id: String,
    pub model_dir: String,
    /// 权重与分词器是否都在本地且大小合理
    pub downloaded: bool,
    /// 是否已加载进内存
    pub loaded: bool,
    /// 是否被用户禁用
    pub disabled: bool,
    /// 模型目录当前占用字节数
    pub disk_bytes: u64,
    /// 完整下载后的预期字节数（约 577 MB）
    pub expected_disk_bytes: u64,
    /// 估算常驻内存（MB）
    pub ram_estimate_mb: u32,
    /// 失败原因（仅 state=error 时非空）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// 视觉模型是否被禁用。
///
/// 判定优先级：环境变量 `LRC_CLIP_DISABLE=1` > 标记文件 `~/.lrc/clip_disabled`。
/// 环境变量适合 CI/临时排查；标记文件供 UI 持久化。
pub fn is_disabled() -> bool {
    DISABLED_INIT.call_once(|| {
        let by_env = std::env::var("LRC_CLIP_DISABLE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let by_marker = disabled_marker_path().map(|p| p.exists()).unwrap_or(false);
        DISABLED.store(by_env || by_marker, Ordering::Release);
    });
    DISABLED.load(Ordering::Acquire)
}

/// 设置禁用状态：写/删标记文件并更新内存标志。
///
/// 禁用时会立即卸载已加载模型（释放约 1 GB 内存）；重新启用后下次使用再懒加载。
pub fn set_disabled(disabled: bool) -> Result<(), String> {
    if disabled {
        if let Some(path) = disabled_marker_path() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
            }
            std::fs::write(&path, b"1\n").map_err(|e| format!("写入禁用标记失败: {e}"))?;
        }
        DISABLED.store(true, Ordering::Release);
        unload();
    } else {
        if let Some(path) = disabled_marker_path() {
            if path.exists() {
                std::fs::remove_file(&path).map_err(|e| format!("删除禁用标记失败: {e}"))?;
            }
        }
        DISABLED.store(false, Ordering::Release);
        // 重新启用时清掉上一次的失败缓存：否则"修好文件后启用"仍会拿到旧错误。
        reset_error();
    }
    Ok(())
}

fn disabled_marker_path() -> Option<PathBuf> {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .map(|home| PathBuf::from(home).join(".lrc").join("clip_disabled"))
}

/// 模型目录：`LRC_CLIP_MODEL_DIR` > `~/.loong-recall/models/<dir>` > `./models/<dir>`。
pub fn model_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("LRC_CLIP_MODEL_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let base = std::env::var("LRC_MODELS_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .ok()
                .map(|home| PathBuf::from(home).join(".loong-recall").join("models"))
        })
        .unwrap_or_else(|| PathBuf::from("models"));
    base.join(CLIP_MODEL_DIR_NAME)
}

/// 权重与分词器是否就绪（权重字节数必须**精确等于** [`CLIP_WEIGHTS_BYTES`]）。
pub fn files_ready_in(dir: &Path) -> bool {
    let weights = dir.join(CLIP_WEIGHTS_FILE);
    let tokenizer = dir.join(CLIP_TOKENIZER_FILE);
    let Ok(meta) = std::fs::metadata(&weights) else {
        return false;
    };
    if meta.len() != CLIP_WEIGHTS_BYTES {
        return false;
    }
    std::fs::metadata(&tokenizer)
        .map(|m| m.len() > 0)
        .unwrap_or(false)
}

/// 模型目录当前占用字节数（不递归，只统计本层文件）。
pub fn disk_usage_in(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// 查询状态（不触发加载）。
pub fn status() -> ClipStatus {
    let dir = model_dir();
    let disabled = is_disabled();
    let downloaded = files_ready_in(&dir);
    let (loaded, error) = {
        let state = STATE.read().unwrap_or_else(|e| e.into_inner());
        (state.loaded.is_some(), state.error.clone())
    };
    let state = if disabled {
        "disabled"
    } else if loaded {
        "loaded"
    } else if let Some(_err) = error.as_deref() {
        "error"
    } else if downloaded {
        "ready"
    } else {
        "not_downloaded"
    };
    ClipStatus {
        state,
        model_id: CLIP_MODEL_ID.to_string(),
        model_dir: dir.to_string_lossy().to_string(),
        downloaded,
        loaded,
        disabled,
        disk_bytes: disk_usage_in(&dir),
        expected_disk_bytes: CLIP_WEIGHTS_BYTES + 2_300_000,
        ram_estimate_mb: CLIP_ESTIMATED_RAM_MB,
        message: error,
    }
}

/// 卸载已加载模型（释放内存），不删除磁盘文件。
pub fn unload() {
    let mut state = STATE.write().unwrap_or_else(|e| e.into_inner());
    state.loaded = None;
}

/// 清除失败缓存，使下一次调用重新尝试加载。
///
/// 下载完成 / 删除模型 / 重新启用后必须调用，否则一次失败会永久缓存。
pub fn reset_error() {
    let mut state = STATE.write().unwrap_or_else(|e| e.into_inner());
    state.error = None;
}

/// 取（必要时加载）编码器。失败结果会被缓存，直到 [`reset_error`]。
pub fn get_or_load() -> Result<Arc<ClipEncoder>, String> {
    if is_disabled() {
        return Err("视觉模型已被禁用（可在维护页重新启用）".to_string());
    }
    {
        let state = STATE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(encoder) = state.loaded.as_ref() {
            return Ok(Arc::clone(encoder));
        }
        if let Some(err) = state.error.as_ref() {
            return Err(err.clone());
        }
    }

    let _guard = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 双重检查：等锁期间可能已被另一个线程加载/记录失败
    {
        let state = STATE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(encoder) = state.loaded.as_ref() {
            return Ok(Arc::clone(encoder));
        }
        if let Some(err) = state.error.as_ref() {
            return Err(err.clone());
        }
    }

    match ClipEncoder::load() {
        Ok(encoder) => {
            let encoder = Arc::new(encoder);
            let mut state = STATE.write().unwrap_or_else(|e| e.into_inner());
            // v0.11.7 审查修复（P1）：加载耗时数秒，期间用户可能点了"禁用"。
            // `set_disabled` 先置 DISABLED 再 `unload()`；若此处不复查，
            // 加载线程会把 `loaded` 写回，禁用后仍常驻约 1 GB 且再无路径卸载。
            // 复查与写入必须在同一把写锁内：`unload()` 也持该锁，二者必有先后。
            if is_disabled() {
                return Err("视觉模型已被禁用（可在维护页重新启用）".to_string());
            }
            state.loaded = Some(Arc::clone(&encoder));
            state.error = None;
            Ok(encoder)
        }
        Err(err) => {
            let mut state = STATE.write().unwrap_or_else(|e| e.into_inner());
            state.error = Some(err.clone());
            Err(err)
        }
    }
}

/// 编码器是否可用（已加载或可加载；不触发实际加载）。
pub fn is_available() -> bool {
    if is_disabled() {
        return false;
    }
    {
        let state = STATE.read().unwrap_or_else(|e| e.into_inner());
        if state.loaded.is_some() {
            return true;
        }
    }
    files_ready_in(&model_dir())
}

/// CLIP 编码器（文本塔 + 视觉塔）。
pub struct ClipEncoder {
    model: ClipModel,
    tokenizer: Tokenizer,
    device: Device,
}

impl ClipEncoder {
    /// 从本地模型目录加载。**不下载**：文件缺失时直接报错并提示去维护页下载。
    pub fn load() -> Result<Self, String> {
        let dir = model_dir();
        if !files_ready_in(&dir) {
            return Err(format!(
                "视觉模型未下载或文件不完整：{}（可在「维护 → 视觉模型」下载）",
                dir.display()
            ));
        }
        let tokenizer = Tokenizer::from_file(dir.join(CLIP_TOKENIZER_FILE))
            .map_err(|e| format!("加载 CLIP 分词器失败: {e}"))?;

        let device = Device::cuda_if_available(0).unwrap_or(Device::Cpu);
        let weights = candle_core::safetensors::load(dir.join(CLIP_WEIGHTS_FILE), &device)
            .map_err(|e| format!("加载 CLIP 权重失败: {e}"))?;
        let vb = VarBuilder::from_tensors(weights, DType::F32, &device);
        let model = ClipModel::new(vb, &ClipConfig::vit_base_patch32())
            .map_err(|e| format!("构建 CLIP 模型失败: {e}"))?;
        Ok(Self {
            model,
            tokenizer,
            device,
        })
    }

    /// 文本 → 归一化向量（512 维）。
    pub fn encode_text(&self, text: &str) -> Result<Vec<f32>, String> {
        let mut ids = self
            .tokenizer
            .encode(text, true)
            .map_err(|e| format!("CLIP 分词失败: {e}"))?
            .get_ids()
            .to_vec();
        ids.truncate(CLIP_MAX_TOKENS);
        while ids.len() < CLIP_MAX_TOKENS {
            ids.push(CLIP_PAD_TOKEN_ID);
        }
        let input = Tensor::new(ids.as_slice(), &self.device)
            .and_then(|t| t.reshape((1, CLIP_MAX_TOKENS)))
            .map_err(|e| format!("构造 CLIP 文本张量失败: {e}"))?;
        let features = self
            .model
            .get_text_features(&input)
            .map_err(|e| format!("CLIP 文本前向失败: {e}"))?;
        normalize_to_vec(features)
    }

    /// 图片文件 → 归一化向量（512 维）。
    pub fn encode_image(&self, path: &Path) -> Result<Vec<f32>, String> {
        let tensor = preprocess_image(path, &self.device)?;
        let features = self
            .model
            .get_image_features(&tensor)
            .map_err(|e| format!("CLIP 图片前向失败: {e}"))?;
        normalize_to_vec(features)
    }
}

/// 图片预处理：短边缩放到 224 → 中心裁剪 224×224 → RGB → CLIP 均值/方差归一化。
///
/// 解码前显式设置 [`image::Limits`]：资产上传上限是 10 MiB，但**压缩比可以极高**
/// （例如几百 KB 的 PNG 解压成 5 万 × 5 万像素，解码后需数十 GB 内存）。
/// 若不限制，一张恶意/异常图片就能把 sidecar 打爆。限制按真实照片留足余量：
/// 16384 边长 + 256 MiB 解码分配，远超 224 推理需求，又足以拦住解压炸弹。
pub(crate) fn preprocess_image(path: &Path, device: &Device) -> Result<Tensor, String> {
    let mut reader = image::ImageReader::open(path).map_err(|e| format!("打开图片失败: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|e| format!("解码图片失败（或超出尺寸/内存限制）: {e}"))?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err("图片尺寸为 0".to_string());
    }
    let side = CLIP_IMAGE_SIZE as u32;
    let scale = side as f32 / width.min(height) as f32;
    let resized_w = ((width as f32 * scale).round() as u32).max(side);
    let resized_h = ((height as f32 * scale).round() as u32).max(side);
    let resized = image
        .resize_exact(resized_w, resized_h, image::imageops::FilterType::Lanczos3)
        .to_rgb8();
    let x0 = (resized_w - side) / 2;
    let y0 = (resized_h - side) / 2;
    let cropped = image::imageops::crop_imm(&resized, x0, y0, side, side).to_image();

    let mut data = vec![0f32; 3 * CLIP_IMAGE_SIZE * CLIP_IMAGE_SIZE];
    for (x, y, pixel) in cropped.enumerate_pixels() {
        let idx = (y as usize) * CLIP_IMAGE_SIZE + (x as usize);
        for c in 0..3 {
            let value = pixel[c] as f32 / 255.0;
            data[c * CLIP_IMAGE_SIZE * CLIP_IMAGE_SIZE + idx] =
                (value - CLIP_MEAN[c]) / CLIP_STD[c];
        }
    }
    Tensor::from_vec(data, (1, 3, CLIP_IMAGE_SIZE, CLIP_IMAGE_SIZE), device)
        .map_err(|e| format!("构造 CLIP 图片张量失败: {e}"))
}

/// L2 归一化并转 `Vec<f32>`。
fn normalize_to_vec(features: Tensor) -> Result<Vec<f32>, String> {
    let features = features
        .squeeze(0)
        .map_err(|e| format!("CLIP 输出维度异常: {e}"))?;
    let norm = features
        .sqr()
        .and_then(|t| t.sum_all())
        .and_then(|t| t.sqrt())
        .map_err(|e| format!("CLIP 归一化失败: {e}"))?
        .to_scalar::<f32>()
        .map_err(|e| format!("CLIP 归一化取值失败: {e}"))?;
    let denom = if norm > 1e-12 { norm } else { 1.0 };
    let normalized = (features / denom as f64).map_err(|e| format!("CLIP 向量归一化失败: {e}"))?;
    normalized
        .to_vec1::<f32>()
        .map_err(|e| format!("CLIP 向量取值失败: {e}"))
}

/// 余弦相似度（委托 [`crate::vector_math::cosine`]，保证与检索路径同一实现）。
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    crate::vector_math::cosine(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_handles_degenerate_inputs() {
        assert_eq!(cosine(&[], &[]), 0.0);
        assert_eq!(cosine(&[1.0], &[1.0, 2.0]), 0.0);
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
    }

    #[test]
    fn files_ready_rejects_missing_and_partial() {
        let dir = std::env::temp_dir().join(format!(
            "lrc_clip_files_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!files_ready_in(&dir), "空目录必须判定为未下载");

        // 写入一个大小不符的权重：必须仍判为未就绪（防止半截下载被当成可用）
        std::fs::write(dir.join(CLIP_WEIGHTS_FILE), b"partial").unwrap();
        std::fs::write(dir.join(CLIP_TOKENIZER_FILE), b"{}").unwrap();
        assert!(!files_ready_in(&dir), "半截权重必须判定为未就绪");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preprocess_rejects_non_image() {
        let dir = std::env::temp_dir().join(format!(
            "lrc_clip_img_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.png");
        std::fs::write(&path, b"not an image").unwrap();
        let device = Device::Cpu;
        assert!(preprocess_image(&path, &device).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 预处理输出形状与归一化范围（不依赖模型权重）
    #[test]
    fn preprocess_produces_normalized_chw_tensor() {
        let dir = std::env::temp_dir().join(format!(
            "lrc_clip_tensor_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("solid.png");
        // 8×4 纯白 PNG（由 image 编码，避免手写字节出错）
        let img = image::RgbImage::from_pixel(8, 4, image::Rgb([255, 255, 255]));
        img.save(&path).expect("生成测试图片");
        let device = Device::Cpu;
        let tensor = preprocess_image(&path, &device).expect("预处理应成功");
        assert_eq!(tensor.dims(), &[1, 3, CLIP_IMAGE_SIZE, CLIP_IMAGE_SIZE]);
        let values = tensor.flatten_all().unwrap().to_vec1::<f32>().unwrap();
        // 纯白像素归一化后为 (1 - mean) / std，均为有限值
        assert!(values.iter().all(|v| v.is_finite()));
        assert!(values.iter().any(|v| *v > 1.0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
