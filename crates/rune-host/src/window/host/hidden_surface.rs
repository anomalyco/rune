//! Explicit state machine for opt-in surface-only release while a window stays hidden or minimized
//! (`App::release_surface_when_hidden` / `WindowSpec::release_surface_when_hidden`).
//!
//! On macOS, shrinking `CAMetalLayer.drawableSize` to `1×1` frees spare drawables, while
//! `CAMetalLayer`'s private `CAImageQueue` still retains the last presented full-size drawable.
//! After the window stays hidden, minimized, or inside a hidden application (`[NSApp isHidden]`)
//! for `after`, this machine detaches and drops only `Win::surface` (and its `LayerHook`) while
//! keeping the `NSWindow`, `Gpu`, `Renderer`, node tree, focus, scroll state, and GPU caches alive.
//! Showing or uncovering the window recreates the surface on the same `Gpu` and `Renderer` ahead
//! of device-loss checks, so intentional detaches never trip `GpuLossPolicy::Terminal` or burn
//! `SurfaceRetries` strikes.

use std::time::Duration;

use super::Host;
use crate::machine::{Attempt, Effects, Seq};
use crate::time::Instant;

/// Lifecycle state of a window's swap-chain surface while hidden or minimized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum HiddenSurface {
    /// Surface is attached (or `release_surface_when_hidden` is unset / inactive).
    #[default]
    Attached,
    /// Window is away and waiting until `due` to detach its surface.
    Waiting { attempt: Attempt, due: Instant },
    /// `due` elapsed while a transient blocker (pending native full-screen hide, active draw, or
    /// in-flight drawable drain) prevented detaching. Polled on subsequent event-loop turns
    /// without leaving a past-due deadline spinning.
    Deferred,
    /// Surface was intentionally detached while keeping the native window, `Gpu`, and `Renderer`.
    Detached,
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HiddenSurfaceEvent {
    /// Window entered or remained hidden, minimized, or app-hidden at `now` with delay `after`.
    Away { now: Instant, after: Duration },
    /// Event loop woke at `now` while the window is still eligible to detach.
    Woke { attempt: Attempt, now: Instant, blocked: bool },
    /// Re-check a [`HiddenSurface::Deferred`] detach on a later event-loop turn.
    RetryDeferred { blocked: bool },
    /// Detach found a drawable still checked out or in flight on the GPU and must wait for drain.
    Defer,
    /// Window is being shown, unminimized, or uncovered.
    Shown,
    /// Surface was recreated, or the window/GPU was released, destroyed, or terminally latched.
    Reset,
}

/// Side effects requested by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HiddenSurfaceEffect {
    /// Drop the window's surface (and its `LayerHook`) while keeping `NSWindow`, `Gpu`, and `Renderer`.
    Detach,
    /// Recreate the window's surface on the existing `Gpu` and `Renderer`.
    Recreate,
}

/// Result of attempting to restore an intentionally detached surface before drawing a frame.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RestoreOutcome {
    /// Surface was recreated and configured on the existing `Gpu`.
    Restored,
    /// Restore could not proceed yet (still hidden/occluded, `0×0`, cancelled, or terminally latched).
    Deferred,
    /// Same-device recreation failed under `GpuLossPolicy::Recover`; fall through to normal recovery.
    FallbackToRecovery,
}

impl HiddenSurface {
    /// Event-loop wake deadline when waiting to detach a hidden or minimized window's surface.
    #[inline]
    #[doc(hidden)] pub const fn deadline(self) -> Option<Instant> {
        match self {
            Self::Waiting { due, .. } => Some(due),
            Self::Attached | Self::Deferred | Self::Detached => None,
        }
    }

    /// Pending wait token and deadline, when in [`Self::Waiting`].
    #[inline]
    #[doc(hidden)] pub const fn waiting(self) -> Option<(Attempt, Instant)> {
        match self {
            Self::Waiting { attempt, due } => Some((attempt, due)),
            Self::Attached | Self::Deferred | Self::Detached => None,
        }
    }

    /// Whether the surface is currently intentionally detached.
    #[inline]
    #[doc(hidden)] pub const fn is_detached(self) -> bool {
        matches!(self, Self::Detached)
    }

    /// Whether a due detach is waiting for a transient blocker to clear.
    #[inline]
    #[doc(hidden)] pub const fn is_deferred(self) -> bool {
        matches!(self, Self::Deferred)
    }
}

/// Pure state-machine transition for [`HiddenSurface`].
///
/// - `Away` from `Attached` arms `Waiting { attempt, due: now + after }` (no-op if already
///   `Waiting`, `Deferred`, or `Detached`, or if `now + after` overflows `Instant`).
/// - `Woke` with matching `attempt` and `now >= due` moves to `Deferred` when `blocked`, or to
///   `Detached` emitting [`HiddenSurfaceEffect::Detach`] otherwise.
/// - `RetryDeferred` from `Deferred` moves to `Detached` emitting `Detach` once `!blocked`.
/// - `Defer` moves `Detached` back to `Deferred` when a drawable is still in flight.
/// - `Shown` cancels `Waiting`/`Deferred` back to `Attached` with no effect, and from `Detached`
///   emits [`HiddenSurfaceEffect::Recreate`] while staying `Detached` until `Reset` confirms
///   recreation (so a `0×0` suspended restore retries without burning loss strikes).
/// - `Reset` returns any state to `Attached`.
#[doc(hidden)] pub fn step(
    seq: &mut Seq,
    state: &mut HiddenSurface,
    event: HiddenSurfaceEvent,
) -> Effects<HiddenSurfaceEffect> {
    use HiddenSurface as S;
    use HiddenSurfaceEffect as Eff;
    use HiddenSurfaceEvent as Ev;
    match (*state, event) {
        (S::Attached, Ev::Away { now, after }) => {
            let Some(due) = now.checked_add(after) else {
                return Effects::none();
            };
            let attempt = seq.next();
            *state = S::Waiting { attempt, due };
            Effects::none()
        }
        (S::Waiting { .. } | S::Deferred | S::Detached, Ev::Away { .. }) => Effects::none(),
        (S::Waiting { attempt, due }, Ev::Woke { attempt: woke, now, blocked })
            if attempt == woke && now >= due =>
        {
            if blocked {
                *state = S::Deferred;
                Effects::none()
            } else {
                *state = S::Detached;
                Effects::one(Eff::Detach)
            }
        }
        (S::Attached | S::Waiting { .. } | S::Deferred | S::Detached, Ev::Woke { .. }) => {
            Effects::none()
        }
        (S::Deferred, Ev::RetryDeferred { blocked: false }) => {
            *state = S::Detached;
            Effects::one(Eff::Detach)
        }
        (S::Attached | S::Waiting { .. } | S::Deferred | S::Detached, Ev::RetryDeferred { .. }) => {
            Effects::none()
        }
        (S::Detached, Ev::Defer) => {
            *state = S::Deferred;
            Effects::none()
        }
        (S::Attached | S::Waiting { .. } | S::Deferred, Ev::Defer) => Effects::none(),
        (S::Waiting { .. } | S::Deferred, Ev::Shown) => {
            *state = S::Attached;
            Effects::none()
        }
        (S::Detached, Ev::Shown) => Effects::one(Eff::Recreate),
        (S::Attached, Ev::Shown) => Effects::none(),
        (S::Attached | S::Waiting { .. } | S::Deferred | S::Detached, Ev::Reset) => {
            *state = S::Attached;
            Effects::none()
        }
    }
}

/// Whether the window counts as away for `release_surface_when_hidden`: hidden (`!shown`),
/// minimized, or inside a hidden application (`Tx::hide_app` / Command-H). Plain occlusion behind
/// another window or on another Space stays `false` and keeps using the `1×1` drawable shrink.
#[inline]
#[doc(hidden)] pub const fn is_away_for_surface_release(
    shown: bool,
    minimized: bool,
    app_hidden: bool,
) -> bool {
    !shown || minimized || app_hidden
}

/// Whether a transient condition must defer detaching the `CAMetalLayer` surface.
#[inline]
#[doc(hidden)] pub const fn is_detach_blocked(
    in_draw: bool,
    pending_fullscreen_hide: bool,
    draining_drawable: bool,
) -> bool {
    in_draw || pending_fullscreen_hide || draining_drawable
}

/// Whether a window is eligible to arm or perform an intentional surface-only detach.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub const fn can_detach_hidden_surface(
    away: bool,
    finished: bool,
    gpu_loss_failed: bool,
    launcher: bool,
    cpu_draws: bool,
    has_healthy_gpu: bool,
    has_surface: bool,
    minimized_gpu_released: bool,
    pending_fullscreen_release: bool,
) -> bool {
    away
        && !finished
        && !gpu_loss_failed
        && !launcher
        && !cpu_draws
        && has_healthy_gpu
        && has_surface
        && !minimized_gpu_released
        && !pending_fullscreen_release
}

impl Host {
    /// Resets `HiddenSurface` to `Attached` after recreation or window/GPU teardown.
    #[doc(hidden)] pub fn reset_hidden_surface(&mut self) {
        if self.hidden_surface == HiddenSurface::Attached {
            return;
        }
        let effects = step(
            &mut self.hidden_surface_seq,
            &mut self.hidden_surface,
            HiddenSurfaceEvent::Reset,
        );
        debug_assert!(effects.is_empty());
    }

    /// Advances a due `HiddenSurface::Waiting` deadline on event-loop wake.
    #[doc(hidden)] pub fn tick_hidden_surface(&mut self, now: Instant) {
        #[cfg(not(target_os = "macos"))]
        let _ = now;
        #[cfg(target_os = "macos")]
        {
            let Some((attempt, due)) = self.hidden_surface.waiting() else {
                return;
            };
            if now < due {
                return;
            }
            if !self.eligible_for_hidden_surface_detach() {
                self.reset_hidden_surface();
                return;
            }
            let blocked = self.hidden_surface_detach_blocked();
            for effect in step(
                &mut self.hidden_surface_seq,
                &mut self.hidden_surface,
                HiddenSurfaceEvent::Woke { attempt, now, blocked },
            ) {
                if effect == HiddenSurfaceEffect::Detach {
                    self.detach_hidden_surface();
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Host {
    /// Whether this window is hidden, minimized, or part of a hidden macOS application.
    #[inline]
    pub(super) fn is_away_for_hidden_surface(&self) -> bool {
        is_away_for_surface_release(
            self.life.shown(),
            self.is_minimized_now(),
            crate::platform::reopen::is_hidden(),
        )
    }

    fn eligible_for_hidden_surface_detach(&self) -> bool {
        if self.release_surface_hidden.is_none() {
            return false;
        }
        let Some(w) = self.win.as_ref() else {
            return false;
        };
        let has_healthy_gpu = self.gpu.as_ref().is_some_and(|(gpu, _)| !gpu.is_lost());
        can_detach_hidden_surface(
            self.is_away_for_hidden_surface(),
            self.life.finished(),
            self.gpu_loss_failed(),
            self.launcher(),
            w.native.mode.cpu_draws(),
            has_healthy_gpu,
            w.surface.is_some(),
            self.minimized_gpu.is_released(),
            self.pending_fullscreen_release,
        )
    }

    fn hidden_surface_detach_blocked(&self) -> bool {
        use winit::platform::macos::WindowExtMacOS;
        let (pending_hide, draining) = self.win.as_ref().map_or((false, false), |w| {
            (
                w.window.has_pending_hide(),
                w.native.hidden_drawable_drain.is_draining(),
            )
        });
        is_detach_blocked(self.in_draw, pending_hide, draining)
    }

    /// Arms the opt-in `release_surface_when_hidden` deadline when the window is away and eligible.
    pub(super) fn note_hidden_surface_away(&mut self, now: Instant) {
        let Some(after) = self.release_surface_hidden else {
            return;
        };
        if !self.eligible_for_hidden_surface_detach() {
            return;
        }
        let effects = step(
            &mut self.hidden_surface_seq,
            &mut self.hidden_surface,
            HiddenSurfaceEvent::Away { now, after },
        );
        debug_assert!(effects.is_empty());
    }

    /// Retries a [`HiddenSurface::Deferred`] detach once a pending native full-screen exit, active
    /// draw, or in-flight drawable drain clears, or cancels it if the window is no longer eligible.
    pub(super) fn poll_deferred_hidden_surface(&mut self) {
        if !self.hidden_surface.is_deferred() {
            return;
        }
        if !self.eligible_for_hidden_surface_detach() {
            self.reset_hidden_surface();
            return;
        }
        let blocked = self.hidden_surface_detach_blocked();
        for effect in step(
            &mut self.hidden_surface_seq,
            &mut self.hidden_surface,
            HiddenSurfaceEvent::RetryDeferred { blocked },
        ) {
            if effect == HiddenSurfaceEffect::Detach {
                self.detach_hidden_surface();
            }
        }
    }

    /// Cancels a pending/deferred surface detach, or recreates an intentionally detached surface
    /// on the existing `Gpu` and `Renderer`. Returns `true` when a detached surface was recreated.
    pub(super) fn note_hidden_surface_shown(&mut self) -> bool {
        if self.hidden_surface == HiddenSurface::Attached {
            return false;
        }
        let mut recreated = false;
        for effect in step(
            &mut self.hidden_surface_seq,
            &mut self.hidden_surface,
            HiddenSurfaceEvent::Shown,
        ) {
            if effect == HiddenSurfaceEffect::Recreate {
                match self.restore_hidden_surface_inner() {
                    RestoreOutcome::Restored => recreated = true,
                    RestoreOutcome::FallbackToRecovery => {
                        if let Some(w) = self.win.as_ref() {
                            w.request_redraw();
                        }
                    }
                    RestoreOutcome::Deferred => {}
                }
            }
        }
        recreated
    }

    /// Restores a detached surface from `Host::replace_lost_surface` ahead of loss-policy checks,
    /// skipping recreation if the window is still away and natively occluded (unless primed).
    pub(super) fn restore_hidden_surface_for_frame(&mut self) -> RestoreOutcome {
        let still_occluded_away = self.win.as_ref().is_some_and(|w| {
            !w.native.prime.presumes() && w.natively_occluded()
        }) && self.is_away_for_hidden_surface();
        if still_occluded_away {
            return RestoreOutcome::Deferred;
        }
        self.restore_hidden_surface_inner()
    }

    fn restore_hidden_surface_inner(&mut self) -> RestoreOutcome {
        use super::gpu_loss::SameDeviceRecreate;
        match self.try_recreate_surface_same_device(true) {
            SameDeviceRecreate::Recreated => {
                self.reset_hidden_surface();
                self.sync_macos_window_background();
                RestoreOutcome::Restored
            }
            SameDeviceRecreate::Suspended => RestoreOutcome::Deferred,
            SameDeviceRecreate::Cancelled => {
                self.reset_hidden_surface();
                RestoreOutcome::Deferred
            }
            SameDeviceRecreate::Failed(kind, msg) => {
                self.reset_hidden_surface();
                if self.is_terminal_gpu_policy() {
                    self.latch_loss_latch(kind, msg);
                    RestoreOutcome::Deferred
                } else {
                    RestoreOutcome::FallbackToRecovery
                }
            }
        }
    }

    /// Synchronizes cover, drawable shrink, and opt-in surface detach right after a whole-app
    /// `Tx::hide_app` / `Tx::unhide_app` request takes effect on `NSApp`.
    pub(super) fn on_macos_app_hide_applied(&mut self, req: crate::AppHideRequest) {
        if self.life.finished() || self.launcher() {
            return;
        }
        match req {
            crate::AppHideRequest::Hide => {
                if !crate::platform::reopen::is_hidden() {
                    return;
                }
                if self.life.shown() {
                    self.set_cover(crate::window::state::Cover::System, true);
                    self.shrink_macos_unseen_drawable();
                }
                self.note_hidden_surface_away(crate::time::now());
            }
            crate::AppHideRequest::Unhide => {
                if crate::platform::reopen::is_hidden() {
                    return;
                }
                let _ = self.recover_stale_macos_system_cover();
                if self.life.uncovered() && !self.is_minimized_now() {
                    let _ = self.note_hidden_surface_shown();
                }
            }
        }
    }

    /// Drops `Win::surface` (and `LayerHook` first so its strong `Retained` handle cannot keep the
    /// `CAMetalLayer` alive) while keeping `NSWindow`, `Gpu`, and `Renderer` intact.
    fn detach_hidden_surface(&mut self) {
        self.revoke_stall_present();
        self.assert_no_live_frame_texture();
        let shown = self.life.shown();
        let still_busy = {
            let Some(w) = self.win.as_mut() else {
                self.reset_hidden_surface();
                return;
            };
            if w.surface.is_none() {
                self.reset_hidden_surface();
                return;
            }
            if w.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk {
                w.retry_hidden_drawable_shrink_internal()
            } else {
                let ev = if shown {
                    crate::window::surface::HiddenDrawableEvent::Unseen
                } else {
                    crate::window::surface::HiddenDrawableEvent::Hide
                };
                w.shrink_hidden_drawable_internal(ev)
            }
        };
        if still_busy {
            let _ = step(
                &mut self.hidden_surface_seq,
                &mut self.hidden_surface,
                HiddenSurfaceEvent::Defer,
            );
            self.arm_macos_hidden_drawable_retire(crate::time::now());
            return;
        }
        let Some(w) = self.win.as_mut() else {
            self.reset_hidden_surface();
            return;
        };
        w.stop_pacing();
        w.backoff_step(crate::window::surface::BackoffEvent::Lapsed);
        w.alpha = None;
        w.corners = None;
        w.presented = None;
        w.damage.reset();
        w.surface_ok = false;
        w.native.hidden_drawable_drain.clear();
        w.native.system_cover_shrink_at = None;
        w.native.slot_wake.detach_surface(w.surface.as_ref());
        // Drop `LayerHook` before `MetalSurface` so the original ObjC class is restored and no
        // strong reference keeps the detached `RuneMetalObserverLayer` (and its `CAImageQueue`) alive.
        w.native.present = None;
        drop(w.surface.take());
        self.frame_presented.reset();
        let mut discarded = Vec::new();
        self.after_presented.on_surface_replaced(&mut discarded);
        if let Some(log) = w.native.present_log.as_ref() {
            log.clear_callbacks();
        }
        if !discarded.is_empty() {
            self.deliver_window_after_presented(discarded);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(
        seq: &mut Seq,
        state: &mut HiddenSurface,
        event: HiddenSurfaceEvent,
    ) -> Vec<HiddenSurfaceEffect> {
        step(seq, state, event).into_iter().collect()
    }

    #[test]
    fn arms_once_ignores_early_or_stale_wake_and_detaches_when_due() {
        let mut seq = Seq::new();
        let mut state = HiddenSurface::default();
        let t0 = crate::time::now();
        let delay = Duration::from_secs(5);

        assert!(run(&mut seq, &mut state, HiddenSurfaceEvent::Away { now: t0, after: delay }).is_empty());
        let (attempt, due) = state.waiting().expect("armed");
        assert_eq!(due, t0 + delay);
        assert_eq!(state.deadline(), Some(due));

        // Duplicate Away does not postpone the existing deadline.
        assert!(run(
            &mut seq,
            &mut state,
            HiddenSurfaceEvent::Away { now: t0 + Duration::from_secs(3), after: delay },
        ).is_empty());
        assert_eq!(state.waiting(), Some((attempt, due)));

        // Early wake is a no-op.
        assert!(run(
            &mut seq,
            &mut state,
            HiddenSurfaceEvent::Woke { attempt, now: due - Duration::from_millis(1), blocked: false },
        ).is_empty());
        assert!(!state.is_detached());

        // Quick show cancels cleanly; a stale wake from the old attempt is ignored after re-arming.
        assert!(run(&mut seq, &mut state, HiddenSurfaceEvent::Shown).is_empty());
        assert_eq!(state, HiddenSurface::Attached);
        assert!(run(&mut seq, &mut state, HiddenSurfaceEvent::Away { now: t0, after: delay }).is_empty());
        let (attempt2, due2) = state.waiting().expect("re-armed");
        assert_ne!(attempt, attempt2);
        assert!(run(
            &mut seq,
            &mut state,
            HiddenSurfaceEvent::Woke { attempt, now: due2, blocked: false },
        ).is_empty());

        // Matching due wake detaches.
        assert_eq!(
            run(&mut seq, &mut state, HiddenSurfaceEvent::Woke { attempt: attempt2, now: due2, blocked: false }),
            vec![HiddenSurfaceEffect::Detach],
        );
        assert!(state.is_detached());
        assert_eq!(state.deadline(), None);
    }

    #[test]
    fn defers_without_spinning_when_blocked_and_cancels_on_show() {
        let mut seq = Seq::new();
        let mut state = HiddenSurface::default();
        let t0 = crate::time::now();
        let delay = Duration::from_secs(2);

        assert!(run(&mut seq, &mut state, HiddenSurfaceEvent::Away { now: t0, after: delay }).is_empty());
        let (attempt, due) = state.waiting().expect("armed");

        // Blocked (e.g. pending native full-screen exit or in-flight drawable): defer, clear deadline.
        assert!(run(
            &mut seq,
            &mut state,
            HiddenSurfaceEvent::Woke { attempt, now: due, blocked: true },
        ).is_empty());
        assert!(state.is_deferred());
        assert_eq!(state.deadline(), None);

        // Still blocked stays deferred.
        assert!(run(&mut seq, &mut state, HiddenSurfaceEvent::RetryDeferred { blocked: true }).is_empty());
        assert!(state.is_deferred());

        // Once unblocked, detaches; if a drawable turns out busy, Defer returns to Deferred.
        assert_eq!(
            run(&mut seq, &mut state, HiddenSurfaceEvent::RetryDeferred { blocked: false }),
            vec![HiddenSurfaceEffect::Detach],
        );
        assert!(state.is_detached());
        assert!(run(&mut seq, &mut state, HiddenSurfaceEvent::Defer).is_empty());
        assert!(state.is_deferred());

        // Re-showing while deferred cancels without recreating.
        assert!(run(&mut seq, &mut state, HiddenSurfaceEvent::Shown).is_empty());
        assert_eq!(state, HiddenSurface::Attached);
    }

    #[test]
    fn shown_keeps_detached_until_reset_and_duration_max_does_not_overflow() {
        let mut seq = Seq::new();
        let mut state = HiddenSurface::default();
        let t0 = crate::time::now();

        assert!(run(
            &mut seq,
            &mut state,
            HiddenSurfaceEvent::Away { now: t0, after: Duration::MAX },
        ).is_empty());
        assert_eq!(state, HiddenSurface::Attached);

        assert!(run(
            &mut seq,
            &mut state,
            HiddenSurfaceEvent::Away { now: t0, after: Duration::ZERO },
        ).is_empty());
        let (attempt, due) = state.waiting().expect("armed");
        assert_eq!(
            run(&mut seq, &mut state, HiddenSurfaceEvent::Woke { attempt, now: due, blocked: false }),
            vec![HiddenSurfaceEffect::Detach],
        );

        // Stays Detached until Reset so a suspended 0x0 restore retries cleanly.
        assert_eq!(
            run(&mut seq, &mut state, HiddenSurfaceEvent::Shown),
            vec![HiddenSurfaceEffect::Recreate],
        );
        assert!(state.is_detached());
        assert_eq!(
            run(&mut seq, &mut state, HiddenSurfaceEvent::Shown),
            vec![HiddenSurfaceEffect::Recreate],
        );
        assert!(run(&mut seq, &mut state, HiddenSurfaceEvent::Reset).is_empty());
        assert_eq!(state, HiddenSurface::Attached);
    }

    #[test]
    fn away_blocker_and_eligibility_predicates() {
        assert!(!is_away_for_surface_release(true, false, false));
        assert!(is_away_for_surface_release(false, false, false));
        assert!(is_away_for_surface_release(true, true, false));
        assert!(is_away_for_surface_release(true, false, true));

        assert!(!is_detach_blocked(false, false, false));
        assert!(is_detach_blocked(true, false, false));
        assert!(is_detach_blocked(false, true, false));
        assert!(is_detach_blocked(false, false, true));

        assert!(can_detach_hidden_surface(true, false, false, false, false, true, true, false, false));
        assert!(!can_detach_hidden_surface(false, false, false, false, false, true, true, false, false));
        assert!(!can_detach_hidden_surface(true, true, false, false, false, true, true, false, false));
        assert!(!can_detach_hidden_surface(true, false, true, false, false, true, true, false, false));
        assert!(!can_detach_hidden_surface(true, false, false, true, false, true, true, false, false));
        assert!(!can_detach_hidden_surface(true, false, false, false, true, true, true, false, false));
        assert!(!can_detach_hidden_surface(true, false, false, false, false, false, true, false, false));
        assert!(!can_detach_hidden_surface(true, false, false, false, false, true, false, false, false));
        assert!(!can_detach_hidden_surface(true, false, false, false, false, true, true, true, false));
        assert!(!can_detach_hidden_surface(true, false, false, false, false, true, true, false, true));
    }

    #[test]
    fn app_and_window_spec_builders_default_none_and_set_duration() {
        let app = crate::App::new(crate::AppSpec::new("main", (320.0, 200.0), || (), |_, _| crate::el::el()));
        assert_eq!(app.release_surface_hidden, None);
        let delay = Duration::from_secs(10);
        assert_eq!(app.release_surface_when_hidden(delay).release_surface_hidden, Some(delay));

        let spec = crate::WindowSpec::new(
            "secondary",
            crate::AppSpec::new("secondary", (320.0, 200.0), || (), |_, _| crate::el::el()),
        );
        assert_eq!(spec.app.release_surface_hidden, None);
        assert_eq!(spec.release_surface_when_hidden(delay).app.release_surface_hidden, Some(delay));
    }
}
