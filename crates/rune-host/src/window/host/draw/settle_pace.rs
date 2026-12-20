//! Non-idle frame settlement pacing: bounds feedbackless desktop GPU presentation (Xvfb,
//! llvmpipe, headless Wayland, unblocked software RDP/VNC) with one future deadline on the
//! validated display refresh grid (60 Hz fallback) while keeping authoritative compositor
//! feedback (Wayland `wl_surface.frame`, Windows DXGI `Slot`, Metal `DisplayLink`, X11 CPU
//! backoff) unthrottled and input/timer wakes immediate.

use super::*;
#[cfg(any(
    test, feature = "test-hooks",
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
))]
use std::time::Duration;

#[cfg(any(
    test, feature = "test-hooks",
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
))]
use crate::window::surface::poll_pace::{self, REFRESH_TTL, VSyncGrid};

#[cfg(any(
    test, feature = "test-hooks",
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
))]
#[doc(hidden)] pub mod machine {
    use super::{Duration, Instant, REFRESH_TTL, VSyncGrid, poll_pace};

    /// Consecutive immediate self-redrawn frames (no compositor wait and sub-refresh inter-present
    /// spacing) required before switching from authoritative compositor pacing to a single bounded
    /// refresh deadline. Set to `2` so a real 3-image hardware FIFO swap chain (`FRAME_LATENCY = 2`:
    /// 1 scanned-out + at most 1 free queued self-redraw before blocking on VBlank) never
    /// false-triggers, while feedbackless surfaces engage within 2 frames and stay within `<= 61`
    /// scheduled frames/s at 60 Hz.
    #[doc(hidden)] pub const UNPACED_STREAK: u8 = 2;

    /// Fallback software-paced frames in `Unpaced` mode before issuing one immediate `Probing`
    /// redraw when no explicit compositor callback or presentation signal has arrived.
    #[doc(hidden)] pub const UNPACED_PROBE_INTERVAL: u32 = 120;

    /// Active pacing mode of [`UnpacedPresent`].
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    #[doc(hidden)] pub enum UnpacedMode {
        /// Compositor/driver pacing is authoritative (real Wayland `wl_surface.frame`, Windows
        /// DXGI `Slot`, hardware X11 FIFO, or Metal `DisplayLink`). Self-redraws request
        /// immediately with zero software deadlines.
        #[default]
        Authoritative,
        /// Consistently immediate feedbackless non-idle presentation detected: self-redraws arm
        /// one future deadline on the validated refresh grid (60 Hz fallback when unknown/invalid).
        Unpaced { paced_frames: u32 },
        /// One-shot probe from `Unpaced`: issued a single immediate `request_redraw()` to verify
        /// whether authoritative compositor feedback has returned.
        Probing,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    #[doc(hidden)] pub enum FrameWakeKind {
        #[default]
        External,
        SelfImmediate,
        SelfDeferred {
            fired_at: Instant,
        },
    }

    /// Decision returned by [`UnpacedPresent`] when settling a non-idle frame.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[doc(hidden)] pub enum SettlePaceAction {
        /// Request the next frame immediately (`Window::request_redraw`).
        ImmediateRedraw,
        /// Do not request immediately; wake once at `Instant` (input and timers still wake sooner).
        DeferUntil(Instant),
    }

    /// Per-frame timing sample fed into [`UnpacedPresent::on_present_non_idle`].
    #[derive(Clone, Copy, Debug)]
    #[doc(hidden)] pub struct PresentTiming {
        #[doc(hidden)] pub frame_start: Instant,
        #[doc(hidden)] pub post_acquire: Instant,
        #[doc(hidden)] pub submitted: Instant,
        #[doc(hidden)] pub grid: VSyncGrid,
        #[doc(hidden)] pub external_wake: bool,
        #[doc(hidden)] pub vsync_enabled: bool,
        #[doc(hidden)] pub compositor_wait_armed: bool,
    }

    /// Bounds feedbackless non-idle presentation on desktop non-macOS GPU surfaces with one
    /// future deadline on the validated display refresh grid (60 Hz fallback) while keeping
    /// input/timer wakes immediate and handing control seamlessly back when compositor feedback
    /// returns.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    #[doc(hidden)] pub struct UnpacedPresent {
        #[doc(hidden)] pub mode: UnpacedMode,
        #[doc(hidden)] pub pending_deadline: Option<Instant>,
        #[doc(hidden)] pub scheduled_wake: FrameWakeKind,
        #[doc(hidden)] pub current_wake: FrameWakeKind,
        #[doc(hidden)] pub immediate_streak: u8,
        #[doc(hidden)] pub last_submitted: Option<Instant>,
        #[doc(hidden)] pub grid: Option<VSyncGrid>,
        #[doc(hidden)] pub grid_sampled_at: Option<Instant>,
        /// Earliest instant for a non-urgent, non-input redraw after an unpaced unchanged drop.
        #[doc(hidden)] pub unchanged_cooldown_until: Option<Instant>,
    }

    impl UnpacedPresent {
        #[cfg(any(test, feature = "test-hooks"))]
        #[doc(hidden)] pub fn mode(&self) -> UnpacedMode {
            self.mode
        }

        #[doc(hidden)] pub fn deadline(&self) -> Option<Instant> {
            self.pending_deadline
        }

        #[cfg_attr(
            not(any(
                target_os = "windows",
                all(
                    unix,
                    not(target_os = "macos"),
                    not(target_os = "ios"),
                    not(target_os = "android")
                ),
            )),
            allow(dead_code)
        )]
        #[inline]
        #[doc(hidden)] pub fn current_wake_deferred(&self) -> bool {
            matches!(self.current_wake, FrameWakeKind::SelfDeferred { .. })
        }

        #[cfg_attr(
            not(any(
                target_os = "windows",
                all(
                    unix,
                    not(target_os = "macos"),
                    not(target_os = "ios"),
                    not(target_os = "android")
                ),
            )),
            allow(dead_code)
        )]
        #[doc(hidden)] pub fn cached_grid(&self) -> Option<VSyncGrid> {
            self.grid
        }

        #[doc(hidden)] pub fn needs_grid_sample(&self, now: Instant) -> bool {
            match (self.grid, self.grid_sampled_at) {
                (Some(_), Some(at)) => now.saturating_duration_since(at) >= REFRESH_TTL,
                _ => true,
            }
        }

        /// Consumes a due deferred self-redraw deadline at `now`, returning `true` when the host
        /// should now request a redraw.
        #[doc(hidden)] pub fn take_due(&mut self, now: Instant) -> bool {
            if self.pending_deadline.is_some_and(|at| now >= at) {
                self.pending_deadline = None;
                if self.unchanged_cooldown_until.is_some_and(|at| now >= at) { self.unchanged_cooldown_until = None; }
                self.scheduled_wake = FrameWakeKind::SelfDeferred { fired_at: now };
                true
            } else {
                false
            }
        }

        /// Latches the wake origin when a frame enters `gate()` and cancels any superseded future
        /// self-redraw deadline (for example when user input or a timer woke the window early).
        #[doc(hidden)] pub fn on_frame_begin(&mut self, external_wake: bool) {
            self.pending_deadline = None;
            self.unchanged_cooldown_until = None;
            self.current_wake = if external_wake {
                FrameWakeKind::External
            } else {
                self.scheduled_wake
            };
            self.scheduled_wake = FrameWakeKind::External;
        }

        /// Clears pending self-redraw state when settling idle, hidden, covered, or missed.
        #[doc(hidden)] pub fn on_idle(&mut self) {
            self.pending_deadline = None;
            self.unchanged_cooldown_until = None;
            self.scheduled_wake = FrameWakeKind::External;
            self.current_wake = FrameWakeKind::External;
            self.immediate_streak = 0;
            self.last_submitted = None;
            self.grid = None;
            self.grid_sampled_at = None;
            if matches!(
                self.mode,
                UnpacedMode::Unpaced { .. } | UnpacedMode::Probing
            ) {
                self.mode = UnpacedMode::Unpaced { paced_frames: 0 };
            }
        }

        /// Resets to authoritative compositor pacing after a display, monitor, or surface change.
        #[doc(hidden)] pub fn on_display_changed(&mut self) {
            *self = Self::default();
        }

        /// Records an authoritative compositor frame callback or presentation signal (such as a
        /// Wayland frame/presentation callback or Windows DXGI wait completion), exiting `Unpaced`
        /// or `Probing` immediately without waiting for the 120-frame fallback probe.
        ///
        /// Returns `true` when a deferred self-redraw deadline was cancelled so the caller should
        /// immediately request a redraw; returns `false` when idle or no deadline was pending.
        #[doc(hidden)] pub fn on_compositor_feedback(&mut self) -> bool {
            let was_deferred = self.pending_deadline.take().is_some();
            self.unchanged_cooldown_until = None;
            self.mode = UnpacedMode::Authoritative;
            self.scheduled_wake = FrameWakeKind::External;
            self.current_wake = FrameWakeKind::External;
            self.immediate_streak = 0;
            self.grid = None;
            self.grid_sampled_at = None;
            was_deferred
        }

        /// Records explicit authoritative compositor backpressure (such as Win32 DXGI
        /// `Slot::Take::Later`), handing control seamlessly back with zero double-pacing.
        #[doc(hidden)] pub fn on_compositor_wait(&mut self, submitted: Instant) {
            let _ = self.on_compositor_feedback();
            self.last_submitted = Some(submitted);
        }

        /// No buffer was submitted to supply a compositor tick. Arm a cancellable
        /// self-redraw deadline without changing the feedback mode or gating other wakes.
        #[cfg_attr(not(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
        #[doc(hidden)] pub fn on_keep_active_unchanged(&mut self, now: Instant, fallback_grid: VSyncGrid) {
            let grid = self.grid.unwrap_or(fallback_grid);
            self.pending_deadline = Some(poll_pace::next_tick(now, grid));
            self.scheduled_wake = FrameWakeKind::External;
        }

        /// Arms a silent cooldown until the next refresh tick after an unpaced unchanged drop.
        #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
        #[doc(hidden)] pub fn arm_unchanged_cooldown(&mut self, now: Instant, fallback_grid: VSyncGrid) {
            let grid = self.grid.unwrap_or(fallback_grid);
            self.unchanged_cooldown_until = Some(poll_pace::next_tick(now, grid));
        }

        /// Clears any active post-unchanged-drop cooldown (e.g. fresh input, resize, dirty commit).
        #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
        #[doc(hidden)] pub fn clear_unchanged_cooldown(&mut self) { self.unchanged_cooldown_until = None; }

        /// Defers an early redraw to the active cooldown deadline without extending it.
        #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
        #[doc(hidden)] pub fn defer_unchanged_cooldown(&mut self, now: Instant) -> bool {
            let Some(until) = self.unchanged_cooldown_until else { return false };
            if now >= until { self.unchanged_cooldown_until = None; return false; }
            self.pending_deadline = Some(self.pending_deadline.map_or(until, |d| d.min(until)));
            self.scheduled_wake = FrameWakeKind::External;
            true
        }

        /// Updates feedback detection and chooses whether the next non-idle frame requests
        /// immediately or waits for one future deadline on the validated refresh grid.
        #[doc(hidden)] pub fn on_present_non_idle(&mut self, sample: PresentTiming) -> SettlePaceAction {
            self.unchanged_cooldown_until = None;
            if sample.compositor_wait_armed {
                self.on_compositor_wait(sample.submitted);
                return SettlePaceAction::ImmediateRedraw;
            }
            if !sample.vsync_enabled {
                self.mode = UnpacedMode::Authoritative;
                self.pending_deadline = None;
                self.immediate_streak = 0;
                self.last_submitted = Some(sample.submitted);
                self.scheduled_wake = FrameWakeKind::SelfImmediate;
                return SettlePaceAction::ImmediateRedraw;
            }
            let period = sample.grid.interval;
            if let Some(prev) = self.grid
                && !poll_pace::periods_match(prev.interval, period)
            {
                self.grid = None;
                self.grid_sampled_at = None;
                self.mode = UnpacedMode::Authoritative;
                self.immediate_streak = 0;
            }
            if self.needs_grid_sample(sample.submitted) {
                self.grid = Some(sample.grid);
                self.grid_sampled_at = Some(sample.submitted);
            }
            let slack = Duration::from_millis(1).min(period / 8);
            // Symmetric with `deferred_wait >= period / 2`: tolerates modest dispatch/acquire
            // overhead (e.g. ~3 ms on a feedbackless 60 Hz window) while staying well below a
            // real FIFO or compositor VSync wait.
            let wait_ceiling = period / 2;
            let acquire_dur = sample
                .post_acquire
                .saturating_duration_since(sample.frame_start);
            let wake = if sample.external_wake {
                FrameWakeKind::External
            } else {
                self.current_wake
            };
            let prev_submitted = self.last_submitted;
            self.last_submitted = Some(sample.submitted);
            self.current_wake = FrameWakeKind::External;
            let is_immediate = |prev: Instant| {
                let inter_present = sample.submitted.saturating_duration_since(prev);
                let gap = sample.frame_start.saturating_duration_since(prev);
                inter_present < period.saturating_sub(slack)
                    && gap.saturating_add(acquire_dur) < wait_ceiling
            };
            match self.mode {
                UnpacedMode::Authoritative => {
                    match (wake, prev_submitted) {
                        (FrameWakeKind::SelfImmediate, Some(prev)) if is_immediate(prev) => {
                            self.immediate_streak = self.immediate_streak.saturating_add(1);
                        }
                        _ => {
                            self.immediate_streak = 0;
                        }
                    }
                    if self.immediate_streak >= UNPACED_STREAK {
                        self.arm_deferred(sample.submitted, sample.grid, 0)
                    } else {
                        self.arm_immediate(UnpacedMode::Authoritative)
                    }
                }
                UnpacedMode::Probing => {
                    if wake == FrameWakeKind::SelfImmediate
                        && prev_submitted.is_some_and(|prev| !is_immediate(prev))
                    {
                        self.immediate_streak = 0;
                        self.grid = None;
                        self.grid_sampled_at = None;
                        self.arm_immediate(UnpacedMode::Authoritative)
                    } else {
                        self.arm_deferred(sample.submitted, sample.grid, 0)
                    }
                }
                UnpacedMode::Unpaced { paced_frames } => {
                    let deferred_wait = match wake {
                        FrameWakeKind::SelfDeferred { fired_at } => sample
                            .frame_start
                            .saturating_duration_since(fired_at)
                            .saturating_add(acquire_dur),
                        FrameWakeKind::External | FrameWakeKind::SelfImmediate => acquire_dur,
                    };
                    if deferred_wait >= period / 2 {
                        self.immediate_streak = 0;
                        self.grid = None;
                        self.grid_sampled_at = None;
                        return self.arm_immediate(UnpacedMode::Authoritative);
                    }
                    let next_count = paced_frames.saturating_add(1);
                    if next_count >= UNPACED_PROBE_INTERVAL {
                        self.arm_immediate(UnpacedMode::Probing)
                    } else {
                        self.arm_deferred(sample.submitted, sample.grid, next_count)
                    }
                }
            }
        }

        fn arm_immediate(&mut self, mode: UnpacedMode) -> SettlePaceAction {
            self.mode = mode;
            self.pending_deadline = None;
            self.scheduled_wake = FrameWakeKind::SelfImmediate;
            SettlePaceAction::ImmediateRedraw
        }

        fn arm_deferred(
            &mut self,
            submitted: Instant,
            fallback_grid: VSyncGrid,
            paced_frames: u32,
        ) -> SettlePaceAction {
            let grid = self.grid.unwrap_or(fallback_grid);
            let deadline = poll_pace::next_tick(submitted, grid);
            self.mode = UnpacedMode::Unpaced { paced_frames };
            self.pending_deadline = Some(deadline);
            self.scheduled_wake = FrameWakeKind::External;
            SettlePaceAction::DeferUntil(deadline)
        }
    }
}

#[cfg(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
#[doc(hidden)] pub use machine::UnpacedPresent;
#[cfg(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
use machine::{PresentTiming, SettlePaceAction};

/// Converts a display refresh rate in Hz to rounded millihertz, rejecting non-finite,
/// non-positive, or out-of-range values.
#[cfg(any(test, feature = "test-hooks", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
#[doc(hidden)] pub fn hz_to_millihertz(hz: f64) -> Option<u32> {
    if !hz.is_finite() || hz <= 0.0 {
        return None;
    }
    let mhz = (hz * 1000.0).round();
    if !mhz.is_finite() || mhz <= 0.0 || mhz > f64::from(u32::MAX) {
        return None;
    }
    Some(mhz as u32)
}

#[cfg(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
#[inline]
fn cached_refresh_grid(win: &Win, timebase: Instant) -> VSyncGrid {
    VSyncGrid { timebase, interval: poll_pace::validated_refresh_interval(win.cached_display_hz().and_then(hz_to_millihertz)) }
}

#[cfg(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
#[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
fn sample_desktop_settle_grid(
    win: &Win,
    now: Instant,
    frame_start: Instant,
    previous: Option<VSyncGrid>,
) -> VSyncGrid {
    #[cfg(target_os = "windows")]
    {
        let mhz = win.cached_display_hz().and_then(hz_to_millihertz);
        crate::platform::win32::vsync_grid(now, mhz, previous).unwrap_or(VSyncGrid {
            timebase: frame_start,
            interval: poll_pace::validated_refresh_interval(mhz),
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mhz = poll_pace::window_refresh_mhz(&win.window);
        poll_pace::monitor_grid(mhz, previous, frame_start).unwrap_or(VSyncGrid {
            timebase: frame_start,
            interval: poll_pace::validated_refresh_interval(mhz),
        })
    }
}

#[cfg(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
const fn present_mode_vsync_enabled(mode: rune_gpu::PresentMode) -> bool {
    !matches!(mode, rune_gpu::PresentMode::AutoNoVsync | rune_gpu::PresentMode::Immediate)
}

/// Whether `mode` uses a vsync swap interval on Windows (excludes `Mailbox`, `Immediate`, `AutoNoVsync`).
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[inline]
#[doc(hidden)] pub const fn win32_unchanged_cooldown_present_mode(mode: rune_gpu::PresentMode) -> bool {
    matches!(mode, rune_gpu::PresentMode::AutoVsync | rune_gpu::PresentMode::Fifo | rune_gpu::PresentMode::FifoRelaxed)
}

impl WindowFrame<'_> {
    /// Latches whether this frame was woken externally (input, timer, app wake, resize) rather
    /// than purely by a prior self-redraw, cancelling any superseded future self-redraw deadline.
    #[cfg_attr(not(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(unused_variables))]
    #[doc(hidden)] pub fn note_settle_pace_begin(&mut self, external_wake: bool) {
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ),
        ))]
        {
            self.state.external_wake = external_wake;
            if let Some(l) = self.host.win.as_ref() {
                let mut pace = l.native.settle_pace.get();
                pace.on_frame_begin(external_wake);
                l.native.settle_pace.set(pace);
            }
        }
    }

    /// Schedules the follow-up redraw for a visible, non-idle presented window frame.
    ///
    /// - macOS uses `DisplayLink::start_slot`, falling back to `TIMER_FRAME` backoff when no
    ///   display link can start.
    /// - Windows pre-arms the DXGI waitable swap-chain handle when uncovered/uncapped; if
    ///   `Slot` returns `Take::Later`, authoritative DWM backpressure owns the next wake and
    ///   `UnpacedPresent` stays in `Authoritative` mode. Otherwise (non-DX12, RDP/WARP without
    ///   blocking slots), `UnpacedPresent` bounds feedbackless loops to one validated refresh
    ///   deadline.
    /// - Linux/BSD checks `FrameCap` deferral first, then runs `UnpacedPresent` so real Wayland
    ///   callbacks and vsynced X11 stay unthrottled while Xvfb/llvmpipe/headless Wayland settle
    ///   onto one validated refresh deadline.
    #[cfg_attr(not(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(unused_variables))]
    #[doc(hidden)] pub fn schedule_non_idle_redraw(&mut self, now: Instant, submitted: Instant) {
        let Some(l) = self.host.win.as_mut() else {
            return;
        };
        #[cfg(target_os = "macos")]
        if !crate::platform::display_link::DisplayLink::start_slot(&mut l.native.pacing, &l.window)
        {
            l.backoff_step(BackoffEvent::At(now + TIMER_FRAME));
        }
        #[cfg(target_os = "windows")]
        {
            // Poll or arm the DXGI waitable handle right after `presented_surface()` only when the
            // window is uncovered, not minimized, and not currently deferred by `FrameCap`
            // (`ambient_fps` / `unfocused_fps`). Covered, minimized, or cap-deferred windows
            // fall back to `l.request_redraw()` so 1 FPS unfocused animations and covered
            // windows sleep until their cap or reveal instead of waking at VBlank. Otherwise,
            // `Take::Later` arms the reusable thread-pool wait for VBlank (skipping the wasted
            // pre-VBlank `RedrawRequested -> Host::paint() -> Gate::Skip` turn while coalescing
            // input), and `Take::Draw` enters `SlotState::Ready` so `gate()` consumes it
            // cleanly without re-calling `WaitForSingleObject`.
            let cap_defers = l.frame_cap_would_defer(submitted);
            let uncovered = self.host.life.uncovered() && !l.minimized();
            if l.native
                .compositor_pace
                .schedule_non_idle(cap_defers, uncovered)
            {
                l.note_settle_pace_idle();
                return;
            }
            let can_pre_arm = uncovered && !cap_defers;
            let slot_waited = if can_pre_arm && let Some(surface) = l.surface.as_ref() {
                l.native.slot.arm_after_present_surface(surface) == slot::Take::Later
            } else {
                false
            };
            if slot_waited {
                l.note_settle_pace_compositor_wait(submitted);
                return;
            }
            if cap_defers || !self.host.life.uncovered() || l.minimized() {
                l.note_settle_pace_idle();
                l.request_redraw();
                return;
            }
            self.finish_desktop_unpaced_settle(now, submitted);
        }
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        {
            if l.frame_cap_would_defer(submitted) || !self.host.life.uncovered() || l.minimized() {
                l.note_settle_pace_idle();
                l.request_redraw();
                return;
            }
            self.finish_desktop_unpaced_settle(now, submitted);
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            all(unix, not(target_os = "ios"), not(target_os = "android")),
        )))]
        l.request_redraw();
    }

    #[cfg(any(
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ),
    ))]
    fn finish_desktop_unpaced_settle(&self, now: Instant, submitted: Instant) {
        let Some(l) = self.host.win.as_ref() else {
            return;
        };
        let frame_start = self.state.gate_now.unwrap_or(now);
        let quiet_step = self.state.quiet_step.unwrap_or(Duration::ZERO);
        let raw_post_acquire = self.state.now.unwrap_or(frame_start);
        let post_acquire = raw_post_acquire
            .checked_sub(quiet_step)
            .map_or(frame_start, |t| t.max(frame_start));
        let mut pace = l.native.settle_pace.get();
        let grid = if pace.needs_grid_sample(submitted) {
            sample_desktop_settle_grid(l, submitted, frame_start, pace.cached_grid())
        } else {
            pace.cached_grid().unwrap_or_else(|| cached_refresh_grid(l, frame_start))
        };
        let action = pace.on_present_non_idle(PresentTiming {
            frame_start,
            post_acquire,
            submitted,
            grid,
            external_wake: self.state.external_wake,
            vsync_enabled: present_mode_vsync_enabled(l.config.present_mode),
            compositor_wait_armed: false,
        });
        l.native.settle_pace.set(pace);
        if action == SettlePaceAction::ImmediateRedraw {
            l.request_redraw();
        }
    }

    /// Schedules the follow-up redraw for an unchanged quiet frame that stayed active
    /// (`UnchangedPacing::KeepActive`).
    #[cfg_attr(
        not(any(
            target_os = "macos",
            target_os = "windows",
            all(unix, not(target_os = "ios"), not(target_os = "android")),
        )),
        allow(unused_variables)
    )]
    #[doc(hidden)] pub fn schedule_quiet_keep_active(
        &mut self,
        now: Instant,
        request_immediate_redraw: bool,
    ) {
        let Some(l) = self.host.win.as_mut() else {
            return;
        };
        #[cfg(target_os = "macos")]
        {
            if !crate::platform::display_link::DisplayLink::start_slot(
                &mut l.native.pacing,
                &l.window,
            ) {
                l.backoff_step(BackoffEvent::At(now + TIMER_FRAME));
            }
            if request_immediate_redraw {
                l.request_redraw();
            }
        }
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ),
        ))]
        {
            #[cfg(target_os = "windows")]
            if !request_immediate_redraw {
                let cap_defers = l.frame_cap_would_defer(now);
                let uncovered = self.host.life.uncovered() && !l.minimized();
                if l.native
                    .compositor_pace
                    .schedule_non_idle(cap_defers, uncovered)
                {
                    l.note_settle_pace_idle();
                    return;
                }
            }
            if request_immediate_redraw || l.frame_cap_would_defer(now) {
                l.note_settle_pace_idle();
                l.request_redraw();
                return;
            }
            let mut pace = l.native.settle_pace.get();
            pace.on_keep_active_unchanged(now, cached_refresh_grid(l, now));
            l.native.settle_pace.set(pace);
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            all(unix, not(target_os = "ios"), not(target_os = "android")),
        )))]
        l.request_redraw();
    }

    /// Arms a silent cooldown on unpaced Windows vsync unchanged drops (e.g. `AutoVsync`) so
    /// non-input wakes do not re-enter `acquire` + `paint::build` faster than `refresh_hz`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn arm_win32_unchanged_cooldown(&self, now: Instant) {
        let Some(l) = self.host.win.as_ref() else { return };
        if self.state.hidden || l.native.compositor_pace.is_enabled()
            || !win32_unchanged_cooldown_present_mode(l.config.present_mode)
            || !self.host.life.uncovered() || l.minimized() || l.frame_cap_would_defer(now)
        { return; }
        let mut pace = l.native.settle_pace.get();
        pace.arm_unchanged_cooldown(now, cached_refresh_grid(l, now));
        l.native.settle_pace.set(pace);
    }

    /// Defers early non-urgent, non-input Windows redraws until the active unchanged-drop cooldown
    /// elapses, immediately bypassing and clearing it on input, resize, dirty commits, or due polls.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn defer_win32_unchanged_cooldown(&self, now: Instant, bypass_visibility: bool, urgent_req: bool) -> bool {
        let Some(l) = self.host.win.as_ref() else { return false };
        let mut pace = l.native.settle_pace.get();
        if pace.unchanged_cooldown_until.is_none() { return false; }
        let (h, rt) = (&self.host, self.host.app.rt());
        let bypass = bypass_visibility || urgent_req || self.resizing || self.from_display_tick
            || l.native.compositor_pace.is_enabled() || !win32_unchanged_cooldown_present_mode(l.config.present_mode)
            || l.has_urgent_admission() || l.has_pending_surface_resize() || l.native.cloak.held()
            || !l.first_frame.ready() || l.native.slot.probing()
            || l.native.under_dcomp_pending_commit.is_some()
            || matches!(l.native.mode, crate::window::win32::handover::SurfaceMode::Rebinding { .. })
            || !Presented::has_shown(&l.presented) || h.in_unsolicited_os_paint()
            || crate::platform::win32::repaint_owed(&l.window) || h.virtual_clock_enabled()
            || h.is_tracing() || h.window_motion_moving() || h.window_motion_pending()
            || h.opacity_moving() || !h.after_presented.is_empty() || !h.subtree_readbacks.is_empty()
            || rt.stale() || rt.has_input_waiting() || rt.has_pending_input() || rt.keys_queued()
            || rt.drag_ends_pending() || rt.has_pending_frame_captures()
            || rt.has_pending_subtree_captures() || rt.has_pending_after_presented()
            || rt.has_uncomposited_retained_frame() || rt.wants_pending_pose_arm()
            || h.poll_deadline().is_some_and(|d| d <= now);
        let deferred = if bypass { pace.clear_unchanged_cooldown(); false } else { pace.defer_unchanged_cooldown(now) };
        l.native.settle_pace.set(pace);
        deferred
    }

    /// Whether an active input gesture should keep the platform display pacer active at `at`.
    #[doc(hidden)] pub fn gesture_keeps_pacing_active(&self, at: Instant) -> bool { self.pacing_hold_active(at, true) }

    /// Whether an active macOS unphased continuous-scroll hold alone keeps pacing active at `at`
    /// (preserves the grace window on unchanged `quiet_tick == false` timer/app wakes).
    #[doc(hidden)] pub fn unphased_scroll_keeps_pacing_active(&self, at: Instant) -> bool {
        cfg!(target_os = "macos") && self.pacing_hold_active(at, false)
    }

    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(unused_variables))]
    fn pacing_hold_active(&self, at: Instant, include_input_gesture: bool) -> bool {
        #[cfg(not(any(target_os = "macos", target_os = "windows")))] { false }
        #[cfg(any(target_os = "macos", target_os = "windows"))] {
            if self.state.hidden || self.state.live_resize { return false; }
            let Some(l) = self.host.win.as_ref() else { return false; };
            #[cfg(target_os = "macos")]
            let unphased_scroll = l.native.pacing.as_ref().is_some_and(|p| p.unphased_scroll_hold_deadline(at).is_some());
            #[cfg(not(target_os = "macos"))]
            let unphased_scroll = false;
            if !(unphased_scroll || (include_input_gesture && self.host.app.rt().input_gesture_active())) { return false; }
            let async_pending = self.host.gpu.as_ref().is_some_and(|(_, r)| r.async_pipelines_pending());
            #[cfg(target_os = "macos")]
            let ok = l.native.pacing.is_some() && !macos_native_blocking(self.state.shown.is_some(),
                l.native.materials.requires_sync() || l.native.native_views.requires_sync() || l.native.dot_cycles.requires_sync() || l.native.carets.requires_sync());
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            let native_mat = l.native.materials.native();
            #[cfg(all(target_os = "windows", not(feature = "windows-system-material")))]
            let native_mat = false;
            #[cfg(target_os = "windows")]
            let ok = l.native.compositor_pace.is_enabled_and_usable() && self.host.life.uncovered()
                && !l.minimized() && !l.frame_cap_would_defer(at) && !native_mat;
            gesture_pacing_eligible(true, false, false, async_pending, ok)
        }
    }

    /// Skips an untouched idle `DisplayTick` (armed `PoseOnly` or compositor-backed window), keeping pacing active only while a gesture stays eligible.
    #[doc(hidden)] pub fn try_skip_idle_gesture_display_tick(&mut self, lg: crate::window::surface::LoopGate, urgent: bool, comp_own: bool, srgb_ok: bool, vclock: bool) -> bool {
        let Some(w) = self.host.win.as_ref() else { return false; };
        let ok = self.from_display_tick && lg.allowed() && !urgent && !vclock && srgb_ok
            && w.surface_ok && self.may_skip_native_present(w)
            && !self.host.gpu.as_ref().is_some_and(|(_, r)| r.async_pipelines_pending())
            && !self.host.app.has_updates();
        if !idle_gesture_tick_allows_skip(ok, self.host.opacity_moving(), self.host.opacity_pending()) { return false; }
        #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))] if w.has_pending_surface_resize() { return false; }
        #[cfg(all(target_os = "windows", feature = "media"))] if w.native.video_layers.needs_frame() { return false; }
        let (rt, now) = (self.host.app.rt(), crate::time::now());
        let armed_pose = !comp_own && rt.armed_pose_idle_unchanged();
        if !armed_pose {
            if !((comp_own || rt.paint.has_compositor_markers()) && self.host.idle && w.swap_generation() != 0
                && !rt.has_uncomposited_retained_frame() && !rt.has_active_scroll_coast()
                && Presented::runtime_idle(rt, rt.animating || rt.retained_present_animating(), w.next_tick(now))) { return false; }
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Some(w) = self.host.win.as_mut() { if armed_pose { w.redraw_step(RedrawEvent::DrewOutsidePaint); } w.unclaim_pacing(); }
        let keep = self.gesture_keeps_pacing_active(now);
        if keep {
            self.schedule_quiet_keep_active(now, false);
            if let Some(w) = self.host.win.as_ref() { self.host.meter.set_pacing(w.pacing_state(true)); }
        } else if let Some(w) = self.host.win.as_mut() {
            #[cfg(target_os = "macos")] w.coast_pacing();
            #[cfg(not(target_os = "macos"))] w.stop_pacing();
            self.host.meter.set_pacing(w.pacing_state(false));
        }
        #[cfg(target_os = "macos")] if !keep { self.settle_drawable_count_idle(); }
        self.state.frame_scope.end();
        true
    }
}

/// Whether an active input gesture may hold platform display pacing active across idle ticks.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn gesture_pacing_eligible(gesture_active: bool, hidden: bool, live_resize: bool, async_pending: bool, platform_paced: bool) -> bool {
    gesture_active && !hidden && !live_resize && !async_pending && platform_paced
}

/// Whether an untouched idle `DisplayTick` may skip stepping without starving window opacity.
#[inline] #[doc(hidden)] pub const fn idle_gesture_tick_allows_skip(base_ok: bool, opacity_moving: bool, opacity_pending: bool) -> bool { base_ok && !opacity_moving && !opacity_pending }
