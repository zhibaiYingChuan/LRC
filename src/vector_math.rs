//! ============================================================
//! 许可证: Apache 2.0
//! 本文件提供轻量向量运算，属于公开层 (Layer 1)。
//! ============================================================
//!
//! 为什么单独成模块：多模态检索（`memory_store`）与 CLIP 编码器
//! （`clip_encoder`，仅 ml feature）都需要余弦相似度。若把实现放在
//! `clip_encoder` 里，非 ml 构建的检索路径就得写一个返回 0 的桩
//! （会导致"带向量但非 ml 构建"的数据永远匹配不上，且测试口径分裂）。
//! 放在无 feature 门控的 Layer 1，两条路径共用同一实现。

/// 余弦相似度。
///
/// 维度不一致、空向量、零向量都返回 0.0（不 panic、不产生 NaN）。
/// 两侧已 L2 归一化时等价于点积，但本函数仍做完整计算以容忍未归一化输入。
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        dot / denom
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_degenerate_inputs() {
        assert_eq!(cosine(&[], &[]), 0.0);
        assert_eq!(cosine(&[1.0], &[1.0, 2.0]), 0.0);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
    }
}
