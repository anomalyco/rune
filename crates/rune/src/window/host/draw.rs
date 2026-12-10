//! Drawing a window's frame: the drawable, the quiet timer frame that draws nothing new, and
//! the frames a covered or occluded window steps without drawing.

use std::sync::atomic::Ordering;

use super::Host;
use super::render::{
    FrameProfile, PreparedWindowFrame, prepare_window_render, render_window_frame,
    submit_and_present_window,
};
use crate::window::DriverBridge;
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{
    self, Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
};
use crate::frame::stage::{FrameStage, FrameStageScope, StageGuard};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::chrome::sync_platform_core;
use crate::window::handle::native_window_number;
use crate::window::state::{Cover, RestEvent, rest};
#[cfg(not(target_os = "macos"))]
use crate::window::surface::acquire;
use crate::window::surface::{
    Backoff, BackoffEffect, BackoffEvent, Missed, Presented, SurfaceRetries, Win, reblend_core,
};
#[cfg(target_os = "macos")]
use crate::window::surface::{
    RedrawEvent, TIMER_FRAME, TIMEOUT_RETRY, TimeoutCause, acquire_with_cause, configure,
    frame_needs_drawable_copy_src, sync_metal_copy_src_before_acquire, upgrade_metal_copy_src,
};
#[cfg(target_os = "windows")]
use crate::window::win32::{covered_draw::CoveredDrawEvent, slot};
#[cfg(target_os = "windows")]
use crate::window::WakeEvent;

mod frame;
mod quiet;
mod quiet_app;
#[cfg(test)]
use quiet_app::{
    allows_quiet_app_platform, latch_post_acquire_live_core, note_post_acquire_ready,
    quiet_frame_unchanged_with,
};

/// The first frame's marks (`crate::marks`), for the first window to draw.
static FIRST_BUILD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The first frame the swap chain called occluded (a window DXGI won't present, as on a desktop
/// no one sees): the window then waits `OCCLUDED_RETRY` before it tries again.
static FIRST_OCCLUDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Window-neutral miss state passed to [`apply_missed_core`] by [`Host::missed_frame`] and
/// unit tests.
struct MissState<'a> {
    app: &'a mut dyn super::WindowApp,
    clipboard: &'a crate::clipboard::Client,
    reports: &'a mut crate::frame::encoded::FrameReports,
    presented: &'a mut Option<Presented>,
    backoff: &'a mut Backoff,
    surface_ok: &'a mut bool,
}

/// Window-neutral miss accounting shared by [`Host::missed_frame`] and unit tests: clears the
/// cached presented frame, marks the surface unconfigured when needed, advances backoff, steps
/// `covered_wake` iff this frame has not already stepped, flushes the clipboard, and reports a
/// skipped frame.
fn apply_missed_core(
    state: MissState<'_>,
    missed: Missed,
    paced: bool,
    stepped: bool,
    now: Instant,
) -> crate::machine::Effects<BackoffEffect> {
    if missed == Missed::Unconfigured { *state.surface_ok = false; }
    *state.presented = None;
    let effects = state.backoff.step(BackoffEvent::Missed { missed, paced, now });
    // What this frame would have run still runs, without drawing (`covered_step`). Misses
    // come at the retry's pace, not the display's.
    if !stepped { state.app.covered_wake(); }
    state.clipboard.flush_core(state.app.rt_mut());
    crate::haptics::flush_live(state.app.rt_mut(), false);
    state.reports.skipped(crate::frame::encoded::skip_from_missed(missed));
    effects
}

/// Outcome of settling a frame whose GPU device was lost during submission or presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LostPresent {
    Retry,
    GiveUp,
}

/// Window-neutral accounting when `gpu.is_lost()` is already true after `submit_and_present`:
/// invalidates the surface and cached presentation, marks the host idle, reports a skipped frame,
/// and either arms a bounded backoff retry or reports `GiveUp` once `SurfaceRetries` is exhausted.
#[allow(clippy::too_many_arguments)]
fn apply_lost_present_core(
    surface_retries: &mut SurfaceRetries,
    policy: crate::gpu::fallback::Policy,
    software_available: bool,
    surface_ok: &mut bool,
    presented: &mut Option<Presented>,
    backoff: &mut Backoff,
    reports: &mut crate::frame::encoded::FrameReports,
    idle: &mut bool,
    now: Instant,
) -> LostPresent {
    surface_retries.note_lost();
    *surface_ok = false;
    *presented = None;
    *idle = true;
    reports.skipped(crate::FrameSkip::Surface);
    match surface_retries.loss_retry(now, policy, software_available) {
        Some(at) => {
            let _ = backoff.step(BackoffEvent::At(at));
            LostPresent::Retry
        }
        None => LostPresent::GiveUp,
    }
}

impl Host {
    /// A shown frame with no drawable. Asking for a redraw here would turn the loop at once, for
    /// as long as the window is occluded or its displays sleep, so it waits out a backoff
    /// (`Backoff`), with its display link stopped so no tick redraws sooner. `stepped` when this
    /// frame already ran the runtime.
    pub(in crate::window) fn missed_frame(&mut self, missed: Missed, stepped: bool) {
        self.missed_frame_with_log(missed, stepped, true);
    }

    #[cfg_attr(not(feature = "frame-profile"), allow(unused_variables))]
    pub(super) fn missed_frame_with_log(&mut self, missed: Missed, stepped: bool, log_missed: bool) {
        if self.poll_device_for_terminal_loss() { return; }
        #[cfg(feature = "frame-profile")]
        if log_missed {
            crate::frame::live_log::missed(match missed { Missed::Occluded => 0, Missed::Timeout => 1, Missed::Outdated => 2, Missed::Unconfigured => 3 });
        }
        let Some(l) = self.win.as_mut() else { return };
        l.timer_frame.no_longer_quiet();
        l.timer_frame.drawn();
        let now = crate::time::now();
        let occluded = missed == Missed::Occluded;
        if occluded {
            crate::marks::mark_once(&FIRST_OCCLUDED, "frame.occluded");
            // Covered or asleep with no notification yet: rest as if one came, and look
            // again when the backoff is up.
            self.life.cover(Cover::Surface, true);
            l.first_frame.skipped(now);
            #[cfg(target_os = "macos")]
            l.set_live_resize(false);
            self.secure_input.set(false);
            self.idle = true;
        }
        let paced = l.paced();
        let effects = apply_missed_core(
            MissState {
                app: &mut *self.app,
                clipboard: &self.clipboard,
                reports: &mut self.frame_reports,
                presented: &mut l.presented,
                backoff: &mut l.backoff,
                surface_ok: &mut l.surface_ok,
            },
            missed,
            paced,
            stepped,
            now,
        );
        for effect in effects {
            match effect {
                BackoffEffect::StopPacing => l.stop_pacing(),
            }
        }
        self.meter.set_pacing(l.pacing_state(!occluded));
        if occluded { self.app.set_live_visible(false); }
    }

    /// Handles expected native Metal GPU-slot backpressure (`TimeoutCause::SlotBusy`) without
    /// counting it as a generic missed-frame timeout or stepping `Backoff` into `StopPacing`:
    /// leaves any active or coasting display link running, arms only a fallback `TIMEOUT_RETRY`
    /// deadline (`BackoffEvent::At`) when unpaced, and records the generation-scoped slot-wake
    /// retry so the frame draws as soon as the in-flight GPU slot retires.
    #[cfg(target_os = "macos")]
    pub(super) fn handle_macos_slot_pressure(&mut self, target: Option<Instant>, urgent: bool, stepped: bool) {
        if self.poll_device_for_terminal_loss() { return; }
        let Some(l) = self.win.as_mut() else { return };
        l.timer_frame.no_longer_quiet();
        l.timer_frame.drawn();
        l.presented = None;
        if !l.paced() {
            let now = crate::time::now();
            drop(l.backoff.step(BackoffEvent::At(now + TIMEOUT_RETRY)));
        }
        l.native.slot_wake.note_slot_busy(target, urgent);
        if stepped {
            self.clipboard.flush_core(self.app.rt_mut());
            crate::haptics::flush_live(self.app.rt_mut(), false);
        }
        self.meter.set_pacing(l.pacing_state(true));
    }

    /// A frame for a window that's hidden, covered, asleep or minimised: while shown, what it
    /// would have run runs without drawing (`covered_step`). It isn't live: a minimize X11
    /// reports with no event lands here first, and the frame that next draws settles.
    pub(in crate::window) fn covered_frame(&mut self) {
        self.reset_frame_hold();
        let Some(l) = self.win.as_mut() else { return };
        l.timer_frame.no_longer_quiet();
        l.timer_frame.drawn();
        l.presented = None;
        l.stop_pacing();
        let shown = self.life.shown();
        l.first_frame.skipped(crate::time::now());
        // Covered by other windows, it still draws what changed, later (`CoveredDraw`).
        #[cfg(target_os = "windows")]
        if shown && self.life.covered() && !l.minimized() { l.covered_draw = l.covered_draw.step(CoveredDrawEvent::Asked(crate::time::now())); }
        self.land_frame();
        self.land_opacity_if_occluded();
        if shown {
            self.app.set_live_visible(false);
            self.app.covered_wake();
            let _ = self.app.rt_mut().take_hold_frame();
            self.clipboard.flush_core(self.app.rt_mut());
            self.frame_reports.skipped(crate::FrameSkip::Covered);
        }
        crate::haptics::flush_live(self.app.rt_mut(), false);
    }

    pub(in crate::window) fn redraw(&mut self) { self.draw(false) }

    /// Draws a frame woken by `WakeEvent::DisplayTick`: when no new input or dirty work arrived,
    /// routes through step-before-acquire so 0-movement ticks never acquire or present a drawable.
    pub(in crate::window) fn redraw_display_tick(&mut self) { self.draw_with(false, true) }

    /// Draws a frame. `resizing` draws one for a size the user just dragged the window to, at
    /// once: AppKit shows the new size when the event returns, with or without it.
    pub(in crate::window) fn draw(&mut self, resizing: bool) {
        self.draw_with(resizing, false);
    }

    fn draw_with(&mut self, resizing: bool, from_display_tick: bool) {
        #[cfg(target_os = "macos")]
        objc2::rc::autoreleasepool(|_| self.draw_inner(resizing, from_display_tick));
        #[cfg(not(target_os = "macos"))]
        self.draw_inner(resizing, from_display_tick);
    }

    fn draw_inner(&mut self, resizing: bool, from_display_tick: bool) {
        self.reset_frame_hold();
        if self.poll_gpu_loss() { return; }
        // Windows: a window still on the CPU renderer draws there (`cpu_frame`).
        #[cfg(target_os = "windows")]
        {
            self.look();
            self.hand_over_if_done();
            if self.win.as_ref().is_some_and(|w| w.native.mode.cpu_draws()) { return self.draw_cpu(resizing); }
            if self.try_draw_drag_resize() { return; }
        }
        // Linux: so does one there (`linux::cpu_frame`).
        #[cfg(target_os = "linux")]
        if self.win.as_ref().is_some_and(|w| w.native.mode.cpu_draws()) { return self.draw_cpu(resizing); }
        // macOS: a window opened on the CPU renderer (no Metal device or `CpuFirst::Only`).
        #[cfg(target_os = "macos")]
        if self.win.as_ref().is_some_and(|w| w.native.mode.cpu_draws()) { return self.draw_cpu(resizing); }
        let frame_scope = self.observability.enter_frame(&mut self.frame_reports);
        let saved_attempt = frame_scope.saved_attempt();
        let mut frame = WindowFrame {
            host: self,
            resizing,
            from_display_tick,
            state: FrameState { frame_scope, ..FrameState::default() },
        };
        host_step::run(&mut frame);
        self.frame_reports.end_attempt(saved_attempt);
    }
}

#[derive(Default)]
struct FrameState {
    hidden: bool,
    live_resize: bool,
    corners: f32,
    target: Option<Instant>,
    #[cfg(target_os = "macos")]
    prewarm: Option<crate::platform::macos::Prewarm>,
    #[cfg(target_os = "macos")]
    deferred: bool,
    #[cfg(target_os = "macos")]
    shown: Option<crate::platform::macos::PresumeShown>,
    drawable: Option<u64>,
    #[cfg(any(target_os = "macos", all(target_os = "windows", feature = "windows-system-material")))]
    materials_checked: bool,
    #[cfg(target_os = "macos")]
    frame_time: Option<Instant>,
    #[cfg(target_os = "macos")]
    transactional: bool,
    #[cfg(target_os = "macos")]
    used_copy_src: bool,
    #[cfg(target_os = "macos")]
    timeout_cause: Option<TimeoutCause>,
    frame_decision: crate::window::surface::FrameDecision,
    pose_plan: Option<crate::present::PosePlan>,
    encoded_present_frame_id: Option<crate::present::FrameId>,
    quiet_tick: bool,
    ran_loop_step: bool,
    looped: Option<Vec<u32>>,
    profile: FrameProfile,
    post_acquire_done: bool,
    now: Option<Instant>,
    quiet_step: Option<std::time::Duration>,
    report_started: Option<Instant>,
    encoded: Option<Instant>,
    frame_scope: FrameStageScope,
    present_returned: Option<Instant>,
    urgent_admitted: bool,
    quiet_origin: Option<crate::window::surface::QuietOrigin>,
    post_acquire_live_checked: bool,
}

struct WindowFrame<'a> {
    host: &'a mut Host,
    resizing: bool,
    from_display_tick: bool,
    state: FrameState,
}

impl WindowFrame<'_> {
    /// Checks minimized / zero-size state and reconfigures a stale swap chain (including
    /// coalesced X11 resizes staged in `Host::on_resized`) right before acquiring the drawable.
    /// On X11, reconciles the runtime viewport with the live swap-chain extent whenever geometry
    /// advanced past or reverted from a staged resize so presented content remains 1:1 unscaled.
    fn prepare_surface_for_acquire(&mut self) -> Result<(), Missed> {
        let (Some(l), Some((gpu, _))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return Err(Missed::Unconfigured);
        };
        let inner = l.window.inner_size();
        #[cfg(x11)]
        let mut sync_viewport = false;
        match prepare_window_acquire(
            l.minimized(),
            (inner.width, inner.height),
            (l.config.width, l.config.height),
            l.surface_ok,
            crate::window::surface::max_surface_dim(Some(gpu)),
        ) {
            AcquirePrep::SkipOccluded => {
                self.host.meter.skipped();
                return Err(Missed::Occluded);
            }
            AcquirePrep::Reconfigure(width, height) => {
                let _resized = l.resize_surface(
                    Some(gpu),
                    winit::dpi::PhysicalSize::new(width, height),
                    &mut self.host.meter,
                );
                if !l.surface_ok {
                    self.host.meter.failed(crate::frame::surface_stats::failure_from_missed(Missed::Unconfigured));
                    return Err(Missed::Unconfigured);
                }
                #[cfg(x11)]
                { sync_viewport = !self.host.wayland; }
            }
            AcquirePrep::Ready => {
                #[cfg(x11)]
                if !self.host.wayland && l.surface_ok && l.take_pending_surface_resize().is_some() {
                    sync_viewport = true;
                }
            }
        }
        #[cfg(x11)]
        if sync_viewport {
            let scale = l.window.scale_factor() as f32;
            let viewport = (l.config.width as f32 / scale, l.config.height as f32 / scale);
            let rt = self.host.app.rt_mut();
            if viewport != rt.window_viewport() || (scale - rt.window_scale()).abs() > f32::EPSILON {
                rt.set_viewport(viewport, scale);
            }
        }
        Ok(())
    }

    fn reblend_surface(&mut self) -> bool {
        let (Some(l), Some((gpu, renderer))) = (self.host.win.as_mut(), self.host.gpu.as_mut()) else { return false };
        let Some(surface) = l.surface.as_ref() else { return false };
        let ok = reblend_core(surface, gpu, &mut l.config, renderer, &mut l.alpha, self.host.app.rt_mut(), Some(&mut self.host.meter));
        if ok { l.bump_swap_generation(); }
        if ok && crate::window::is_wide_color_config(&l.config) {
            self.host.wide_color_blend = if self.host.app.rt().srgb_blend() { crate::WideColorBlend::Srgb } else { crate::WideColorBlend::Linear };
        }
        l.damage.reset();
        #[cfg(target_os = "windows")]
        l.native.slot.reconfigured(ok);
        #[cfg(target_os = "macos")]
        if ok { l.note_surface_configured(); }
        ok
    }

    #[cfg(target_os = "macos")]
    fn wants_native_dot_cycles(hidden: bool, rt: &RuntimeCore, tracing: bool) -> bool {
        !hidden
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_subtree_captures()
            && !tracing
            && !rt.loop_check_on()
    }

    #[cfg(target_os = "macos")]
    fn ensure_dot_cycles_for_capture(&mut self, info: &mut StepInfo) {
        let tracing = self.host.is_tracing();
        if !Self::wants_native_dot_cycles(self.state.hidden, self.host.app.rt(), tracing)
            && !self.host.app.rt().paint.host_dot_cycles().is_empty()
        {
            self.host.app.rt_mut().paint.set_native_dot_cycles(false);
            self.state.ran_loop_step = false;
            self.state.looped = None;
            let more = self.host.app.frame(0.0);
            info.runtime_animating |= more;
            info.animating |= more;
        }
    }

    #[cfg(target_os = "macos")]
    fn frame_needs_copy_src(&self) -> bool {
        let Some(l) = self.host.win.as_ref() else { return false };
        let rt = self.host.app.rt();
        frame_needs_drawable_copy_src(
            &rt.instances,
            (l.config.width, l.config.height),
            self.host.app.has_compositor(),
            rt.has_pending_frame_captures(),
            l.alpha.is_some(),
        )
    }

    #[cfg(target_os = "macos")]
    fn prepare_macos_acquire(&mut self) -> bool {
        if let Some(l) = self.host.win.as_mut() {
            l.restore_hidden_drawable();
            if !self.state.hidden && (self.host.app.rt().has_pending_after_presented() || self.host.app.rt().wants_present_feedback()) {
                l.ensure_after_presented_hook();
            }
        }
        if !self.state.hidden
            && self.host.frame_latency.is_none()
            && {
                let rt = self.host.app.rt();
                rt.animating || rt.has_active_scroll()
            }
            && let Some(next) = self.host.win.as_mut().and_then(|l| {
                l.surface_ok
                    .then(|| l.native.launch_drawables.boost_for_motion(true, l.config.desired_maximum_frame_latency))
                    .flatten()
            })
        {
            self.host.apply_frame_latency(next);
            if let Some(l) = self.host.win.as_mut() {
                l.damage.reset();
            }
        }
        let (Some(l), Some((gpu, _))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return true;
        };
        if !l.surface_ok {
            return true;
        }
        let Some(surface) = l.surface.as_ref() else { return true };
        let rt = self.host.app.rt();
        let has_compositor = self.host.app.has_compositor();
        let size = (l.config.width, l.config.height);
        let has_alpha = l.alpha.is_some();
        match sync_metal_copy_src_before_acquire(
            surface,
            gpu,
            &mut l.config,
            &mut l.native.copy_src,
            || frame_needs_drawable_copy_src(&rt.instances, size, has_compositor, rt.has_pending_frame_captures(), has_alpha),
            Some(&mut self.host.meter),
        ) {
            Ok(true) => {
                l.bump_swap_generation();
                l.damage.reset();
                l.note_surface_configured();
                true
            }
            Ok(false) => true,
            Err(error) => {
                eprintln!("rune: could not reconfigure a Metal surface for COPY_SRC: {error}");
                l.surface_ok = false;
                self.host.meter.failed(crate::frame::surface_stats::failure_from_missed(Missed::Unconfigured));
                false
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn needs_copy_src_upgrade(&self) -> bool {
        self.host.gpu.as_ref().is_some_and(|(gpu, _)| gpu.backend() == wgpu::Backend::Metal)
            && self.host.win.as_ref().is_some_and(|l| l.native.copy_src.needs_post_step_check())
            && self.frame_needs_copy_src()
    }

    #[cfg(target_os = "macos")]
    fn upgrade_copy_src(&mut self) -> bool {
        let (Some(l), Some((gpu, _))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return false;
        };
        let Some(surface) = l.surface.as_ref() else { return false };
        match upgrade_metal_copy_src(surface, gpu, &mut l.config, &mut l.native.copy_src, Some(&mut self.host.meter)) {
            Ok(true) => {
                l.bump_swap_generation();
                l.damage.reset();
                l.note_surface_configured();
                true
            }
            Ok(false) => true,
            Err(error) => {
                eprintln!("rune: could not upgrade a Metal surface for COPY_SRC: {error}");
                l.surface_ok = false;
                false
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn record_copy_src_usage(&mut self) {
        self.state.used_copy_src = self.host.win.as_ref().is_some_and(|l| l.native.copy_src.tracks_presented())
            && self.frame_needs_copy_src();
    }

    #[cfg(target_os = "macos")]
    fn settle_launch_drawables(&mut self, now: Instant) {
        let Some(l) = self.host.win.as_mut() else { return };
        if self.state.hidden || !l.native.launch_drawables.is_capped() { return; }
        let Some(steady) = l.native.launch_drawables.settle(self.host.idle, now) else { return };
        // Re-resolve auto latency when leaving the launch cap: a window created while hidden may
        // have had no NSScreen during surface setup and fallen back to steady latency 2.
        let latency = if self.host.frame_latency.is_none() {
            crate::window::window_frame_latency(None, &l.window)
        } else {
            steady
        };
        if latency != l.config.desired_maximum_frame_latency {
            self.host.apply_frame_latency(latency);
        }
    }
}

#[cfg(target_os = "macos")]
impl Host {
    /// Reconciles `desired_maximum_frame_latency` against the current macOS display without
    /// calling `configure`, returning `Some(next)` when the caller must configure the surface
    /// (unless an upcoming `resize_surface` already does). Skips hidden, shrunk (`1×1`),
    /// minimized, zero-sized, or unconfigured surfaces so hidden drawables are never expanded.
    pub(in crate::window) fn stage_display_frame_latency(&mut self) -> Option<u32> {
        if self.frame_latency.is_some() || !self.life.shown() { return None; }
        let l = self.win.as_mut()?;
        if !l.surface_ok
            || l.surface.is_none()
            || self.gpu.is_none()
            || l.minimized()
            || l.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk
            || l.config.width == 0
            || l.config.height == 0
        {
            return None;
        }
        let target = crate::window::window_frame_latency_if_known(&l.window)?;
        let next = l.native.launch_drawables.sync_target(target, l.config.desired_maximum_frame_latency)?;
        l.config.desired_maximum_frame_latency = next;
        Some(next)
    }

    pub(in crate::window) fn apply_frame_latency(&mut self, latency: u32) {
        let Some(l) = self.win.as_mut() else { return };
        l.config.desired_maximum_frame_latency = latency;
        if !l.surface_ok || l.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk || l.config.width == 0 || l.config.height == 0 { return; }
        let (Some(surface), Some((gpu, _))) = (l.surface.as_ref(), self.gpu.as_ref()) else { return };
        match configure(surface, gpu, &l.config) {
            Ok(()) => {
                l.bump_swap_generation();
                l.note_surface_configured();
                self.meter.configured();
            }
            Err(error) => {
                eprintln!("rune: a window's surface refused its frame latency: {error}");
                l.surface_ok = false;
            }
        }
    }

    /// Updates `desired_maximum_frame_latency` when an auto-latency window moves between
    /// standard (`<= 65 Hz`, 2 drawables) and high-refresh (`> 65 Hz`, 3 drawables) displays.
    /// No-ops while hidden/shrunk/minimized/zero-sized, when an explicit `.frame_latency(...)` is
    /// set, when no display refresh rate is reported, or when the resolved latency is unchanged.
    pub(in crate::window) fn sync_display_frame_latency(&mut self) {
        if let Some(next) = self.stage_display_frame_latency() {
            self.apply_frame_latency(next);
        }
    }

    /// Releases any dynamic motion boost on `LaunchDrawables` when the window enters rest.
    pub(super) fn rest_launch_drawables(&mut self) {
        if self.frame_latency.is_none()
            && let Some(next) = self.win.as_mut().and_then(|w| {
                w.native.launch_drawables.rest(w.config.desired_maximum_frame_latency)
            })
        {
            self.apply_frame_latency(next);
        }
    }
}

/// Pre-acquire readiness decision for a window surface before calling `surface::acquire`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AcquirePrep {
    /// Window is minimized or has a zero-sized client rect: skip as occluded without touching wgpu.
    SkipOccluded,
    /// `config` already matches the clamped drawable size (or the surface is already unconfigured).
    Ready,
    /// `config` is stale relative to `inner_size` and must be reconfigured before acquiring.
    Reconfigure(u32, u32),
}

/// Checks minimized / zero-sized window state and stale surface config dimensions before acquire.
pub(super) fn prepare_window_acquire(
    minimized: bool,
    inner_size: (u32, u32),
    config_size: (u32, u32),
    surface_ok: bool,
    max_dim: u32,
) -> AcquirePrep {
    if minimized || inner_size.0 == 0 || inner_size.1 == 0 {
        return AcquirePrep::SkipOccluded;
    }
    if !surface_ok {
        return AcquirePrep::Ready;
    }
    let target = crate::window::surface::drawable_size(Some(config_size), inner_size, max_dim);
    if target != config_size {
        AcquirePrep::Reconfigure(target.0, target.1)
    } else {
        AcquirePrep::Ready
    }
}

/// Computes `(update_ms, report_started)` for `FrameReports::drawn_with_present`.
///
/// On `Gate::QuietTimer` frames that draw, the runtime stepped before `on_quiet_will_draw`
/// (`DisplayLink`) and `acquire`. Adding the recorded `quiet_step` duration to the post-acquire
/// span and shifting `report_started` back by `quiet_step` keeps both `update_ms` and
/// `encode_ms = (encoded - started) - update_ms` free of `DisplayLink` and `Acquire` waits.
pub(super) fn quiet_adjusted_timing(
    post_acquire: Instant,
    sync_at: Instant,
    quiet_step: Option<std::time::Duration>,
) -> (f64, Instant) {
    let post_acquire_dur = sync_at.saturating_duration_since(post_acquire);
    match quiet_step {
        Some(quiet) => {
            let total_update = quiet.saturating_add(post_acquire_dur);
            let report_started = post_acquire.checked_sub(quiet).unwrap_or(post_acquire);
            (total_update.as_secs_f64() * 1000.0, report_started)
        }
        None => (post_acquire_dur.as_secs_f64() * 1000.0, post_acquire),
    }
}

/// The window's display refresh: its display link's on macOS, else the monitor's.
pub(in crate::window) fn display_hz(l: &Win) -> Option<f64> {
    #[cfg(target_os = "macos")]
    if let Some(pacing) = &l.native.pacing { return Some(pacing.refresh_hz()); }
    l.window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).map(|hz| hz as f64 / 1000.0)
}

/// Post-step `WindowFrame::is_unchanged` predicate: a quiet timer or resting producer-only app
/// invalidation step can skip acquisition and presentation only when neither loop patching,
/// compositor animation/custom drawing, uncomposited retained layers, nor a blend change occurred
/// and the built frame still matches `presented` on the same swap-chain generation and surface.
#[cfg_attr(not(test), allow(dead_code))]
#[inline]
pub(super) fn quiet_frame_unchanged(
    app: &dyn super::WindowApp,
    presented: Option<&Presented>,
    config: &wgpu::SurfaceConfiguration,
    renderer_srgb: bool,
    looped: bool,
    animating: bool,
    next_tick: Option<Instant>,
) -> bool {
    quiet_app::quiet_frame_unchanged_with(
        app,
        presented,
        config,
        crate::window::surface::PresentedSurface::default(),
        renderer_srgb,
        looped,
        animating,
        next_tick,
        crate::window::surface::QuietOrigin::Timer,
    )
}

/// Whether macOS native window presentation state currently blocks `only_loops` and
/// `Gate::QuietTimer` (`PresumeShown` launch priming or unsettled/transactional native materials).
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[inline]
pub(super) fn macos_native_blocking(presumed_shown: bool, materials_require_sync: bool) -> bool {
    presumed_shown || materials_require_sync
}

#[cfg(test)]
#[path = "draw_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "draw/material_gate_tests.rs"]
mod material_gate_tests;

#[cfg(test)]
#[path = "draw/trackpad_pacing_tests.rs"]
mod trackpad_pacing_tests;

#[cfg(test)]
#[path = "draw/quiet_compositor_tests.rs"]
mod quiet_compositor_tests;

#[cfg(test)]
#[path = "draw/skip_tests.rs"]
mod skip_tests;

/// Polls any in-flight non-blocking GPU subtree captures and requests a redraw once any complete.
pub(in crate::window) fn poll_subtree_captures(host: &mut Host) -> bool {
    if host.subtree_readbacks.is_empty() {
        return false;
    }
    let device = host.gpu.as_ref().map(|(g, _)| &g.device);
    let lost = host.gpu.as_ref().is_none_or(|(g, _)| g.is_lost());
    let completed = host.subtree_readbacks.poll(device, lost);
    let done = host.app.rt_mut().resolve_subtree_captures(completed);
    if done && let Some(w) = host.win.as_ref() {
        w.request_redraw();
    }
    done
}

/// Submits any pending `Tx::capture_subtree` requests against the live GPU device/renderer without
/// blocking the UI thread, waking the host via `WakeEvent::App` when readback completes.
pub(in crate::window) fn submit_gpu_subtree_captures(host: &mut Host) {
    let _ = poll_subtree_captures(host);
    if !host.app.rt().has_pending_subtree_captures() {
        return;
    }
    let Some((gpu, renderer)) = host.gpu.as_mut() else { return };
    let handle = host.native_handle.clone();
    let resolved_now = host.app.rt_mut().submit_gpu_subtree_captures(
        &mut host.subtree_readbacks, gpu, renderer, move || { handle.send(crate::window::WakeEvent::App); },
    );
    if resolved_now && let Some(w) = host.win.as_ref() {
        w.request_redraw();
    }
}
