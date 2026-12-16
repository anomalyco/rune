//! Explicit state machine for opt-in GPU device release while a window stays minimized
//! (`App::release_gpu_when_minimized` / `WindowSpec::release_gpu_when_minimized`).
//!
//! Keeps the native window, node tree, focus, scroll state, and timers intact while releasing
//! the swap-chain surface, `Renderer`, and `Gpu` after the window stays minimized for `after`.
//! Restoring the window reattaches in the remembered [`GpuMode`] ahead of device-loss checks so
//! intentional releases never trip `GpuLossPolicy::Terminal` or burn `SurfaceRetries` strikes.

use std::time::Duration;

use super::Host;
use crate::gpu::fallback::GpuMode;
use crate::machine::{Attempt, Effects, Seq};
use crate::render::Gpu;
use crate::time::Instant;

/// Lifecycle state of a window's GPU while the window is minimized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) enum MinimizedGpu {
    /// GPU is kept (window is not minimized, or `release_gpu_when_minimized` is unset / inactive).
    #[default]
    Kept,
    /// Window is minimized and waiting until `due` to release its live GPU.
    Waiting { attempt: Attempt, due: Instant },
    /// Live GPU was intentionally released while minimized; remembers `mode` for restore.
    Released { mode: GpuMode },
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum MinimizedGpuEvent {
    /// Window entered or remained minimized at `now` with configured release delay `after`.
    Minimized { now: Instant, after: Duration },
    /// Window left the minimized state (unminimize, uncover, or non-zero resize).
    Restored,
    /// Event loop woke at `now` while the window is still minimized with active `mode`.
    Woke { attempt: Attempt, now: Instant, mode: GpuMode },
    /// GPU was reattached (or window recreated/torn down), returning the machine to `Kept`.
    Reattached,
}

/// Side effects requested by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum MinimizedGpuEffect {
    /// Intentionally release the live GPU device, renderer, and surface (`Host::release_live_gpu`).
    Release,
    /// Reattach the GPU device, renderer, and surface in `mode` ahead of loss-policy checks.
    Reattach(GpuMode),
}

impl MinimizedGpu {
    /// Event-loop wake deadline when waiting to release a minimized window's GPU.
    #[inline]
    pub(in crate::window) const fn deadline(self) -> Option<Instant> {
        match self {
            Self::Waiting { due, .. } => Some(due),
            Self::Kept | Self::Released { .. } => None,
        }
    }

    /// Pending wait token and deadline, when in [`Self::Waiting`].
    #[inline]
    pub(in crate::window) const fn waiting(self) -> Option<(Attempt, Instant)> {
        match self {
            Self::Waiting { attempt, due } => Some((attempt, due)),
            Self::Kept | Self::Released { .. } => None,
        }
    }

    /// Whether the live GPU is currently intentionally released while minimized.
    #[inline]
    pub(in crate::window) const fn is_released(self) -> bool {
        matches!(self, Self::Released { .. })
    }

    /// Remembered [`GpuMode`] when in [`Self::Released`].
    #[inline]
    pub(in crate::window) const fn released_mode(self) -> Option<GpuMode> {
        match self {
            Self::Released { mode } => Some(mode),
            Self::Kept | Self::Waiting { .. } => None,
        }
    }
}

/// Pure state-machine transition for [`MinimizedGpu`].
///
/// - Entering `Minimized` from `Kept` arms `Waiting { attempt, due: now + after }` (no-op if
///   already `Waiting` or `Released`, or if `now + after` overflows `Instant`).
/// - `Woke` with matching `attempt` and `now >= due` transitions `Waiting -> Released { mode }`
///   and emits [`MinimizedGpuEffect::Release`]; stale attempts or early wakes are no-ops.
/// - `Restored` cancels `Waiting -> Kept` without emitting any effect, and while `Released { mode }`
///   emits [`MinimizedGpuEffect::Reattach`] while staying `Released { mode }` until `Reattached`
///   confirms reattach succeeded (so a temporarily suspended `0x0` restore retries cleanly without
///   burning device-loss strikes).
/// - `Reattached` returns any state to `Kept`.
pub(in crate::window) fn step(
    seq: &mut Seq,
    state: &mut MinimizedGpu,
    event: MinimizedGpuEvent,
) -> Effects<MinimizedGpuEffect> {
    use MinimizedGpu as S;
    use MinimizedGpuEffect as Eff;
    use MinimizedGpuEvent as Ev;
    match (*state, event) {
        (S::Kept, Ev::Minimized { now, after }) => {
            let Some(due) = now.checked_add(after) else {
                return Effects::none();
            };
            let attempt = seq.next();
            *state = S::Waiting { attempt, due };
            Effects::none()
        }
        (S::Waiting { .. } | S::Released { .. }, Ev::Minimized { .. }) => Effects::none(),
        (S::Waiting { attempt, due }, Ev::Woke { attempt: woke, now, mode })
            if attempt == woke && now >= due =>
        {
            *state = S::Released { mode };
            Effects::one(Eff::Release)
        }
        (S::Waiting { .. } | S::Kept | S::Released { .. }, Ev::Woke { .. }) => Effects::none(),
        (S::Waiting { .. }, Ev::Restored) => {
            *state = S::Kept;
            Effects::none()
        }
        (S::Released { mode }, Ev::Restored) => Effects::one(Eff::Reattach(mode)),
        (S::Kept, Ev::Restored) => Effects::none(),
        (S::Kept | S::Waiting { .. } | S::Released { .. }, Ev::Reattached) => {
            *state = S::Kept;
            Effects::none()
        }
    }
}

/// Whether a native window's minimized flag (Win32 `IsIconic`, AppKit `isMiniaturized`, X11
/// `_NET_WM_STATE_HIDDEN`) or zero-sized inner rect indicates the window is minimized.
#[inline]
pub(in crate::window) const fn is_minimized_for_gpu_release(
    minimized: bool,
    inner_size: (u32, u32),
) -> bool {
    minimized || inner_size.0 == 0 || inner_size.1 == 0
}

/// Whether releasing a window's `Arc<Gpu>` should evict `gpu_pool`: true when this host is the
/// sole remaining owner (`strong_count <= 1`) or the device is already lost; false when a live
/// sibling window still shares the healthy pooled device.
#[inline]
pub(in crate::window) const fn should_evict_gpu_pool(strong_count: usize, gpu_lost: bool) -> bool {
    strong_count <= 1 || gpu_lost
}

/// Whether a window is eligible to arm or perform an intentional minimized GPU release.
///
/// Requires a shown, non-finished, non-launcher window under `GpuLossPolicy::Recover`
/// (`!terminal_policy && !gpu_loss_failed`) with a live, healthy GPU (`!gpu.is_lost()`), so
/// genuinely lost devices still count against `SurfaceRetries` and `GpuLossPolicy::Terminal`
/// windows never replace their device.
#[inline]
pub(in crate::window) const fn can_release_minimized_gpu(
    shown: bool,
    finished: bool,
    terminal_policy: bool,
    gpu_loss_failed: bool,
    launcher: bool,
    has_healthy_gpu: bool,
) -> bool {
    shown && !finished && !terminal_policy && !gpu_loss_failed && !launcher && has_healthy_gpu
}

impl Host {
    /// Whether this host's live native window currently reports minimized or zero-sized geometry.
    pub(in crate::window) fn is_minimized_now(&self) -> bool {
        self.win.as_ref().is_some_and(|w| {
            let s = w.window.inner_size();
            is_minimized_for_gpu_release(w.is_minimized_native(), (s.width, s.height))
        })
    }

    /// Current GPU tier (`Hardware` vs `Software`) remembered across minimized GPU release.
    fn current_gpu_mode(&self) -> GpuMode {
        if self
            .gpu
            .as_ref()
            .is_some_and(|(gpu, _)| gpu.adapter.get_info().device_type == rune_gpu::DeviceType::Cpu)
        {
            GpuMode::Software
        } else {
            self.win
                .as_ref()
                .and_then(|w| w.surface_retries.mode())
                .unwrap_or(GpuMode::Hardware)
        }
    }

    /// Whether this host currently satisfies all preconditions for an intentional minimized release.
    fn eligible_for_minimized_gpu_release(&self) -> bool {
        let has_healthy_gpu = self.gpu.as_ref().is_some_and(|(gpu, _)| !gpu.is_lost());
        can_release_minimized_gpu(
            self.life.shown(),
            self.life.finished(),
            self.is_terminal_gpu_policy(),
            self.gpu_loss_failed(),
            self.launcher(),
            has_healthy_gpu,
        )
    }

    /// Notes that the window entered (or remained) minimized at `now`, arming the opt-in
    /// `release_gpu_when_minimized` deadline when eligible.
    pub(in crate::window) fn note_window_minimized(&mut self, now: Instant) {
        let Some(after) = self.release_gpu_minimized else {
            return;
        };
        if !self.eligible_for_minimized_gpu_release() {
            return;
        }
        let effects = step(
            &mut self.minimized_gpu_seq,
            &mut self.minimized_gpu,
            MinimizedGpuEvent::Minimized { now, after },
        );
        debug_assert!(effects.is_empty());
    }

    /// Notes that the window is restoring from minimized state: cancels a pending `Waiting` timer,
    /// or reattaches the released GPU in its remembered [`GpuMode`] ahead of loss-policy checks.
    pub(in crate::window) fn note_window_restored(&mut self) {
        if self.minimized_gpu == MinimizedGpu::Kept {
            return;
        }
        for effect in step(
            &mut self.minimized_gpu_seq,
            &mut self.minimized_gpu,
            MinimizedGpuEvent::Restored,
        ) {
            match effect {
                MinimizedGpuEffect::Release => self.release_live_gpu(),
                MinimizedGpuEffect::Reattach(mode) => {
                    if self.restore_minimized_gpu(mode)
                        && let Some(w) = self.win.as_ref()
                    {
                        w.request_redraw();
                    }
                }
            }
        }
    }

    /// Cancels a pending `Waiting` timer when a window hides while keeping its native window alive,
    /// preserving `Released { mode }` so a later `show` restores cleanly without loss strikes.
    pub(in crate::window) fn cancel_minimized_gpu_wait(&mut self) {
        if matches!(self.minimized_gpu, MinimizedGpu::Waiting { .. }) {
            self.reset_minimized_gpu();
        }
    }

    /// Resets `MinimizedGpu` to `Kept` (after reattach succeeds, or when the native window is
    /// created, released, destroyed, finished, or terminally latched).
    pub(in crate::window) fn reset_minimized_gpu(&mut self) {
        if self.minimized_gpu == MinimizedGpu::Kept {
            return;
        }
        let effects = step(
            &mut self.minimized_gpu_seq,
            &mut self.minimized_gpu,
            MinimizedGpuEvent::Reattached,
        );
        debug_assert!(effects.is_empty());
    }

    /// Advances a due `MinimizedGpu::Waiting` deadline on event-loop wake (`new_events_in_turn`),
    /// releasing the live GPU only if the window is still shown, healthy, non-terminal, and
    /// minimized.
    pub(in crate::window) fn tick_minimized_gpu(&mut self, now: Instant) {
        let Some((attempt, due)) = self.minimized_gpu.waiting() else {
            return;
        };
        if now < due {
            return;
        }
        if !self.eligible_for_minimized_gpu_release() {
            self.reset_minimized_gpu();
            return;
        }
        if !self.is_minimized_now() {
            self.note_window_restored();
            return;
        }
        let mode = self.current_gpu_mode();
        for effect in step(
            &mut self.minimized_gpu_seq,
            &mut self.minimized_gpu,
            MinimizedGpuEvent::Woke { attempt, now, mode },
        ) {
            match effect {
                MinimizedGpuEffect::Release => self.release_live_gpu(),
                MinimizedGpuEffect::Reattach(mode) => {
                    let _ = self.restore_minimized_gpu(mode);
                }
            }
        }
    }

    /// Reattaches a window whose GPU was intentionally released while minimized (`Released { mode }`),
    /// ahead of device-loss policy checks so clean releases never burn `SurfaceRetries` strikes.
    pub(in crate::window) fn restore_minimized_gpu(&mut self, mode: GpuMode) -> bool {
        let result = self.reattach(mode);
        if !matches!(&result, Err(err) if err.is_suspended()) {
            self.reset_minimized_gpu();
        }
        self.finish_reattach(
            result,
            crate::time::now(),
            Gpu::env_fallback_policy(),
            crate::gpu::fallback::software_fallback_available(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        MinimizedGpu, MinimizedGpuEffect, MinimizedGpuEvent, can_release_minimized_gpu,
        is_minimized_for_gpu_release, should_evict_gpu_pool, step,
    };
    use crate::gpu::fallback::GpuMode;
    use crate::machine::{Attempt, Effects, Seq};

    #[test]
    fn minimize_deadline_wake_release_restore_reattach_cycle() {
        let mut seq = Seq::new();
        let mut state = MinimizedGpu::default();
        let t0 = crate::time::now();
        let after = Duration::from_secs(30);

        assert_eq!(state, MinimizedGpu::Kept);
        assert_eq!(state.deadline(), None);
        assert!(!state.is_released());
        assert_eq!(state.released_mode(), None);

        // Minimize arms Waiting with a fresh Attempt and due = t0 + after.
        let eff = step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t0, after });
        assert_eq!(eff, Effects::none());
        let (attempt, due) = state.waiting().expect("must enter Waiting");
        assert_eq!(attempt, Attempt(1));
        assert_eq!(due, t0 + after);
        assert_eq!(state.deadline(), Some(t0 + after));

        // Duplicate Minimized while Waiting keeps the original attempt and deadline.
        let eff = step(
            &mut seq,
            &mut state,
            MinimizedGpuEvent::Minimized { now: t0 + Duration::from_secs(5), after },
        );
        assert_eq!(eff, Effects::none());
        assert_eq!(state, MinimizedGpu::Waiting { attempt: Attempt(1), due: t0 + after });

        // Early wake before due does nothing.
        let eff = step(
            &mut seq,
            &mut state,
            MinimizedGpuEvent::Woke {
                attempt: Attempt(1),
                now: t0 + Duration::from_secs(29),
                mode: GpuMode::Hardware,
            },
        );
        assert_eq!(eff, Effects::none());
        assert_eq!(state, MinimizedGpu::Waiting { attempt: Attempt(1), due: t0 + after });

        // Wake at due transitions Waiting -> Released { Hardware } and emits Release.
        let eff = step(
            &mut seq,
            &mut state,
            MinimizedGpuEvent::Woke {
                attempt: Attempt(1),
                now: t0 + after,
                mode: GpuMode::Hardware,
            },
        );
        assert_eq!(eff, Effects::one(MinimizedGpuEffect::Release));
        assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });
        assert!(state.is_released());
        assert_eq!(state.released_mode(), Some(GpuMode::Hardware));
        assert_eq!(state.deadline(), None);

        // Extra Minimized or Woke while Released is a no-op.
        assert_eq!(
            step(
                &mut seq,
                &mut state,
                MinimizedGpuEvent::Minimized { now: t0 + after + Duration::from_secs(1), after },
            ),
            Effects::none()
        );
        assert_eq!(
            step(
                &mut seq,
                &mut state,
                MinimizedGpuEvent::Woke {
                    attempt: Attempt(1),
                    now: t0 + after + Duration::from_secs(2),
                    mode: GpuMode::Software,
                },
            ),
            Effects::none()
        );
        assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });

        // Restore while Released emits Reattach(mode) and stays Released until Reattached confirms.
        let eff = step(&mut seq, &mut state, MinimizedGpuEvent::Restored);
        assert_eq!(eff, Effects::one(MinimizedGpuEffect::Reattach(GpuMode::Hardware)));
        assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });

        // If first restore was suspended at 0x0, a second Restored retries cleanly.
        let eff = step(&mut seq, &mut state, MinimizedGpuEvent::Restored);
        assert_eq!(eff, Effects::one(MinimizedGpuEffect::Reattach(GpuMode::Hardware)));
        assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });

        // Reattached returns the state machine to Kept.
        let eff = step(&mut seq, &mut state, MinimizedGpuEvent::Reattached);
        assert_eq!(eff, Effects::none());
        assert_eq!(state, MinimizedGpu::Kept);
    }

    #[test]
    fn early_restore_cancels_waiting_and_rejects_stale_attempt() {
        let mut seq = Seq::new();
        let mut state = MinimizedGpu::default();
        let t0 = crate::time::now();
        let after = Duration::from_secs(10);

        step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t0, after });
        let (first_attempt, _) = state.waiting().expect("waiting on first minimize");
        assert_eq!(first_attempt, Attempt(1));

        // Restoring before the deadline cancels Waiting with zero side effects.
        let eff = step(&mut seq, &mut state, MinimizedGpuEvent::Restored);
        assert_eq!(eff, Effects::none());
        assert_eq!(state, MinimizedGpu::Kept);

        // Restoring while already Kept is a no-op.
        assert_eq!(step(&mut seq, &mut state, MinimizedGpuEvent::Restored), Effects::none());
        assert_eq!(state, MinimizedGpu::Kept);

        // Re-minimizing gets a fresh Attempt(2).
        let t1 = t0 + Duration::from_secs(15);
        step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t1, after });
        let (second_attempt, due2) = state.waiting().expect("waiting on second minimize");
        assert_eq!(second_attempt, Attempt(2));
        assert_eq!(due2, t1 + after);

        // Stale Attempt(1) firing even past due2 must be ignored.
        let eff = step(
            &mut seq,
            &mut state,
            MinimizedGpuEvent::Woke {
                attempt: first_attempt,
                now: due2 + Duration::from_secs(1),
                mode: GpuMode::Hardware,
            },
        );
        assert_eq!(eff, Effects::none());
        assert_eq!(state, MinimizedGpu::Waiting { attempt: second_attempt, due: due2 });

        // Matching Attempt(2) at due2 releases cleanly.
        let eff = step(
            &mut seq,
            &mut state,
            MinimizedGpuEvent::Woke {
                attempt: second_attempt,
                now: due2,
                mode: GpuMode::Software,
            },
        );
        assert_eq!(eff, Effects::one(MinimizedGpuEffect::Release));
        assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Software });

        // Restoring preserves Software mode.
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Restored),
            Effects::one(MinimizedGpuEffect::Reattach(GpuMode::Software))
        );
    }

    #[test]
    fn repeated_minimize_release_restore_cycles_advance_attempt_monotonically() {
        let mut seq = Seq::new();
        let mut state = MinimizedGpu::default();
        let mut now = crate::time::now();
        let after = Duration::from_secs(5);

        for cycle in 1..=8u32 {
            let mode = if cycle % 2 == 0 { GpuMode::Software } else { GpuMode::Hardware };
            assert_eq!(
                step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now, after }),
                Effects::none()
            );
            let (attempt, due) = state.waiting().expect("waiting");
            assert_eq!(attempt, Attempt(cycle));
            now = due;
            assert_eq!(
                step(&mut seq, &mut state, MinimizedGpuEvent::Woke { attempt, now, mode }),
                Effects::one(MinimizedGpuEffect::Release)
            );
            assert_eq!(state, MinimizedGpu::Released { mode });
            assert_eq!(
                step(&mut seq, &mut state, MinimizedGpuEvent::Restored),
                Effects::one(MinimizedGpuEffect::Reattach(mode))
            );
            assert_eq!(
                step(&mut seq, &mut state, MinimizedGpuEvent::Reattached),
                Effects::none()
            );
            assert_eq!(state, MinimizedGpu::Kept);
            now += Duration::from_secs(1);
        }
    }

    #[test]
    fn zero_delay_and_overflow_delay_handle_boundaries_safely() {
        let mut seq = Seq::new();
        let mut state = MinimizedGpu::default();
        let t0 = crate::time::now();

        // Duration::MAX overflows Instant::checked_add -> safely stays Kept.
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t0, after: Duration::MAX }),
            Effects::none()
        );
        assert_eq!(state, MinimizedGpu::Kept);

        // Duration::ZERO arms Waiting with due == now so immediate wake releases.
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t0, after: Duration::ZERO }),
            Effects::none()
        );
        let (attempt, due) = state.waiting().expect("waiting at zero delay");
        assert_eq!(due, t0);
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Woke { attempt, now: t0, mode: GpuMode::Hardware }),
            Effects::one(MinimizedGpuEffect::Release)
        );
        assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });
    }

    #[test]
    fn minimized_detection_and_pool_eviction_predicates() {
        // Win32 IsIconic or zero-size inner rect counts as minimized; non-zero visible does not.
        assert!(is_minimized_for_gpu_release(true, (1280, 800)));
        assert!(is_minimized_for_gpu_release(true, (0, 0)));
        assert!(is_minimized_for_gpu_release(false, (0, 0)));
        assert!(is_minimized_for_gpu_release(false, (0, 800)));
        assert!(is_minimized_for_gpu_release(false, (1280, 0)));
        assert!(!is_minimized_for_gpu_release(false, (1280, 800)));

        // Unshared or lost GPU evicts gpu_pool; healthy shared GPU stays pooled for siblings.
        assert!(should_evict_gpu_pool(1, false));
        assert!(should_evict_gpu_pool(0, false));
        assert!(should_evict_gpu_pool(2, true));
        assert!(!should_evict_gpu_pool(2, false));
        assert!(!should_evict_gpu_pool(4, false));

        // Eligibility requires shown, non-finished, Recover (non-terminal), unlatched, non-launcher, healthy GPU.
        assert!(can_release_minimized_gpu(true, false, false, false, false, true));
        assert!(!can_release_minimized_gpu(false, false, false, false, false, true), "hidden refused");
        assert!(!can_release_minimized_gpu(true, true, false, false, false, true), "finished refused");
        assert!(!can_release_minimized_gpu(true, false, true, false, false, true), "Terminal policy refused");
        assert!(!can_release_minimized_gpu(true, false, false, true, false, true), "latched failure refused");
        assert!(!can_release_minimized_gpu(true, false, false, false, true, true), "launcher refused");
        assert!(!can_release_minimized_gpu(true, false, false, false, false, false), "lost or missing GPU refused");
    }

    #[test]
    fn app_and_window_spec_builders_default_none_and_set_duration() {
        let default_app = crate::App::new(crate::AppSpec::new("main", (320.0, 200.0), || (), |_, _| crate::el()));
        assert_eq!(default_app.release_gpu_minimized, None);

        let delay = Duration::from_secs(45);
        let opted_in_app = default_app.release_gpu_when_minimized(delay);
        assert_eq!(opted_in_app.release_gpu_minimized, Some(delay));

        let spec = crate::WindowSpec::new(
            "secondary",
            crate::AppSpec::new("secondary", (320.0, 200.0), || (), |_, _| crate::el()),
        );
        assert_eq!(spec.app.release_gpu_minimized, None);
        let spec = spec.release_gpu_when_minimized(delay);
        assert_eq!(spec.app.release_gpu_minimized, Some(delay));
    }
}
