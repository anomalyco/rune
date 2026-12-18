//! Shrinking a hidden, minimized, or fully occluded macOS `CAMetalLayer`'s `drawableSize` to
//! 1×1 so Core Animation releases unused full-size back-buffer drawables from its pool while the
//! window or overlay is unseen, and restoring its configured pixel size before the next visible
//! show or draw.

use crate::machine::Effects;

/// Whether a surface's `CAMetalLayer.drawableSize` currently matches its configured size or has
/// been shrunk to `1×1` while hidden, minimized, or fully occluded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum HiddenDrawable {
    /// `drawableSize` matches the surface's configured `(width, height)`.
    #[default]
    Full,
    /// `drawableSize` was shrunk to `1×1` and `contents` cleared while a drawable was still
    /// checked out or in flight on the GPU; re-run release once retirement drains so a late
    /// `presentDrawable:` cannot leave a full-size drawable pinned.
    Draining,
    /// `drawableSize` was shrunk to `1×1` and `contents` cleared while unseen; must be restored
    /// before acquiring.
    Shrunk,
}

/// Lifecycle events affecting a surface's unseen `drawableSize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HiddenDrawableEvent {
    /// The window or overlay finished hiding and will not draw while hidden.
    Hide,
    /// The shown window became minimized or fully occluded (`RestEffect::GiveBackAll`,
    /// `NSWindowOcclusionState` lacking `Visible`, or miniaturized) and will not draw until
    /// uncovered or unminimized.
    Unseen,
    /// Release ran while at least one drawable was still checked out or in flight on the GPU.
    InFlight,
    /// Previously in-flight GPU work drained; re-clear the layer if still draining.
    Drained,
    /// The window or overlay is about to show or acquire a visible drawable.
    Wake,
    /// The surface was configured (or replaced) at its real `(width, height)`.
    Configured,
}

/// Action the caller must apply to the underlying `CAMetalLayer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HiddenDrawableEffect {
    /// Suppress presents, set `CAMetalLayer.drawableSize` to `1×1`, clear `contents` to `nil`,
    /// flush Core Animation, and lower `maximumDrawableCount` to `2` once idle.
    Shrink,
    /// Restore `CAMetalLayer.drawableSize` and `maximumDrawableCount` to the configured values
    /// and re-enable drawable acquisition and presentation.
    Restore,
}

impl HiddenDrawable {
    /// Whether the layer is currently shrunk (including while draining an in-flight drawable).
    #[inline]
    #[doc(hidden)] pub const fn is_shrunk(self) -> bool {
        !matches!(self, Self::Full)
    }

    /// Whether a deferred post-drain release pass is pending for an in-flight drawable.
    #[inline]
    #[doc(hidden)] pub const fn is_draining(self) -> bool {
        matches!(self, Self::Draining)
    }

    #[doc(hidden)] pub fn step(&mut self, event: HiddenDrawableEvent) -> Effects<HiddenDrawableEffect> {
        use HiddenDrawable as S;
        use HiddenDrawableEffect as F;
        use HiddenDrawableEvent as E;
        match (*self, event) {
            (S::Full, E::Hide | E::Unseen) => {
                *self = S::Shrunk;
                Effects::one(F::Shrink)
            }
            (S::Shrunk, E::InFlight) => {
                *self = S::Draining;
                Effects::none()
            }
            (S::Draining, E::Drained) => {
                *self = S::Shrunk;
                Effects::one(F::Shrink)
            }
            (S::Shrunk | S::Draining, E::Wake) => {
                *self = S::Full;
                Effects::one(F::Restore)
            }
            (S::Shrunk | S::Draining, E::Configured) => {
                *self = S::Full;
                Effects::none()
            }
            (S::Shrunk, E::Hide | E::Unseen | E::Drained)
            | (S::Draining, E::Hide | E::Unseen | E::InFlight)
            | (S::Full, E::Wake | E::Configured | E::InFlight | E::Drained) => Effects::none(),
        }
    }

    /// Whether a hidden window should shrink its `CAMetalLayer.drawableSize` to `1×1`.
    /// Launchers keep rendering hidden frames and reveal cached pixels without redrawing,
    /// and `release_gpu_when_closed` drops the surface altogether.
    #[doc(hidden)] pub const fn should_shrink_window(launcher: bool, release_gpu: bool) -> bool {
        !launcher && !release_gpu
    }

    /// Whether a shown window that is minimized or fully occluded (`RestEffect::GiveBackAll`,
    /// `NSWindowOcclusionState` lacking `Visible`, or miniaturized) should shrink its
    /// `CAMetalLayer.drawableSize` to `1×1` to release non-displayed back-buffer IOSurfaces.
    ///
    /// Excludes launchers (which render while hidden to reveal cached pixels without redrawing),
    /// unconfigured or zero-sized surfaces, and visible windows (`!minimized_or_occluded`).
    #[doc(hidden)] pub const fn should_shrink_unseen_window(
        launcher: bool,
        surface_ok: bool,
        size: (u32, u32),
        minimized_or_occluded: bool,
    ) -> bool {
        !launcher && surface_ok && size.0 > 0 && size.1 > 0 && minimized_or_occluded
    }

    /// Whether a hidden overlay should shrink its `CAMetalLayer.drawableSize` to `1×1`.
    /// Only once fully hidden (`!drawing`, after any exit fade finishes) and when keeping
    /// the surface alive (`!release_now`).
    #[doc(hidden)] pub const fn should_shrink_overlay(drawing: bool, release_now: bool) -> bool {
        !drawing && !release_now
    }
}
