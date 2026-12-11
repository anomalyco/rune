//! Packed Android `androidx.window.layout.FoldingFeature` decoder.

use super::{px_to_dp, sanitize_scale};

/// Stride (number of `i32` slots) per feature in `RuneView.nativeDisplayFeatures`:
/// `[left, top, right, bottom, type, state]`.
pub(crate) const DISPLAY_FEATURE_STRIDE: usize = 6;

pub(crate) const ANDROID_FOLD_TYPE_FOLD: i32 = 1;
pub(crate) const ANDROID_FOLD_TYPE_HINGE: i32 = 2;
pub(crate) const ANDROID_FOLD_STATE_FLAT: i32 = 1;
pub(crate) const ANDROID_FOLD_STATE_HALF_OPENED: i32 = 2;

/// Decodes packed physical-pixel `FoldingFeature` tuples (`[left, top, right, bottom, type, state]`)
/// into logical-dp [`DisplayFeature`]s. Unknown types/states, inverted rects, and degenerate
/// zero-area point rects (`width == 0 && height == 0`) are skipped; zero-width vertical folds and
/// zero-height horizontal folds are preserved.
pub(crate) fn decode_display_features(packed: &[i32], scale: f32) -> Vec<crate::DisplayFeature> {
    let scale = sanitize_scale(scale);
    let mut out = Vec::with_capacity(packed.len() / DISPLAY_FEATURE_STRIDE);
    for chunk in packed.chunks_exact(DISPLAY_FEATURE_STRIDE) {
        let kind = match chunk[4] {
            ANDROID_FOLD_TYPE_FOLD => crate::DisplayFeatureKind::Fold,
            ANDROID_FOLD_TYPE_HINGE => crate::DisplayFeatureKind::Hinge,
            _ => continue,
        };
        let state = match chunk[5] {
            ANDROID_FOLD_STATE_FLAT => crate::DisplayFeatureState::Flat,
            ANDROID_FOLD_STATE_HALF_OPENED => crate::DisplayFeatureState::HalfOpened,
            _ => continue,
        };
        let (left, top, right, bottom) = (chunk[0], chunk[1], chunk[2], chunk[3]);
        if right < left || bottom < top {
            continue;
        }
        let l = px_to_dp(left, scale);
        let t = px_to_dp(top, scale);
        let r = px_to_dp(right, scale);
        let b = px_to_dp(bottom, scale);
        if r <= l && b <= t {
            continue;
        }
        out.push(crate::DisplayFeature::from_edges(l, t, r, b, kind, state));
    }
    out
}
