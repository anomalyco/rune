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

/// Whether `life` is a shown, non-minimized window covered solely by `Cover::System` (not
/// `Cover::Surface`).
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) fn is_system_cover_only(life: crate::window::Life, minimized: bool) -> bool {
    use crate::window::state::sight::Cover;
    life.shown() && !minimized && life.covered_by(Cover::System) && !life.covered_by(Cover::Surface)
}

/// Whether a macOS `RestEffect::GiveBackAll` should immediately shrink `CAMetalLayer` to `1×1`.
///
/// Minimized windows, hidden windows (which also shrink via [`HiddenDrawableEvent::Hide`]),
/// non-`Cover::System` occlusion (such as `Cover::Surface` from `Missed::Occluded`), and
/// already-rested windows (`Rest::Rested`) shrink immediately. A shown, non-minimized window
/// transitioning out of `Rest::Drawing` or `Rest::Idle` on `Cover::System` alone defers shrinking
/// so transient window swaps do not tear down active drawables while runtime/renderer `GiveBackAll`
/// cleanup and `Three -> Two` demotion still run.
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) fn should_shrink_macos_drawable_on_give_back(
    life: crate::window::Life,
    minimized: bool,
    rest_before: crate::window::Rest,
) -> bool {
    if matches!(
        life,
        crate::window::Life::Unopened | crate::window::Life::Finished
    ) {
        return false;
    }
    if minimized || matches!(life, crate::window::Life::Hidden { .. }) {
        return true;
    }
    if !life.shown() || !life.covered() {
        return false;
    }
    !is_system_cover_only(life, minimized) || rest_before == crate::window::Rest::Rested
}

/// Whether `Host::set_cover` on macOS should immediately shrink `CAMetalLayer` instead of arming
/// (or keeping) the deferred `Cover::System` deadline.
///
/// Minimized windows always shrink immediately. A fresh cover transition (`!was_covered`) from
/// `Rest::Rested` (for example uncover followed by re-cover before another draw) also shrinks
/// immediately because `Rested + Unseen` emits no `RestEffect::GiveBackAll`. Fresh transitions
/// from `Rest::Drawing` or `Rest::Idle` and duplicate `Occluded(true)` notifications
/// (`was_covered == true`) defer so transient occlusion keeps its single armed deadline.
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) fn should_shrink_on_system_cover(
    was_covered: bool,
    prev_rest: crate::window::Rest,
    minimized: bool,
) -> bool {
    minimized || (!was_covered && prev_rest == crate::window::Rest::Rested)
}

/// Arms the deferred `Cover::System` shrink deadline, keeping any already-armed deadline so
/// repeated `Occluded(true)` notifications do not postpone shrinking indefinitely. Returns `None`
/// if `now + delay` overflows (for example `Duration::MAX`).
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) fn arm_system_cover_shrink(
    existing: Option<crate::time::Instant>,
    now: crate::time::Instant,
    delay: std::time::Duration,
) -> Option<crate::time::Instant> {
    existing.or_else(|| now.checked_add(delay))
}

/// Whether a macOS `covered_frame` tick may shrink `CAMetalLayer` now. Minimized windows and
/// non-`Cover::System` covers shrink immediately; a shown, non-minimized window covered solely by
/// `Cover::System` waits until its armed deadline expires so a single queued redraw or wake during
/// a transient occlusion does not undo the deferred shrink.
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) fn should_shrink_on_covered_frame(
    life: crate::window::Life,
    minimized: bool,
    shrink_at: Option<crate::time::Instant>,
    now: crate::time::Instant,
) -> bool {
    if !is_system_cover_only(life, minimized) {
        return true;
    }
    shrink_at.is_some_and(|due| now >= due)
}

/// Advances and clears an armed deferred `Cover::System` shrink deadline. Returns `true` once when
/// the window is still shown, non-minimized, covered solely by `Cover::System`, still `Full`, and
/// `now >= due`, clearing `shrink_at` either way once no longer pending so callers never spin.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn poll_system_cover_shrink(
    life: crate::window::Life,
    minimized: bool,
    hidden_drawable: HiddenDrawable,
    shrink_at: &mut Option<crate::time::Instant>,
    now: crate::time::Instant,
) -> bool {
    let Some(due) = *shrink_at else {
        return false;
    };
    if !is_system_cover_only(life, minimized) || hidden_drawable == HiddenDrawable::Shrunk {
        *shrink_at = None;
        return false;
    }
    if now < due {
        return false;
    }
    *shrink_at = None;
    true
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
        HiddenDrawableEffect, HiddenDrawableEvent, arm_system_cover_shrink, is_system_cover_only,
        poll_system_cover_shrink, should_restore_on_cover,
        should_shrink_macos_drawable_on_give_back, should_shrink_on_covered_frame,
        should_shrink_on_system_cover,
    };
    use crate::window::Life;
    use crate::window::state::rest::{REST_AFTER, Rest, RestEffect, RestEvent, step_with_delay};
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
    fn transient_system_cover_defers_macos_shrink_for_active_and_idle_windows() {
        let t0 = crate::time::now();
        let mut system_covered = Life::Unopened;
        system_covered.show();
        system_covered.cover(Cover::System, true);
        let mut surface_covered = Life::Unopened;
        surface_covered.show();
        surface_covered.cover(Cover::Surface, true);
        assert!(is_system_cover_only(system_covered, false));
        assert!(!is_system_cover_only(system_covered, true));
        assert!(!is_system_cover_only(surface_covered, false));

        // Active (Drawing) and Idle shown, non-minimized windows transitioning to Cover::System
        // still emit RestEffect::GiveBackAll and enter Rest::Rested, but must not immediately
        // shrink the macOS CAMetalLayer drawable.
        for start_idle in [false, true] {
            let mut rest = Rest::Rested;
            let drew = RestEvent::Drew {
                now: t0,
                low: false,
            };
            assert!(
                step_with_delay(&mut rest, drew, REST_AFTER)
                    .into_iter()
                    .next()
                    .is_none()
            );
            if start_idle {
                let woke = RestEvent::Woke {
                    now: t0 + REST_AFTER,
                };
                assert_eq!(
                    step_with_delay(&mut rest, woke, REST_AFTER)
                        .into_iter()
                        .collect::<Vec<_>>(),
                    vec![RestEffect::GiveBackUnused],
                );
                assert_eq!(rest, Rest::Idle);
            } else {
                assert!(matches!(rest, Rest::Drawing { .. }));
            }
            let rest_before = rest;
            let unseen = step_with_delay(&mut rest, RestEvent::Unseen, REST_AFTER)
                .into_iter()
                .collect::<Vec<_>>();
            assert_eq!(unseen, vec![RestEffect::GiveBackAll]);
            assert_eq!(rest, Rest::Rested);
            assert!(!should_shrink_macos_drawable_on_give_back(
                system_covered,
                false,
                rest_before,
            ));

            // Minimized, Cover::Surface, and Hide still shrink immediately.
            assert!(should_shrink_macos_drawable_on_give_back(
                system_covered,
                true,
                rest_before,
            ));
            assert!(should_shrink_macos_drawable_on_give_back(
                surface_covered,
                false,
                rest_before,
            ));
            let mut hidden = Life::Unopened;
            hidden.show();
            hidden.hide(|| 1);
            let hide_shrink = should_shrink_macos_drawable_on_give_back(hidden, false, rest_before);
            assert!(hide_shrink);
            let mut hd = HiddenDrawable::Full;
            let hide_fx = hd
                .step(HiddenDrawableEvent::Hide)
                .into_iter()
                .collect::<Vec<_>>();
            assert_eq!(hide_fx, vec![HiddenDrawableEffect::Shrink]);
        }

        // Already-rested GiveBackAll on a shown, covered window still shrinks immediately.
        let rested_ok =
            should_shrink_macos_drawable_on_give_back(system_covered, false, Rest::Rested);
        assert!(rested_ok);

        // Unopened, Finished, and uncovered shown windows never shrink on GiveBackAll.
        assert!(!should_shrink_macos_drawable_on_give_back(
            Life::Unopened,
            false,
            Rest::Rested
        ));
        assert!(!should_shrink_macos_drawable_on_give_back(
            Life::Unopened,
            true,
            Rest::Rested
        ));
        let mut shown = Life::Unopened;
        shown.show();
        assert!(!should_shrink_macos_drawable_on_give_back(
            shown,
            false,
            Rest::Rested
        ));
        assert!(should_shrink_macos_drawable_on_give_back(
            shown,
            true,
            Rest::Rested
        ));
        let mut finished = shown;
        finished.finish();
        assert!(!should_shrink_macos_drawable_on_give_back(
            finished,
            false,
            Rest::Rested
        ));
        assert!(!should_shrink_macos_drawable_on_give_back(
            finished,
            true,
            Rest::Rested
        ));

        // Single covered_frame tick during transient Cover::System must not shrink before due;
        // repeated arm calls preserve the original deadline; once due, both covered_frame and
        // poll_system_cover_shrink shrink once and clear the deadline (no spin).
        let due = arm_system_cover_shrink(None, t0, REST_AFTER).expect("finite deadline");
        assert_eq!(due, t0 + REST_AFTER);
        assert_eq!(
            arm_system_cover_shrink(Some(due), t0 + Duration::from_millis(500), REST_AFTER),
            Some(due),
        );
        let before_due = t0 + REST_AFTER - Duration::from_millis(1);
        assert!(!should_shrink_on_covered_frame(
            system_covered,
            false,
            Some(due),
            before_due
        ));
        assert!(!should_shrink_on_covered_frame(
            system_covered,
            false,
            None,
            before_due
        ));
        assert!(should_shrink_on_covered_frame(
            system_covered,
            true,
            Some(due),
            before_due
        ));
        assert!(should_shrink_on_covered_frame(
            surface_covered,
            false,
            Some(due),
            before_due
        ));
        assert!(should_shrink_on_covered_frame(
            system_covered,
            false,
            Some(due),
            due
        ));

        let mut shrink_at = Some(due);
        assert!(!poll_system_cover_shrink(
            system_covered,
            false,
            HiddenDrawable::Full,
            &mut shrink_at,
            before_due,
        ));
        assert_eq!(shrink_at, Some(due));
        assert!(poll_system_cover_shrink(
            system_covered,
            false,
            HiddenDrawable::Full,
            &mut shrink_at,
            due,
        ));
        assert_eq!(shrink_at, None);
        assert!(!poll_system_cover_shrink(
            system_covered,
            false,
            HiddenDrawable::Full,
            &mut shrink_at,
            due,
        ));

        // Uncovering or already-shrunk state clears the armed deadline without shrinking again.
        let mut shrink_at = Some(due);
        assert!(!poll_system_cover_shrink(
            shown,
            false,
            HiddenDrawable::Full,
            &mut shrink_at,
            due
        ));
        assert_eq!(shrink_at, None);
        let mut shrink_at = Some(due);
        assert!(!poll_system_cover_shrink(
            system_covered,
            false,
            HiddenDrawable::Shrunk,
            &mut shrink_at,
            due,
        ));
        assert_eq!(shrink_at, None);

        // Overflowing delay (Duration::MAX) stays unarmed without panicking.
        assert_eq!(arm_system_cover_shrink(None, t0, Duration::MAX), None);
    }

    #[test]
    fn fresh_system_cover_from_rested_shrinks_while_duplicate_keeps_deadline() {
        let t0 = crate::time::now();
        let mut life = Life::Unopened;
        life.show();
        let mut rest = Rest::Rested;
        let drew = RestEvent::Drew {
            now: t0,
            low: false,
        };
        assert!(
            step_with_delay(&mut rest, drew, REST_AFTER)
                .into_iter()
                .next()
                .is_none()
        );

        // Fresh Cover::System from Drawing enters Rest::Rested via GiveBackAll and defers shrink.
        let was_covered = life.cover(Cover::System, true);
        assert!(!was_covered);
        let prev_rest = rest;
        let fx = step_with_delay(&mut rest, RestEvent::Unseen, REST_AFTER)
            .into_iter()
            .collect::<Vec<_>>();
        assert_eq!(fx, vec![RestEffect::GiveBackAll]);
        assert_eq!(rest, Rest::Rested);
        assert!(!should_shrink_on_system_cover(
            was_covered,
            prev_rest,
            false
        ));
        let deadline = arm_system_cover_shrink(None, t0, REST_AFTER);
        assert_eq!(deadline, Some(t0 + REST_AFTER));

        // Duplicate Occluded(true) while already covered (now Rest::Rested) must neither shrink
        // immediately nor postpone the existing deferred deadline.
        let dup_was_covered = life.cover(Cover::System, true);
        assert!(dup_was_covered);
        let dup_prev_rest = rest;
        assert!(
            step_with_delay(&mut rest, RestEvent::Unseen, REST_AFTER)
                .into_iter()
                .next()
                .is_none()
        );
        assert!(!should_shrink_on_system_cover(
            dup_was_covered,
            dup_prev_rest,
            false,
        ));
        assert_eq!(
            arm_system_cover_shrink(deadline, t0 + Duration::from_millis(250), REST_AFTER),
            deadline,
        );

        // Minimizing even while already covered shrinks immediately.
        assert!(should_shrink_on_system_cover(
            dup_was_covered,
            dup_prev_rest,
            true,
        ));

        // Uncover clears the deadline, and re-covering before another draw (still Rest::Rested,
        // was_covered == false) emits no RestEffect and must shrink immediately.
        assert!(life.cover(Cover::System, false));
        assert!(life.uncovered());
        let recover_was_covered = life.cover(Cover::System, true);
        assert!(!recover_was_covered);
        assert!(
            step_with_delay(&mut rest, RestEvent::Unseen, REST_AFTER)
                .into_iter()
                .next()
                .is_none()
        );
        assert!(should_shrink_on_system_cover(
            recover_was_covered,
            Rest::Rested,
            false,
        ));
        assert!(!should_shrink_on_system_cover(false, Rest::Idle, false));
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
