//! Drawing a window's frame: the drawable, the quiet timer frame that draws nothing new, and
//! the frames a covered or occluded window steps without drawing.

use std::sync::atomic::Ordering;

use super::Host;
use super::render::{
    FrameProfile, PreparedWindowFrame, prepare_window_render, render_window_frame,
    submit_and_present_window,
};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{
    self, Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
};
use crate::frame::stage::{FrameStage, FrameStageScope, StageGuard};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::DriverBridge;
use crate::window::chrome::sync_platform_core;
use crate::window::handle::native_window_number;
use crate::window::state::{RestEvent, rest};
#[cfg(not(target_os = "macos"))]
use crate::window::surface::acquire;
use crate::window::surface::{BackoffEvent, Missed, Presented, Win};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::window::surface::RedrawEvent;
#[cfg(target_os = "macos")]
use crate::window::surface::{
    TIMER_FRAME, TimeoutCause, acquire_with_cause,
    frame_needs_drawable_copy_src, sync_metal_copy_src_before_acquire, upgrade_metal_copy_src,
};
#[cfg(target_os = "windows")]
use crate::window::win32::{covered_draw::CoveredDrawEvent, slot};

#[doc(hidden)] pub mod frame;
#[doc(hidden)] pub mod gpu_telemetry;
#[doc(hidden)] pub mod missed;
#[doc(hidden)] pub mod quiet;
#[doc(hidden)] pub mod quiet_app;
#[doc(hidden)] pub mod reacquire;
#[doc(hidden)] pub mod settle;
#[doc(hidden)] pub mod settle_pace;
pub(crate) mod stall_step;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub use quiet::loop_step;
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub use frame::macos_live_resize_transaction;
use quiet::QuietTick;
use missed::{LostPresent, apply_lost_present_core};
#[cfg(any(test, feature = "test-hooks"))]
use missed::{MissState, apply_missed_core};
#[cfg(any(test, feature = "test-hooks"))]
use quiet::{UnchangedPacing, quiet_tick_eligible, settle_unchanged_core};
#[cfg(any(test, feature = "test-hooks"))]
use quiet_app::{
    allows_quiet_app_platform, latch_post_acquire_live_core, note_post_acquire_ready,
    quiet_frame_unchanged_with,
};
#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux", target_os = "macos")),
    allow(unused_imports)
)]
#[doc(hidden)] pub use settle::emit_fast_paths_if_observed;
#[cfg(any(test, feature = "test-hooks"))]
use settle::{evaluate_window_keep_active, window_frame_rests};
#[doc(hidden)] pub use settle::{poll_subtree_captures, submit_gpu_subtree_captures};

/// The first frame's marks (`crate::marks`), for the first window to draw.
static FIRST_BUILD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
impl Host {
    #[doc(hidden)] pub fn redraw(&mut self) {
        self.draw(false)
    }

    /// Draws a frame woken by `WakeEvent::DisplayTick`: when no new input or dirty work arrived,
    /// routes through step-before-acquire so 0-movement ticks never acquire or present a drawable.
    #[doc(hidden)] pub fn redraw_display_tick(&mut self) {
        self.draw_with(false, true)
    }

    /// Draws a frame. `resizing` draws one for a size the user just dragged the window to, at
    /// once: AppKit shows the new size when the event returns, with or without it.
    #[doc(hidden)] pub fn draw(&mut self, resizing: bool) {
        self.draw_with(resizing, false);
    }

    fn draw_with(&mut self, resizing: bool, from_display_tick: bool) {
        let Some(guard) = frame::DrawGuard::enter(self) else { return };
        #[cfg(target_os = "macos")]
        rune_objc::autoreleasepool(|| {
            guard.host.draw_inner(resizing, from_display_tick);
            if !guard.host.gpu_loss_failed() { guard.host.apply_pending_drag_image(); }
        });
        #[cfg(not(target_os = "macos"))]
        {
            guard.host.draw_inner(resizing, from_display_tick);
            if !guard.host.gpu_loss_failed() { guard.host.apply_pending_drag_image(); }
        }
    }

    fn draw_inner(&mut self, resizing: bool, from_display_tick: bool) {
        if resizing { self.revoke_stall_present(); }
        self.reset_frame_hold();
        if self.poll_gpu_loss() {
            return;
        }
        // Windows: a window still on the CPU renderer draws there (`cpu_frame`).
        #[cfg(target_os = "windows")]
        {
            if self.transparent_cpu_fallback.is_pending() {
                return;
            }
            self.chores.note_frame_turn();
            self.look();
            if cfg!(feature = "dx12-backend") {
                self.hand_over_if_done();
            }
            if self.win.as_ref().is_some_and(|w| w.native.mode.cpu_draws()) {
                return self.draw_cpu(resizing);
            }
            if !cfg!(feature = "dx12-backend") || self.try_draw_drag_resize() {
                return;
            }
        }
        // Linux: so does one there (`linux::cpu_frame`).
        #[cfg(target_os = "linux")]
        if self.win.as_ref().is_some_and(|w| w.native.mode.cpu_draws()) {
            return self.draw_cpu(resizing);
        }
        // macOS: clear a stale `Cover::System` before gating either the CPU or Metal renderer
        // when AppKit already reports the window visible and unminimized (mirroring Windows' `look`).
        #[cfg(target_os = "macos")]
        if self.life.covered_by(crate::window::state::Cover::System) && !self.life.finished() {
            self.revoke_stall_present();
            let _ = self.recover_stale_macos_system_cover();
        }
        // macOS: a window opened on the CPU renderer (no Metal device or `CpuFirst::Only`).
        #[cfg(target_os = "macos")]
        if self.win.as_ref().is_some_and(|w| w.native.mode.cpu_draws()) {
            self.revoke_stall_present();
            self.draw_cpu(resizing);
            self.sync_macos_launch_activity();
            return;
        }
        if let Some((_, renderer)) = self.gpu.as_mut() {
            renderer.core.layers.frame_seq = renderer.core.layers.frame_seq.saturating_add(1);
        }
        let frame_scope = self.observability.enter_frame(&mut self.frame_reports);
        let saved_attempt = frame_scope.saved_attempt();
        let mut state = FrameState::default();
        state.frame_scope = frame_scope;
        let mut frame = WindowFrame {
            host: self,
            resizing,
            from_display_tick,
            state,
        };
        let _outcome = host_step::run(&mut frame);
        frame.state.clear_looped();
        #[cfg(target_os = "macos")]
        self.sync_macos_launch_activity();
        #[cfg(target_os = "windows")]
        if _outcome == host_step::Outcome::Presented
            && let Some(l) = self.win.as_ref()
            && l.surface_ok
            && self.gpu.as_ref().is_some_and(|(gpu, _)| !gpu.is_lost())
            && let Some(hwnd) = crate::platform::win32::hwnd(&l.window)
        {
            crate::platform::win32::paint_wake::acknowledge_os_expose(hwnd);
        }
        self.frame_reports.end_attempt(saved_attempt);
    }

    #[cfg(target_os = "macos")]
    fn sync_macos_launch_activity(&self) {
        let active = !self.life.covered()
            && !self.life.finished()
            && (!self.idle
                || self.app.rt().scrolling()
                || !self.after_presented.is_empty()
                || self.app.rt().has_pending_after_presented());
        crate::platform::macos::launch::set_window_active(self.slot as u64, active);
    }
}

#[derive(Default)]
#[doc(hidden)] pub struct FrameState {
    #[doc(hidden)] pub hidden: bool,
    #[doc(hidden)] pub live_resize: bool,
    #[doc(hidden)] pub corners: f32,
    #[doc(hidden)] pub target: Option<Instant>,
    #[cfg(target_os = "macos")]
    prewarm: Option<crate::platform::macos::Prewarm>,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub deferred: bool,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub shown: Option<crate::platform::macos::PresumeShown>,
    #[doc(hidden)] pub drawable: Option<u64>,
    #[cfg(any(
        target_os = "macos",
        all(target_os = "windows", feature = "windows-system-material")
    ))]
    #[doc(hidden)] pub materials_checked: bool,
    #[cfg(target_os = "macos")]
    frame_time: Option<Instant>,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub transactional: bool,
    #[cfg(target_os = "macos")]
    used_copy_src: bool,
    #[cfg(target_os = "macos")]
    used_metal_alpha: bool,
    #[cfg(target_os = "macos")]
    timeout_cause: Option<TimeoutCause>,
    frame_decision: crate::window::surface::FrameDecision,
    #[doc(hidden)] pub quiet_tick: QuietTick,
    ran_loop_step: bool,
    looped: Option<Vec<u32>>,
    profile: FrameProfile,
    post_acquire_done: bool,
    #[doc(hidden)] pub now: Option<Instant>,
    quiet_step: Option<std::time::Duration>,
    report_started: Option<Instant>,
    #[doc(hidden)] pub encoded: Option<Instant>,
    frame_scope: FrameStageScope,
    present_returned: Option<Instant>,
    urgent_admitted: bool,
    #[doc(hidden)] pub quiet_origin: Option<crate::window::surface::QuietOrigin>,
    #[doc(hidden)] pub post_acquire_live_checked: bool,
    #[cfg(feature = "native-surface")]
    pre_prepare_surface_revs: Vec<u64>,
    #[cfg(any(
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ),
    ))]
    gate_now: Option<Instant>,
    #[cfg(any(
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ),
    ))]
    #[doc(hidden)] pub external_wake: bool,
    #[cfg(target_os = "windows")]
    under_alpha_checked: bool,
    #[cfg(target_os = "windows")]
    win32_ime: reacquire::DeferredIme,
}

impl FrameState {
    /// Recycles any checked-out `loop_step` patched-indices buffer before clearing `looped` so
    /// `LOOP_PATCHED_IN_FLIGHT` stays balanced across fallback paths, early exits, and unwinds.
    #[inline]
    fn clear_looped(&mut self) {
        if let Some(buf) = self.looped.take() {
            quiet::recycle_loop_patched_scratch(buf);
        }
    }
}

impl Drop for FrameState {
    #[inline]
    fn drop(&mut self) {
        self.clear_looped();
    }
}

#[doc(hidden)] pub struct WindowFrame<'a> {
    #[doc(hidden)] pub host: &'a mut Host,
    #[doc(hidden)] pub resizing: bool,
    #[doc(hidden)] pub from_display_tick: bool,
    #[doc(hidden)] pub state: FrameState,
}

impl WindowFrame<'_> {
    /// Checks minimized / zero-size state and reconfigures a stale swap chain (including
    /// coalesced X11 and Windows resizes staged in `Host::on_resized`) right before acquiring the
    /// drawable. On X11 and Windows, reconciles the runtime viewport with the live swap-chain
    /// extent whenever geometry advanced past or reverted from a staged resize so presented
    /// content remains 1:1 unscaled.
    fn prepare_surface_for_acquire(&mut self) -> Result<(), Missed> {
        let (Some(l), Some((gpu, _))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return Err(Missed::Unconfigured);
        };
        let inner = l.window.inner_size();
        #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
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
                    self.host
                        .meter
                        .failed(crate::frame::surface_stats::failure_from_missed(
                            Missed::Unconfigured,
                        ));
                    return Err(Missed::Unconfigured);
                }
                #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
                {
                    sync_viewport = cfg!(target_os = "windows") || !self.host.wayland;
                }
            }
            AcquirePrep::Ready => {
                #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
                if (cfg!(target_os = "windows") || !self.host.wayland)
                    && l.surface_ok
                    && l.take_pending_surface_resize().is_some()
                {
                    sync_viewport = true;
                }
            }
        }
        #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
        if sync_viewport {
            let scale = l.window.scale_factor() as f32;
            let viewport = (
                l.config.width as f32 / scale,
                l.config.height as f32 / scale,
            );
            let rt = self.host.app.rt_mut();
            if viewport != rt.window_viewport() || (scale - rt.window_scale()).abs() > f32::EPSILON
            {
                rt.set_viewport(viewport, scale);
            }
        }
        Ok(())
    }

    fn window_needs_reblend(&self) -> bool {
        let rt = self.host.app.rt();
        let srgb = self
            .host
            .gpu
            .as_ref()
            .is_some_and(|(_, renderer)| renderer.srgb_blend() != rt.srgb_blend());
        let depth = self.host.wide_color_depth != rt.wide_color_depth()
            && self
                .host
                .win
                .as_ref()
                .is_some_and(|l| crate::window::is_wide_color_config(&l.config));
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
        let hdr10 = self.host.wayland
            && !self.host.wide_color
            && self.host.win.as_ref().is_some_and(|l| {
                l.surface_ok
                    && l.surface.is_some()
                    && l.config.width > 0
                    && l.config.height > 0
                    && l.native.wayland_hdr10.needs_reconfigure(
                        crate::window::surface::wayland_hdr10::any_visible_hdr10_surface(
                            &rt.surfaces,
                            (l.config.width, l.config.height),
                        ),
                        crate::window::is_wide_color_config(&l.config),
                    )
            });
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10")))]
        let hdr10 = false;
        srgb || depth || hdr10
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
    fn clear_wayland_hdr10_unavailable_if_idle(&mut self) {
        let Some(l) = self.host.win.as_mut() else { return };
        if l.native.wayland_hdr10.is_unavailable() && l.config.width > 0 && l.config.height > 0 {
            let want = crate::window::surface::wayland_hdr10::any_visible_hdr10_surface(
                &self.host.app.rt().surfaces,
                (l.config.width, l.config.height),
            );
            l.native.wayland_hdr10.clear_unavailable_if_idle(want);
        }
    }

    fn reblend_surface(&mut self) -> bool {
        self.reblend_surface_inner(None)
    }

    fn reblend_surface_after_step(&mut self, info: &mut crate::frame::host_step::StepInfo) -> bool {
        self.reblend_surface_inner(Some(info))
    }

    fn reblend_surface_inner(&mut self, after_step: Option<&mut crate::frame::host_step::StepInfo>) -> bool {
        self.host.revoke_stall_present();
        let (Some(l), Some((gpu, renderer))) = (self.host.win.as_mut(), self.host.gpu.as_mut())
        else {
            return false;
        };
        #[cfg(target_os = "windows")]
        l.wait_present_worker();
        let Some(surface) = l.surface.as_ref() else {
            return false;
        };
        let rt = self.host.app.rt_mut();
        let prev_rt_srgb = rt.srgb_blend();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
        let hdr_outcome = if self.host.wayland
            && !self.host.wide_color
            && l.surface_ok
            && l.config.width > 0
            && l.config.height > 0
        {
            let want = crate::window::surface::wayland_hdr10::any_visible_hdr10_surface(
                &rt.surfaces,
                (l.config.width, l.config.height),
            );
            l.native.wayland_hdr10.sync(
                surface,
                gpu,
                &mut l.config,
                renderer,
                &mut l.alpha,
                rt,
                want,
                Some(&mut self.host.meter),
            )
        } else {
            crate::window::surface::wayland_hdr10::Hdr10Sync::PassThrough
        };
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
        let (ok, bumped) = match hdr_outcome {
            crate::window::surface::wayland_hdr10::Hdr10Sync::Handled { reconfigured } => (true, reconfigured),
            crate::window::surface::wayland_hdr10::Hdr10Sync::Failed => (false, false),
            crate::window::surface::wayland_hdr10::Hdr10Sync::PassThrough => {
                let needs_core = renderer.srgb_blend() != rt.srgb_blend()
                    || (self.host.wide_color_depth != rt.wide_color_depth()
                        && crate::window::is_wide_color_config(&l.config));
                if needs_core {
                    let ok = crate::window::surface::wayland_color::reblend_window_surface(
                        &l.window, surface, gpu, &mut l.config, renderer, &mut l.alpha, rt,
                        &mut self.host.wide_color_depth, Some(&mut self.host.meter),
                    );
                    (ok, ok)
                } else {
                    (true, false)
                }
            }
        };
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10")))]
        let (ok, bumped) = {
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            let ok = crate::window::surface::wayland_color::reblend_window_surface(
                &l.window, surface, gpu, &mut l.config, renderer, &mut l.alpha, rt,
                &mut self.host.wide_color_depth, Some(&mut self.host.meter),
            );
            #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
            let ok = crate::window::surface::reblend_core(
                surface, gpu, &mut l.config, renderer, &mut l.alpha, rt,
                &mut self.host.wide_color_depth, Some(&mut self.host.meter),
            );
            (ok, ok)
        };
        let cur_rt_srgb = rt.srgb_blend();
        if bumped {
            l.bump_swap_generation();
        }
        if ok && crate::window::is_wide_color_config(&l.config) {
            self.host.wide_color_blend = if cur_rt_srgb {
                crate::WideColorBlend::Srgb
            } else {
                crate::WideColorBlend::Linear
            };
        }
        l.damage.reset();
        #[cfg(target_os = "windows")]
        l.native.slot.reconfigured(ok);
        #[cfg(target_os = "macos")]
        if ok {
            l.note_surface_configured();
        }
        if ok && let Some(info) = after_step && cur_rt_srgb != prev_rt_srgb {
            self.state.ran_loop_step = false;
            self.state.clear_looped();
            let more = self.host.app.frame(0.0);
            info.runtime_animating |= more;
            info.animating |= more;
        }
        ok
    }

    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wants_native_dot_cycles(hidden: bool, rt: &RuntimeCore, tracing: bool) -> bool {
        !hidden
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_subtree_captures()
            && !tracing
            && !rt.loop_check_on()
    }

    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wants_native_carets(
        hidden: bool,
        full_screen: bool,
        rt: &RuntimeCore,
        tracing: bool,
        setup_failed: bool,
        env_enabled: bool,
    ) -> bool {
        env_enabled
            && !full_screen
            && !setup_failed
            && Self::wants_native_dot_cycles(hidden, rt, tracing)
    }

    #[cfg(target_os = "macos")]
    fn apply_macos_native_paint_flags(hidden: bool, tracing: bool, l: &Win, rt: &mut RuntimeCore) {
        let nd = Self::wants_native_dot_cycles(hidden, rt, tracing);
        let nc = Self::wants_native_carets(
            hidden,
            l.is_full_screen(),
            rt,
            tracing,
            l.native.carets.setup_failed(),
            crate::platform::macos::caret::ca_carets_enabled(),
        );
        rt.paint.set_native_materials(l.native.materials.native());
        rt.paint.set_native_dot_cycles(nd);
        rt.paint.set_native_carets(nc);
    }

    #[cfg(target_os = "macos")]
    fn ensure_dot_cycles_for_capture(&mut self, info: &mut StepInfo) {
        let tracing = self.host.is_tracing();
        let (full_screen, setup_failed) = self
            .host
            .win
            .as_ref()
            .map_or((false, false), |l| (l.is_full_screen(), l.native.carets.setup_failed()));
        let rt = self.host.app.rt();
        let wants_dc = Self::wants_native_dot_cycles(self.state.hidden, rt, tracing);
        let wants_ca = Self::wants_native_carets(
            self.state.hidden,
            full_screen,
            rt,
            tracing,
            setup_failed,
            crate::platform::macos::caret::ca_carets_enabled(),
        );
        let demote_dc = !wants_dc && !rt.paint.host_dot_cycles().is_empty();
        let demote_ca = !wants_ca && !rt.paint.host_carets().is_empty();
        if demote_dc || demote_ca {
            let paint = &mut self.host.app.rt_mut().paint;
            if !wants_dc { paint.set_native_dot_cycles(false); }
            if !wants_ca { paint.set_native_carets(false); }
            self.state.ran_loop_step = false;
            self.state.clear_looped();
            let more = self.host.app.frame(0.0);
            info.runtime_animating |= more;
            info.animating |= more;
        }
    }

    #[cfg(target_os = "macos")]
    fn frame_needs_copy_src(&self) -> bool {
        let Some(l) = self.host.win.as_ref() else {
            return false;
        };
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
        let may_restore = self.host.life.shown() && self.host.life.uncovered() || self.host.launcher();
        let rt = self.host.app.rt();
        let want_after = !self.state.hidden && rt.has_pending_after_presented();
        let keep_after = want_after || self.host.after_presented.has_pending_drawable();
        let obs_on = self.host.frame_reports.obs_fast_path_target().is_some();
        if let Some(l) = self.host.win.as_mut() {
            if may_restore {
                let _ = l.restore_hidden_drawable_internal();
            }
            if want_after {
                l.ensure_after_presented_hook();
            }
            if let Some(log) = l.native.present_log.as_ref() {
                if !keep_after && log.has_temporary_callbacks() {
                    log.set_after_presented_active(false);
                }
                let hw_period = l.native.pacing.as_ref().map(|p| p.hw_period());
                if obs_on && let Some(period) = hw_period {
                    log.set_expected_period(period);
                }
                log.set_obs_active(obs_on);
                let tracks_fifo = !self.state.hidden
                    && !self.state.live_resize
                    && !l.native.materials.presents_with_transaction()
                    && crate::window::surface::present_mode_tracks_fifo_drain(l.config.present_mode);
                log.note_fifo_acquire(if tracks_fifo { self.state.target } else { None }, hw_period);
            }
        }
        let (Some(l), Some((gpu, _))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return true;
        };
        if !l.surface_ok {
            return true;
        }
        let Some(surface) = l.surface.as_ref() else {
            return true;
        };
        let rt = self.host.app.rt();
        let has_compositor = self.host.app.has_compositor();
        let size = (l.config.width, l.config.height);
        let has_alpha = l.alpha.is_some();
        let ok = match sync_metal_copy_src_before_acquire(
            surface,
            gpu,
            &mut l.config,
            &mut l.native.copy_src,
            || {
                frame_needs_drawable_copy_src(
                    &rt.instances,
                    size,
                    has_compositor,
                    rt.has_pending_frame_captures(),
                    has_alpha,
                )
            },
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
                let msg = format!("could not reconfigure a Metal surface for COPY_SRC: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                    Some(self.host.native_handle.key()),
                    &msg,
                );
                l.surface_ok = false;
                self.host
                    .meter
                    .failed(crate::frame::surface_stats::failure_from_missed(
                        Missed::Unconfigured,
                    ));
                false
            }
        };
        ok && self.sync_metal_alpha_pre_acquire()
    }

    #[cfg(target_os = "macos")]
    fn needs_copy_src_upgrade(&self) -> bool {
        self.host
            .gpu
            .as_ref()
            .is_some_and(|(gpu, _)| gpu.backend() == rune_gpu::Backend::Metal)
            && self
                .host
                .win
                .as_ref()
                .is_some_and(|l| l.native.copy_src.needs_post_step_check())
            && self.frame_needs_copy_src()
    }

    #[cfg(target_os = "macos")]
    fn upgrade_copy_src(&mut self) -> bool {
        let (Some(l), Some((gpu, _))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return false;
        };
        let Some(surface) = l.surface.as_ref() else {
            return false;
        };
        match upgrade_metal_copy_src(
            surface,
            gpu,
            &mut l.config,
            &mut l.native.copy_src,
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
                let msg = format!("could not upgrade a Metal surface for COPY_SRC: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                    Some(self.host.native_handle.key()),
                    &msg,
                );
                l.surface_ok = false;
                false
            }
        }
    }


}

/// Pre-acquire readiness decision for a window surface before calling `surface::acquire`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum AcquirePrep {
    /// Window is minimized or has a zero-sized client rect: skip as occluded without touching wgpu.
    SkipOccluded,
    /// `config` already matches the clamped drawable size (or the surface is already unconfigured).
    Ready,
    /// `config` is stale relative to `inner_size` and must be reconfigured before acquiring.
    Reconfigure(u32, u32),
}

/// Checks minimized / zero-sized window state and stale surface config dimensions before acquire.
#[doc(hidden)] pub fn prepare_window_acquire(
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

/// The window's display refresh: its display link's on macOS, else a 1 s TTL-cached monitor query.
#[doc(hidden)] pub fn display_hz(l: &Win) -> Option<f64> {
    #[cfg(target_os = "macos")]
    if let Some(pacing) = &l.native.pacing {
        return Some(pacing.refresh_hz());
    }
    l.cached_display_hz()
}

#[doc(hidden)] pub use quiet::quiet_adjusted_timing;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use quiet::quiet_frame_unchanged;

/// Whether macOS native window presentation state currently blocks `only_loops` and
/// `Gate::QuietTimer` (`PresumeShown` launch priming or unsettled/transactional native materials).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn macos_native_blocking(presumed_shown: bool, materials_require_sync: bool) -> bool {
    presumed_shown || materials_require_sync
}
