//! Android `ComponentCallbacks2.onTrimMemory` / `onLowMemory` level classification.
//!
//! Android 14 (API 34) deprecated `TRIM_MEMORY_RUNNING_*`, `TRIM_MEMORY_MODERATE`,
//! `TRIM_MEMORY_COMPLETE`, and `onLowMemory()` in favor of `TRIM_MEMORY_UI_HIDDEN` (20) and
//! `TRIM_MEMORY_BACKGROUND` (40), while pre-API 34 releases still deliver the full ladder.
//! Classifying raw integer levels here handles every API level without depending on deprecated
//! Android SDK symbols at compile time.

/// `ComponentCallbacks2.TRIM_MEMORY_RUNNING_MODERATE` (pre-API 34).
pub(crate) const TRIM_MEMORY_RUNNING_MODERATE: i32 = 5;
/// `ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW` (pre-API 34).
pub(crate) const TRIM_MEMORY_RUNNING_LOW: i32 = 10;
/// `ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL` (pre-API 34).
pub(crate) const TRIM_MEMORY_RUNNING_CRITICAL: i32 = 15;
/// `ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN` (API 14+, active on API 34+).
pub(crate) const TRIM_MEMORY_UI_HIDDEN: i32 = 20;
/// `ComponentCallbacks2.TRIM_MEMORY_BACKGROUND` (API 14+, active on API 34+).
pub(crate) const TRIM_MEMORY_BACKGROUND: i32 = 40;
/// `ComponentCallbacks2.TRIM_MEMORY_MODERATE` (pre-API 34).
#[cfg(test)]
pub(crate) const TRIM_MEMORY_MODERATE: i32 = 60;
/// `ComponentCallbacks2.TRIM_MEMORY_COMPLETE` (pre-API 34; also used for `onLowMemory()`).
#[cfg(test)]
pub(crate) const TRIM_MEMORY_COMPLETE: i32 = 80;

/// Cache reclamation and app-callback action selected for one Android `onTrimMemory(level)`
/// notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrimMemoryAction {
    /// Mild foreground pressure (`TRIM_MEMORY_RUNNING_MODERATE`, `5..10`): soft trim of
    /// unused runtime and GPU scratch caches (`trim_unused`), preserving visible screen caches
    /// and skipping `on_rest` / `on_memory_warning`.
    Soft,
    /// Elevated foreground pressure (`TRIM_MEMORY_RUNNING_LOW`, `10..15`): visible idle rest
    /// (`all: false`, `on_rest`), keeping visible images/glyphs resident and avoiding
    /// `on_memory_warning` spam.
    Rest,
    /// App UI hidden (`TRIM_MEMORY_UI_HIDDEN`, `20..40`): full unseen cache release
    /// (`all: true`, `on_rest`) matching iOS backgrounding, without firing
    /// `on_memory_warning`.
    UiHidden,
    /// Critical foreground pressure (`TRIM_MEMORY_RUNNING_CRITICAL`, `15..20`) or background /
    /// system memory pressure (`TRIM_MEMORY_BACKGROUND` `40+`, `TRIM_MEMORY_MODERATE` `60`,
    /// `TRIM_MEMORY_COMPLETE` `80`, and `onLowMemory()`): full cache release (`all: true`),
    /// `on_rest`, and `App::on_memory_warning`.
    Pressure,
}

impl TrimMemoryAction {
    /// Whether this action releases all GPU/image/text caches (`drop_images`, `give_back(true)`,
    /// and `trim_uploads`).
    #[inline]
    pub(crate) const fn release_all(self) -> bool {
        matches!(self, Self::UiHidden | Self::Pressure)
    }

    /// Whether this action invokes `App::on_rest` after Rune's cache trim.
    #[inline]
    pub(crate) const fn invoke_on_rest(self) -> bool {
        matches!(self, Self::Rest | Self::UiHidden | Self::Pressure)
    }

    /// Whether this action invokes `App::on_memory_warning` after Rune's cache trim and
    /// `on_rest`.
    #[inline]
    pub(crate) const fn invoke_memory_warning(self) -> bool {
        matches!(self, Self::Pressure)
    }
}

/// Classifies a raw Android `ComponentCallbacks2.onTrimMemory(level)` value into the Rune trim
/// action to perform, or `None` for non-positive / below-`RUNNING_MODERATE` levels.
pub(crate) const fn classify_trim_memory(level: i32) -> Option<TrimMemoryAction> {
    if level < TRIM_MEMORY_RUNNING_MODERATE {
        None
    } else if level < TRIM_MEMORY_RUNNING_LOW {
        Some(TrimMemoryAction::Soft)
    } else if level < TRIM_MEMORY_RUNNING_CRITICAL {
        Some(TrimMemoryAction::Rest)
    } else if level < TRIM_MEMORY_UI_HIDDEN {
        Some(TrimMemoryAction::Pressure)
    } else if level < TRIM_MEMORY_BACKGROUND {
        Some(TrimMemoryAction::UiHidden)
    } else {
        Some(TrimMemoryAction::Pressure)
    }
}
