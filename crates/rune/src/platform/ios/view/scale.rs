//! Pure display-scale resolution helpers for `RuneView`.
//!
//! UIKit leaves `contentScaleFactor` at `1.0` on `CAMetalLayer`-backed `UIView` subclasses that
//! do not override `-drawRect:`. This module lives separately from `uiview.rs` so scale priority,
//! clamping, invalid-value fallbacks, and display-change notification rules compile and run in
//! deterministic host unit tests on every platform.

use crate::platform::ios::insets;

/// Minimum delta between two backing scale factors treated as a real scale change.
///
/// Avoids redundant `setContentScaleFactor:` / `setContentsScale:` writes from `CGFloat` <-> `f32`
/// rounding while still catching every meaningful fractional or integer display scale change.
const SCALE_EPSILON: f32 = 1e-4;

/// Raw scale candidates sampled from a `RuneView` and its `UIWindow` on UIKit's main thread.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct DisplayScaleInputs {
    /// `window.windowScene.screen.scale` (preferred on iOS 13+ scene-based windows).
    pub(super) window_scene_screen: Option<f32>,
    /// `window.screen.scale` (fallback for legacy non-scene `UIWindow` instances).
    pub(super) window_screen: Option<f32>,
    /// `view.traitCollection.displayScale` (`0.0` means unspecified in UIKit).
    pub(super) trait_display: Option<f32>,
    /// `view.contentScaleFactor` currently set on the view.
    pub(super) current_content: Option<f32>,
}

/// Returns `true` when `scale` is a finite, strictly positive candidate.
#[inline]
fn is_valid_candidate(scale: f32) -> bool {
    scale.is_finite() && scale > 0.0
}

/// Resolves the authoritative backing scale factor for a `RuneView`, sanitized to
/// `insets::MIN_SCALE..=insets::MAX_SCALE`.
///
/// Priority order:
/// 1. `window.windowScene.screen.scale` (avoids deprecated `UIScreen.mainScreen`)
/// 2. `window.screen.scale`
/// 3. `view.traitCollection.displayScale` (`0.0` is unspecified in UIKit and skipped)
/// 4. `view.contentScaleFactor` (preserves pre-set or last-known scale while detached)
/// 5. `1.0` fallback
///
/// Any `None`, non-finite (`NaN`, `±inf`), or `<= 0.0` candidate is skipped so the next valid
/// source wins.
#[inline]
pub(super) fn resolve_display_scale(inputs: DisplayScaleInputs) -> f32 {
    let candidates = [
        inputs.window_scene_screen,
        inputs.window_screen,
        inputs.trait_display,
        inputs.current_content,
    ];
    for candidate in candidates.into_iter().flatten() {
        if is_valid_candidate(candidate) {
            return insets::sanitize_scale(candidate);
        }
    }
    1.0
}

/// Returns `true` when `current` is invalid (non-finite or `<= 0.0`) or differs from `target`
/// beyond [`SCALE_EPSILON`].
#[inline]
pub(super) fn scale_differs(current: f32, target: f32) -> bool {
    !is_valid_candidate(current) || (current - target).abs() > SCALE_EPSILON
}

/// Returns `true` when `traitCollectionDidChange:` should dispatch `Event::LayoutChanged` to
/// update the Metal drawable and layout scale for an attached `RuneView`.
///
/// Non-finite or non-positive `previous_trait_scale` values (including UIKit's `0.0` unspecified
/// sentinel) are ignored so initial or unrelated trait updates (such as dark mode or Dynamic Type)
/// do not emit spurious resize events when the view, layer, and surface already match `resolved`.
#[inline]
pub(super) fn should_notify_scale_change(
    view_or_layer_updated: bool,
    previous_trait_scale: Option<f32>,
    attached_surface_scale: Option<f32>,
    resolved: f32,
) -> bool {
    if view_or_layer_updated {
        return true;
    }
    if let Some(prev) = previous_trait_scale
        && is_valid_candidate(prev)
        && scale_differs(insets::sanitize_scale(prev), resolved)
    {
        return true;
    }
    if let Some(attached) = attached_surface_scale
        && scale_differs(attached, resolved)
    {
        return true;
    }
    false
}
