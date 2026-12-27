//! Android `reduced_motion` and `increased_contrast` preference decoders and atomic caches.

use std::sync::atomic::{AtomicBool, Ordering};

/// Minimum `UiModeManager.getContrast()` level (API 34+, range `-1.0..=1.0`, where `0.0` is
/// standard, `0.5` is medium, and `1.0` is high) that maps to `Cx::system_increased_contrast()`.
#[doc(hidden)] pub const ANDROID_CONTRAST_THRESHOLD: f32 = 0.5;

/// Maps Android's `Settings.Global.ANIMATOR_DURATION_SCALE` and API 33+
/// `ValueAnimator.areAnimatorsEnabled()` to Rune's `reduced_motion` preference.
///
/// Reduced motion is on when either:
/// - `animator_duration_scale` is `Some(scale)` with `scale == 0.0` (matching both `0.0` and
///   `-0.0`, while `NaN`, `0.5`, `1.0`, and infinities return `false`), or
/// - `animators_enabled` is `Some(false)` (`!ValueAnimator.areAnimatorsEnabled()` on API 33+).
#[doc(hidden)] pub fn android_animator_scale_is_reduced(
    animator_duration_scale: Option<f32>,
    animators_enabled: Option<bool>,
) -> bool {
    animator_duration_scale.is_some_and(|scale| scale == 0.0)
        || animators_enabled == Some(false)
}

/// Maps Android's `Settings.Secure` `high_text_contrast_enabled` flag and API 34+
/// `UiModeManager.getContrast()` level to Rune's `increased_contrast` preference.
///
/// Increased contrast is on when either:
/// - `high_text_contrast_enabled` is `true`, or
/// - `ui_mode_contrast` is `Some(level)` with `level.is_finite() && level >= 0.5`.
#[doc(hidden)] pub fn android_contrast_is_increased(
    high_text_contrast_enabled: bool,
    ui_mode_contrast: Option<f32>,
) -> bool {
    high_text_contrast_enabled
        || ui_mode_contrast
            .is_some_and(|level| level.is_finite() && level >= ANDROID_CONTRAST_THRESHOLD)
}

static ANDROID_REDUCED_MOTION: AtomicBool = AtomicBool::new(false);
static ANDROID_INCREASED_CONTRAST: AtomicBool = AtomicBool::new(false);
static ANDROID_SCREEN_READER: AtomicBool = AtomicBool::new(false);

/// Updates Android's cached `reduced_motion` flag pushed from `dev.rune.RuneView`.
#[doc(hidden)] pub fn set_android_reduced_motion(reduced: bool) {
    ANDROID_REDUCED_MOTION.store(reduced, Ordering::Relaxed);
}

/// Reads Android's cached `reduced_motion` flag pushed from `dev.rune.RuneView`.
#[doc(hidden)] pub fn read_android_reduced_motion() -> bool {
    ANDROID_REDUCED_MOTION.load(Ordering::Relaxed)
}

/// Updates Android's cached `increased_contrast` flag pushed from `dev.rune.RuneView`.
#[doc(hidden)] pub fn set_android_increased_contrast(increased: bool) {
    ANDROID_INCREASED_CONTRAST.store(increased, Ordering::Relaxed);
}

/// Reads Android's cached `increased_contrast` flag pushed from `dev.rune.RuneView`.
#[doc(hidden)] pub fn read_android_increased_contrast() -> bool {
    ANDROID_INCREASED_CONTRAST.load(Ordering::Relaxed)
}

/// Updates Android's cached screen-reader flag (`AccessibilityManager.isTouchExplorationEnabled`)
/// pushed from `dev.rune.RuneView`.
#[doc(hidden)] pub fn set_android_screen_reader(active: bool) {
    ANDROID_SCREEN_READER.store(active, Ordering::Relaxed);
}

/// Reads Android's cached screen-reader flag (`AccessibilityManager.isTouchExplorationEnabled`)
/// pushed from `dev.rune.RuneView`.
#[doc(hidden)] pub fn read_android_screen_reader() -> bool {
    ANDROID_SCREEN_READER.load(Ordering::Relaxed)
}
