//! Foldable and dual-screen display features exposed on [`Cx::display_features`].
//!
//! Models physical creases and hinges reported by the host platform (for example Android's
//! `androidx.window.extensions.layout.FoldingFeature`). On non-foldable devices, desktop hosts
//! without `RUNE_DISPLAY_FEATURES`, iOS (until Apple ships a foldable UIKit API), and web,
//! [`Cx::display_features`] returns an empty slice with zero heap allocation.

use super::*;

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
use std::sync::OnceLock;

/// Environment variable that seeds desktop preview display features when a host or test has not
/// called [`Runtime::set_display_features`](crate::Runtime::set_display_features).
///
/// Format: semicolon-separated entries of `<kind>,<orientation>,<state>,<x>,<y>,<width>,<height>`
/// in logical window points, for example:
/// `RUNE_DISPLAY_FEATURES="fold,vertical,half-opened,400,0,0,800"`.
pub const DISPLAY_FEATURES_ENV: &str = "RUNE_DISPLAY_FEATURES";

/// Physical construction of a [`DisplayFeature`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DisplayFeatureKind {
    /// A continuous flexible display crease with no physical gap between halves
    /// (Android `FoldingFeature.TYPE_FOLD`).
    Fold,
    /// A physical hinge separating two display panels
    /// (Android `FoldingFeature.TYPE_HINGE`).
    Hinge,
}

/// Axis along which a [`DisplayFeature`] crease or hinge runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DisplayFeatureOrientation {
    /// Runs top-to-bottom, dividing the window into left and right panes (book posture).
    Vertical,
    /// Runs left-to-right, dividing the window into top and bottom panes (table-top posture).
    Horizontal,
}

/// Current fold posture of a [`DisplayFeature`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DisplayFeatureState {
    /// The display is completely open and flat (Android `FoldingFeature.STATE_FLAT`).
    Flat,
    /// The display is folded at an intermediate angle (Android `FoldingFeature.STATE_HALF_OPENED`).
    HalfOpened,
}

/// Whether a [`DisplayFeature`] hides pixels drawn inside its [`DisplayFeature::bounds`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DisplayFeatureOcclusion {
    /// Content drawn across `bounds` remains visible (typical for a zero-width flexible crease).
    None,
    /// The feature physically obscures content drawn inside `bounds`.
    Full,
}

/// A foldable display crease or physical hinge reported by the host platform.
///
/// Returned as `&[DisplayFeature]` from [`Cx::display_features`] and supplied by hosts or headless
/// tests via [`Runtime::set_display_features`](crate::Runtime::set_display_features).
///
/// ```
/// use rune::{
///     DisplayFeature, DisplayFeatureKind, DisplayFeatureOcclusion,
///     DisplayFeatureOrientation, DisplayFeatureState,
/// };
///
/// let crease = DisplayFeature::fold(
///     [400.0, 0.0, 0.0, 800.0],
///     DisplayFeatureOrientation::Vertical,
///     DisplayFeatureState::HalfOpened,
/// );
/// assert!(crease.is_book());
/// assert!(crease.is_separating());
/// assert_eq!(crease.occlusion, DisplayFeatureOcclusion::None);
/// assert_eq!(crease.kind, DisplayFeatureKind::Fold);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct DisplayFeature {
    /// Bounding rectangle `[x, y, width, height]` in logical points relative to the window's
    /// top-left origin. Non-finite or negative values sanitize to `0.0`.
    pub bounds: [f32; 4],
    /// Physical construction of the feature (`Fold` or `Hinge`).
    pub kind: DisplayFeatureKind,
    /// Axis along which the crease or hinge runs (`Vertical` or `Horizontal`).
    pub orientation: DisplayFeatureOrientation,
    /// Current posture (`Flat` or `HalfOpened`).
    pub state: DisplayFeatureState,
    /// Whether pixels inside [`Self::bounds`] are hidden from the user.
    pub occlusion: DisplayFeatureOcclusion,
    /// Whether the feature separates the window into two distinct logical areas (always `true` for
    /// [`DisplayFeatureKind::Hinge`] and for [`DisplayFeatureState::HalfOpened`] folds by default).
    pub separating: bool,
}

#[inline]
pub(crate) fn sanitize_nonneg(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn sanitize_bounds(bounds: [f32; 4]) -> [f32; 4] {
    [
        sanitize_nonneg(bounds[0]),
        sanitize_nonneg(bounds[1]),
        sanitize_nonneg(bounds[2]),
        sanitize_nonneg(bounds[3]),
    ]
}

#[inline]
fn default_occlusion(bounds: [f32; 4]) -> DisplayFeatureOcclusion {
    if bounds[2] == 0.0 || bounds[3] == 0.0 {
        DisplayFeatureOcclusion::None
    } else {
        DisplayFeatureOcclusion::Full
    }
}

#[inline]
fn default_separating(kind: DisplayFeatureKind, state: DisplayFeatureState) -> bool {
    matches!(kind, DisplayFeatureKind::Hinge) || matches!(state, DisplayFeatureState::HalfOpened)
}

impl DisplayFeature {
    /// Creates a display feature with sanitized logical `[x, y, width, height]` bounds and
    /// standard occlusion/separation flags matching Jetpack WindowManager's `FoldingFeature`
    /// (`Occlusion::None` when width or height is `0`, `Full` otherwise; `separating` when `Hinge`
    /// or `HalfOpened`).
    pub fn new(
        bounds: [f32; 4],
        kind: DisplayFeatureKind,
        orientation: DisplayFeatureOrientation,
        state: DisplayFeatureState,
    ) -> Self {
        let bounds = sanitize_bounds(bounds);
        Self {
            bounds,
            kind,
            orientation,
            state,
            occlusion: default_occlusion(bounds),
            separating: default_separating(kind, state),
        }
    }

    /// Creates a [`DisplayFeatureKind::Fold`] feature with sanitized logical bounds.
    #[inline]
    pub fn fold(
        bounds: [f32; 4],
        orientation: DisplayFeatureOrientation,
        state: DisplayFeatureState,
    ) -> Self {
        Self::new(bounds, DisplayFeatureKind::Fold, orientation, state)
    }

    /// Creates a [`DisplayFeatureKind::Hinge`] feature with sanitized logical bounds.
    #[inline]
    pub fn hinge(
        bounds: [f32; 4],
        orientation: DisplayFeatureOrientation,
        state: DisplayFeatureState,
    ) -> Self {
        Self::new(bounds, DisplayFeatureKind::Hinge, orientation, state)
    }

    /// Builds a display feature from window-relative `[left, top, right, bottom]` logical edges,
    /// inferring [`DisplayFeatureOrientation::Horizontal`] when `width > height` and
    /// [`DisplayFeatureOrientation::Vertical`] otherwise.
    pub fn from_edges(
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        kind: DisplayFeatureKind,
        state: DisplayFeatureState,
    ) -> Self {
        let l = sanitize_nonneg(left);
        let t = sanitize_nonneg(top);
        let r = sanitize_nonneg(right);
        let b = sanitize_nonneg(bottom);
        let w = (r - l).max(0.0);
        let h = (b - t).max(0.0);
        let orientation = if w > h {
            DisplayFeatureOrientation::Horizontal
        } else {
            DisplayFeatureOrientation::Vertical
        };
        Self::new([l, t, w, h], kind, orientation, state)
    }

    /// Overrides the feature's [`DisplayFeatureOcclusion`] mode.
    #[inline]
    pub const fn with_occlusion(mut self, occlusion: DisplayFeatureOcclusion) -> Self {
        self.occlusion = occlusion;
        self
    }

    /// Overrides whether the feature separates the window into two logical panes.
    #[inline]
    pub const fn with_separating(mut self, separating: bool) -> Self {
        self.separating = separating;
        self
    }

    /// Returns a copy with negative, `-0.0`, and non-finite coordinates clamped to `0.0`.
    #[inline]
    pub fn sanitized(mut self) -> Self {
        self.bounds = sanitize_bounds(self.bounds);
        self
    }

    /// Right edge (`x + width`) in logical window points.
    #[inline]
    pub fn right(&self) -> f32 { self.bounds[0] + self.bounds[2] }

    /// Bottom edge (`y + height`) in logical window points.
    #[inline]
    pub fn bottom(&self) -> f32 { self.bounds[1] + self.bounds[3] }

    /// Whether the feature hides pixels drawn inside [`Self::bounds`].
    #[inline]
    pub const fn is_occluding(&self) -> bool {
        matches!(self.occlusion, DisplayFeatureOcclusion::Full)
    }

    /// Whether the feature separates the window into two distinct logical areas.
    #[inline]
    pub const fn is_separating(&self) -> bool { self.separating }

    /// Whether the feature is currently [`DisplayFeatureState::Flat`].
    #[inline]
    pub const fn is_flat(&self) -> bool { matches!(self.state, DisplayFeatureState::Flat) }

    /// Whether the feature is currently [`DisplayFeatureState::HalfOpened`].
    #[inline]
    pub const fn is_half_opened(&self) -> bool {
        matches!(self.state, DisplayFeatureState::HalfOpened)
    }

    /// Whether the crease or hinge runs vertically (splitting left and right panes).
    #[inline]
    pub const fn is_vertical(&self) -> bool {
        matches!(self.orientation, DisplayFeatureOrientation::Vertical)
    }

    /// Whether the crease or hinge runs horizontally (splitting top and bottom panes).
    #[inline]
    pub const fn is_horizontal(&self) -> bool {
        matches!(self.orientation, DisplayFeatureOrientation::Horizontal)
    }

    /// Whether the device is in book posture (vertical fold, half-opened).
    #[inline]
    pub const fn is_book(&self) -> bool { self.is_vertical() && self.is_half_opened() }

    /// Whether the device is in table-top posture (horizontal fold, half-opened).
    #[inline]
    pub const fn is_tabletop(&self) -> bool { self.is_horizontal() && self.is_half_opened() }

    /// Parses a [`DISPLAY_FEATURES_ENV`] specification string into display features.
    ///
    /// Entries are separated by `;` and formatted as
    /// `<kind>,<orientation>,<state>,<x>,<y>,<width>,<height>` (case-insensitive; whitespace around
    /// tokens is ignored). Malformed entries or entries with non-finite / negative coordinates are
    /// skipped so preview overrides never panic.
    ///
    /// - `kind`: `fold` | `hinge`
    /// - `orientation`: `vertical` | `v` | `horizontal` | `h`
    /// - `state`: `flat` | `half-opened` | `half_opened` | `halfopened`
    pub fn parse_env(spec: &str) -> Vec<Self> {
        spec.split(';').filter_map(parse_env_entry).collect()
    }
}

fn parse_env_entry(entry: &str) -> Option<DisplayFeature> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.split(',').map(str::trim);
    let kind_tok = parts.next()?;
    let kind = if kind_tok.eq_ignore_ascii_case("fold") {
        DisplayFeatureKind::Fold
    } else if kind_tok.eq_ignore_ascii_case("hinge") {
        DisplayFeatureKind::Hinge
    } else {
        return None;
    };
    let orient_tok = parts.next()?;
    let orientation = if orient_tok.eq_ignore_ascii_case("vertical")
        || orient_tok.eq_ignore_ascii_case("v")
    {
        DisplayFeatureOrientation::Vertical
    } else if orient_tok.eq_ignore_ascii_case("horizontal")
        || orient_tok.eq_ignore_ascii_case("h")
    {
        DisplayFeatureOrientation::Horizontal
    } else {
        return None;
    };
    let state_tok = parts.next()?;
    let state = if state_tok.eq_ignore_ascii_case("flat") {
        DisplayFeatureState::Flat
    } else if state_tok.eq_ignore_ascii_case("half-opened")
        || state_tok.eq_ignore_ascii_case("half_opened")
        || state_tok.eq_ignore_ascii_case("halfopened")
    {
        DisplayFeatureState::HalfOpened
    } else {
        return None;
    };
    let x = parse_nonneg_f32(parts.next()?)?;
    let y = parse_nonneg_f32(parts.next()?)?;
    let w = parse_nonneg_f32(parts.next()?)?;
    let h = parse_nonneg_f32(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(DisplayFeature::new([x, y, w, h], kind, orientation, state))
}

fn parse_nonneg_f32(token: &str) -> Option<f32> {
    let v: f32 = token.parse().ok()?;
    if v.is_finite() && v >= 0.0 {
        Some(if v == 0.0 { 0.0 } else { v })
    } else {
        None
    }
}

/// Process-wide fallback slice when a host has not called `Runtime::set_display_features`.
///
/// Reads `RUNE_DISPLAY_FEATURES` lazily once on desktop native targets for previewing foldable
/// layouts without hardware; always `&[]` on Android, iOS, and web (where the host owns reporting).
#[inline]
pub(crate) fn default_display_features() -> &'static [DisplayFeature] {
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
    {
        static PREVIEW: OnceLock<Box<[DisplayFeature]>> = OnceLock::new();
        PREVIEW.get_or_init(|| {
            rune_core::env::var(DISPLAY_FEATURES_ENV)
                .map(|raw| DisplayFeature::parse_env(&raw).into_boxed_slice())
                .unwrap_or_else(|| Box::new([]))
        })
    }
    #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
    {
        &[]
    }
}

pub(crate) fn update_slot(
    slot: &mut Option<Rc<[DisplayFeature]>>,
    features: impl IntoIterator<Item = DisplayFeature>,
) -> bool {
    let clean: Vec<DisplayFeature> = features.into_iter().map(DisplayFeature::sanitized).collect();
    let fallback = default_display_features();
    if slot.as_deref().unwrap_or(fallback) == clean.as_slice() {
        return false;
    }
    *slot = if clean.is_empty() && fallback.is_empty() { None } else { Some(Rc::from(clean)) };
    true
}

impl<S> Cx<S> {
    /// Foldable display creases and hinges currently intersecting this window, in logical points
    /// relative to the window's top-left origin.
    ///
    /// Returns `&[]` with zero allocation on non-foldable phones, tablets, desktop windows without
    /// [`DISPLAY_FEATURES_ENV`] (`RUNE_DISPLAY_FEATURES`), web, and current iOS devices. On
    /// Android, `RuneActivity` forwards `WindowLayoutInfo` from `androidx.window.extensions` when
    /// available and wakes a frame on every change. Hosts and headless tests can override the list
    /// with [`Runtime::set_display_features`](crate::Runtime::set_display_features). A change
    /// re-runs the view and its memos.
    #[inline(always)]
    pub fn display_features(&self) -> &[DisplayFeature] { self.core.display_features() }
}

#[cfg(test)]
#[path = "display_features_tests.rs"]
mod tests;