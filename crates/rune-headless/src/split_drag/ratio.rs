use super::{nonneg, normalize_bounds};

/// Clamps finite `value` into `[min, max.max(min)]` (`max` may be `+inf`).
pub fn clamp_value(value: f32, min: f32, max: f32) -> Option<f32> {
    let (lo, hi) = normalize_bounds(min, max)?;
    value.is_finite().then(|| value.clamp(lo, hi))
}

/// Snaps `value` to the nearest finite detent in `detents` lying within `[min, max.max(min)]` and
/// within `threshold` of `value` (inclusive). Ties keep the earlier detent. Returns `value`
/// unchanged when `value` is non-finite, `threshold` is non-finite or `<= 0.0`, bounds are
/// invalid, or no detent is within range.
pub fn snap_value(value: f32, detents: &[f32], threshold: f32, min: f32, max: f32) -> f32 {
    let thresh = nonneg(threshold);
    if !value.is_finite() || thresh == 0.0 || detents.is_empty() {
        return value;
    }
    let Some((lo, hi)) = normalize_bounds(min, max) else {
        return value;
    };
    let mut best: Option<(f32, f32)> = None;
    for &d in detents {
        if !d.is_finite() || d < lo || d > hi {
            continue;
        }
        let dist = (value - d).abs();
        if dist <= thresh && best.is_none_or(|(_, best_dist)| dist < best_dist) {
            best = Some((d, dist));
        }
    }
    best.map_or(value, |(d, _)| d)
}

/// Inclusive ratio bounds `(min, max)` in `0.0..=1.0` for `available` points and per-side minima.
pub fn ratio_bounds(available: f32, min_first: f32, min_second: f32) -> (f32, f32) {
    if !available.is_finite() || available <= 0.0 {
        return (0.0, 1.0);
    }
    let (mf, ms) = (nonneg(min_first), nonneg(min_second));
    let sum = mf + ms;
    if sum >= available {
        let mid = if !sum.is_finite() {
            (f64::from(mf) / (f64::from(mf) + f64::from(ms))) as f32
        } else if sum > 0.0 {
            (mf / sum).clamp(0.0, 1.0)
        } else {
            0.5
        };
        return (mid, mid);
    }
    let lo = (mf / available).clamp(0.0, 1.0);
    (lo, (1.0 - ms / available).clamp(lo, 1.0))
}

/// Clamps `ratio` into [`ratio_bounds`]`(available, min_first, min_second)` (`NaN`/inf -> `0.5`).
pub fn clamp_ratio(ratio: f32, available: f32, min_first: f32, min_second: f32) -> f32 {
    let r = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let (lo, hi) = ratio_bounds(available, min_first, min_second);
    r.clamp(lo, hi)
}
