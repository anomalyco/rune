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
    /// `drawableSize` was shrunk to `1×1` while unseen; must be restored before acquiring.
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
    /// The window or overlay is about to show or acquire a visible drawable.
    Wake,
    /// The surface was configured (or replaced) at its real `(width, height)`.
    Configured,
}

/// Action the caller must apply to the underlying `CAMetalLayer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HiddenDrawableEffect {
    /// Set `CAMetalLayer.drawableSize` to `1×1`.
    Shrink,
    /// Restore `CAMetalLayer.drawableSize` to the configured `(width, height)`.
    Restore,
}

impl HiddenDrawable {
    #[doc(hidden)] pub fn step(&mut self, event: HiddenDrawableEvent) -> Effects<HiddenDrawableEffect> {
        use HiddenDrawable as S;
        use HiddenDrawableEffect as F;
        use HiddenDrawableEvent as E;
        match (*self, event) {
            (S::Full, E::Hide | E::Unseen) => {
                *self = S::Shrunk;
                Effects::one(F::Shrink)
            }
            (S::Shrunk, E::Wake) => {
                *self = S::Full;
                Effects::one(F::Restore)
            }
            (S::Shrunk, E::Configured) => {
                *self = S::Full;
                Effects::none()
            }
            (S::Shrunk, E::Hide | E::Unseen) | (S::Full, E::Wake | E::Configured) => {
                Effects::none()
            }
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

#[cfg(any(test, target_os = "macos"))]
pub(crate) const DRAIN_INITIAL_RETRY: std::time::Duration = std::time::Duration::from_millis(16);
#[cfg(any(test, target_os = "macos"))]
pub(crate) const DRAIN_MAX_RETRY: std::time::Duration = std::time::Duration::from_millis(250);

/// Whether a window may restore its shrunk/purged `CAMetalLayer` drawables (or cancel a pending
/// drain) on a cover/occlusion update. Explicitly requires `Life::Shown` and uncovered, and rejects
/// `Hidden`, `Unopened`, `Finished`, occluded, and natively minimised windows.
#[cfg(any(test, target_os = "macos"))]
#[inline]
pub(crate) fn should_restore_on_cover(
    life: crate::window::Life,
    minimized_native: bool,
) -> bool {
    matches!(life, crate::window::Life::Shown { .. }) && life.uncovered() && !minimized_native
}

/// Internal bounded-backoff retry tracker for a pending hidden/minimised `CAMetalLayer` purge.
///
/// Kept separate from the public exhaustive [`HiddenDrawable`] enum. When a checked-out drawable
/// keeps `release_hidden_drawable` busy even though the GPU queue is empty (`Retire::Idle`), this
/// tracker holds its own retry deadline so both windows and overlays wake until the purge clears.
#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HiddenDrawableDrain {
    #[default]
    Idle,
    Draining {
        due: crate::time::Instant,
        delay: std::time::Duration,
    },
}

#[cfg(any(test, target_os = "macos"))]
impl HiddenDrawableDrain {
    #[inline]
    pub(crate) fn is_draining(&self) -> bool {
        matches!(self, Self::Draining { .. })
    }

    #[inline]
    pub(crate) fn deadline(&self) -> Option<crate::time::Instant> {
        match *self {
            Self::Idle => None,
            Self::Draining { due, .. } => Some(due),
        }
    }

    #[inline]
    pub(crate) fn is_due(&self, now: crate::time::Instant) -> bool {
        matches!(*self, Self::Draining { due, .. } if due <= now)
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        *self = Self::Idle;
    }

    #[inline]
    pub(crate) fn record_busy_if_idle(&mut self, now: crate::time::Instant) {
        if !self.is_draining() {
            self.record_busy(now);
        }
    }

    pub(crate) fn record_busy(&mut self, now: crate::time::Instant) {
        let next = match *self {
            Self::Idle => DRAIN_INITIAL_RETRY,
            Self::Draining { delay, .. } => (delay * 2).min(DRAIN_MAX_RETRY),
        };
        *self = Self::Draining { due: now + next, delay: next };
    }

    /// Handles a busy `release_hidden_drawable` result. When `retire_armed` is `true`, records a
    /// fallback retry deadline alongside `Retire`. When `retire_armed` is `false` (empty GPU queue
    /// or synchronous drain), runs one immediate `retry_release()`; if that retry is still busy
    /// (e.g. a checked-out drawable), stays `Draining` and arms the next retry deadline.
    pub(crate) fn schedule_after_busy(
        &mut self,
        now: crate::time::Instant,
        retire_armed: bool,
        retry_release: impl FnOnce() -> bool,
    ) {
        if retire_armed || retry_release() {
            self.record_busy(now);
        } else {
            self.clear();
        }
    }
}

#[cfg(test)]
mod drain_tests {
    use std::time::Duration;

    use super::{
        DRAIN_INITIAL_RETRY, DRAIN_MAX_RETRY, HiddenDrawable, HiddenDrawableDrain,
        HiddenDrawableEffect, HiddenDrawableEvent, should_restore_on_cover,
    };
    use crate::window::Life;
    use crate::window::state::sight::Cover;

    #[test]
    fn queued_occluded_after_hide_does_not_restore_or_cancel_pending_purge() {
        let now = crate::time::now();
        let mut hd = HiddenDrawable::Full;
        let mut drain = HiddenDrawableDrain::Idle;

        // Window hides with a drawable in flight -> shrunk and draining.
        let mut life = Life::Unopened;
        assert!(life.show());
        life.hide(|| 1);
        assert!(matches!(life, Life::Hidden { .. }));
        assert_eq!(hd.step(HiddenDrawableEvent::Hide).into_iter().collect::<Vec<_>>(), vec![HiddenDrawableEffect::Shrink]);
        drain.record_busy(now);
        let due = drain.deadline().expect("drain deadline armed");

        // Queued `Occluded(true)` (and `Occluded(false)`) after hiding are ignored by `Life::cover`.
        for on in [true, false] {
            let _ = life.cover(Cover::System, on);
            assert!(!life.covered());
            assert!(!should_restore_on_cover(life, false));
            assert!(!should_restore_on_cover(life, true));
            assert_eq!(hd, HiddenDrawable::Shrunk);
            assert!(drain.is_draining());
            assert_eq!(drain.deadline(), Some(due));
        }

        // Unopened, Finished, covered, and natively minimised shown windows also must not restore.
        assert!(!should_restore_on_cover(Life::Unopened, false));
        let mut covered = Life::Unopened;
        covered.show();
        covered.cover(Cover::System, true);
        assert!(!should_restore_on_cover(covered, false));
        covered.cover(Cover::System, false);
        assert!(!should_restore_on_cover(covered, true));
        assert!(should_restore_on_cover(covered, false));
        let mut finished = covered;
        finished.finish();
        assert!(!should_restore_on_cover(finished, false));
    }

    #[test]
    fn busy_second_purge_rearms_deadline_for_window_and_overlay_even_with_empty_gpu_queue() {
        let t0 = crate::time::now();
        for _kind in ["window", "overlay"] {
            let mut drain = HiddenDrawableDrain::Idle;
            let mut retries = 0usize;
            // Empty GPU queue (`retire_armed = false`), checked-out drawable keeps 2nd purge busy.
            drain.schedule_after_busy(t0, false, || {
                retries += 1;
                true
            });
            assert_eq!(retries, 1);
            assert!(drain.is_draining());
            assert_eq!(drain.deadline(), Some(t0 + DRAIN_INITIAL_RETRY));
            assert!(!drain.is_due(t0 + Duration::from_millis(15)));
            assert!(drain.is_due(t0 + DRAIN_INITIAL_RETRY));

            // Repeated busy retries back off exponentially and cap at DRAIN_MAX_RETRY.
            let mut expected = DRAIN_INITIAL_RETRY;
            let mut now = t0 + expected;
            for _ in 0..8 {
                drain.record_busy(now);
                expected = (expected * 2).min(DRAIN_MAX_RETRY);
                assert_eq!(drain.deadline(), Some(now + expected));
                now += expected;
            }
            assert_eq!(expected, DRAIN_MAX_RETRY);

            // Once retry succeeds (drawable returned), draining clears completely.
            drain.schedule_after_busy(now, false, || false);
            assert!(!drain.is_draining());
            assert_eq!(drain.deadline(), None);

            // When GPU queue IS busy (`retire_armed = true`), fallback deadline is still armed
            // without running a redundant inline retry.
            let mut inline_called = false;
            drain.schedule_after_busy(now, true, || {
                inline_called = true;
                false
            });
            assert!(!inline_called);
            assert!(drain.is_draining());
            assert_eq!(drain.deadline(), Some(now + DRAIN_INITIAL_RETRY));
            // `record_busy_if_idle` leaves an already-armed deadline untouched.
            drain.record_busy_if_idle(now + Duration::from_secs(5));
            assert_eq!(drain.deadline(), Some(now + DRAIN_INITIAL_RETRY));
            drain.clear();
            drain.record_busy_if_idle(now);
            assert_eq!(drain.deadline(), Some(now + DRAIN_INITIAL_RETRY));
        }
    }

    #[test]
    fn metal_hidden_drawable_release_never_clears_layer_contents_or_flushes_under_lock() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for rel in ["../rune-gpu/src/metal/surface.rs", "src/platform/macos/surface.rs"] {
            let src = std::fs::read_to_string(manifest.join(rel)).expect(rel);
            assert!(!src.contains("set_contents("), "{rel} must not clear CAMetalLayer contents");
            assert!(!src.contains("setContents:"), "{rel} must not send setContents: to CAMetalLayer");
            assert!(!src.contains("CATransaction::flush("), "{rel} must not flush CATransaction under lock");
        }
    }
}
