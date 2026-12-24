//! Image-quality metrics for decode-output checks: peak signal-to-noise
//! ratio over raw 8-bit pixel buffers (any layout, both slices must be the
//! same size; the metric is layout-independent). Ported unchanged from the
//! phase 0 `media-loop` spike (`imgutil.rs`); the round-trip quality test
//! needs it.

/// PSNR in dB between two equally sized 8-bit buffers:
/// `10 x log10(255^2 / MSE)`, with MSE over all bytes (all channels, all
/// planes). Identical buffers carry no error, so the ratio is infinite.
pub fn psnr_db(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len(), "PSNR needs equal-size buffers");
    if a == b {
        return f64::INFINITY;
    }
    let sum_sq = a
        .iter()
        .zip(b.iter())
        .map(|(x, y)| {
            let d = i64::from(*x) - i64::from(*y);
            (d * d) as f64
        })
        .sum::<f64>();
    let mse = sum_sq / a.len() as f64;
    10.0 * (255.0 * 255.0 / mse).log10()
}

#[test]
fn psnr_of_known_difference() {
    // Constant buffers differing by exactly 10 levels: MSE = 100, so
    // PSNR = 10 x log10(255^2 / 100) = 28.13 dB. (The plan's sketch said
    // 18.13, which no standard PSNR definition produces for this input.)
    let a = vec![100u8; 256];
    let b = vec![110u8; 256];
    assert!((psnr_db(&a, &b) - 28.13).abs() < 0.05);
    assert!(psnr_db(&a, &a).is_infinite());
}
