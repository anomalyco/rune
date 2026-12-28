//! Linux: a window that is live on the CPU from its first frame, and hands its frames to the GPU
//! once one is ready (`handover`). The design is Windows' (`window::win32::cpu_frame`).
//!
//! The window opens with no GPU: no Vulkan driver is loaded, no device or pipeline made. The
//! CPU renderer (`render::cpu_boot`) paints the real view into a buffer the display takes as it
//! is (`platform::cpu_frames`: a `wl_shm` buffer on Wayland, MIT-SHM or disjoint-rect `PutImage` on X11),
//! and the window comes on screen with that frame. Input, hover, typing and animation run as on
//! any frame. The view's text and images stay where the CPU frames put them: masks the CPU filled
//! upload on the GPU's first frame.

use std::sync::Arc;

use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

use super::handover::{GpuJob, Latest, SurfaceMode};
use crate::frame::host_step::{Gate, RenderPrep, StepInfo};
use crate::platform::cpu_frames::{Frames, Put, Retired};
use crate::render::cpu_boot::CpuPainter;
use crate::time::Instant;
use crate::window::DriverBridge;
use crate::window::cpu_first::{CpuGpuState, NeedsGpuEscalation, NeedsGpuLogGate, NeedsGpuPaint};
use crate::window::cpu_first::frame_host::{
    CpuFrameBackend, CpuFrameState, CpuPaintOpts, CpuWinInit, PreparedFrame, backoff_to_refresh,
    initial_cpu_render_tier, install_cpu_win, log_needs_gpu, mark_first_paint, paint_cpu_frames,
    run_cpu_frame, sync_cpu_win_after_create,
};
use crate::window::host::Host;
use crate::window::host::stepping::FrameMove;
use crate::window::state::Life;
use crate::window::surface::{BackoffEvent, Native, TIMER_FRAME, Win, drawable_size, max_surface_dim, native};
use crate::window::warm_frame::warm_instances;

/// The CPU renderer's side of a window: where its frames go and the painter that knows what
/// the buffer last held.
#[doc(hidden)] pub struct Cpu {
    #[doc(hidden)] pub frames: Frames,
    #[doc(hidden)] pub painter: CpuPainter,
    /// The radius the frames' bottom corners were last cleared at (`clear_corners`).
    radius: f32,
    /// Per-window once-gates for `cpu_first.needs_gpu` and permanent `GpuUnavailable` diagnostics.
    needs_gpu_log: NeedsGpuLogGate,
}

/// A window's CPU side after the window went to the GPU (`Cpu::retire`): it draws nothing and
/// can send the display nothing. What it showed last stays readable, and its buffers stay alive,
/// until the GPU's first frame is on screen.
#[doc(hidden)] pub struct RetiredCpu {
    #[doc(hidden)] pub frames: Retired,
    painter: CpuPainter,
    radius: f32,
    needs_gpu_log: NeedsGpuLogGate,
}

impl Cpu {
    /// The window goes to the GPU (`handover::SurfaceMode::switch`).
    #[doc(hidden)] pub fn retire(self) -> RetiredCpu {
        RetiredCpu { frames: self.frames.retire(), painter: self.painter, radius: self.radius, needs_gpu_log: self.needs_gpu_log }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl Cpu {
    /// A CPU side with no display behind it, and the count of frames a display would have had.
    #[doc(hidden)] pub fn fake(explicit_sync: bool) -> (Cpu, Arc<std::sync::atomic::AtomicUsize>) {
        let (frames, sent) = crate::platform::cpu_frames::fake::Frames::new(explicit_sync);
        (Cpu { frames, painter: CpuPainter::new(1), radius: 0., needs_gpu_log: NeedsGpuLogGate::default() }, sent)
    }
}

impl RetiredCpu {
    /// The CPU side back, where the display allows that (`Retired::revive`); its next frame is
    /// painted and sent whole.
    // Returns `Err(self)` by value to preserve ownership without heap-allocating.
    #[allow(clippy::result_large_err)]
    #[doc(hidden)] pub fn revive(self) -> Result<Cpu, RetiredCpu> {
        let RetiredCpu { frames, mut painter, radius, needs_gpu_log } = self;
        match frames.revive() {
            Ok(mut frames) => {
                frames.forget();
                painter.forget();
                Ok(Cpu { frames, painter, radius, needs_gpu_log })
            }
            Err(frames) => Err(RetiredCpu { frames, painter, radius, needs_gpu_log }),
        }
    }
}

/// Whether a Linux window opens on the CPU renderer.
///
/// Opaque windows follow [`crate::window::CpuFirst::opens_on_cpu_with_pool`]. On Wayland, visible
/// transparent windows also open on the CPU (with `wl_shm` `ARGB8888` buffers) under
/// [`crate::window::CpuFirst::Auto`] or [`crate::window::CpuFirst::Gpu`] with
/// [`crate::gpu::fallback::Policy::Automatic`], then hand over to the GPU once ready.
/// `CpuFirst::Off`, `CpuFirst::Only`, a pinned `WGPU_ADAPTER_NAME`, and X11 transparent windows
/// keep the GPU-first path (with `transparent_gpu_fallback` on pre-swapchain failure).
#[doc(hidden)]
pub const fn opens_on_cpu_with_pool(
    mode: crate::window::CpuFirst,
    policy: crate::gpu::fallback::Policy,
    wayland: bool,
    transparent: bool,
    has_gpu: bool,
    pool_gpu: Option<rune_gpu::DeviceType>,
) -> bool {
    let allow_transparent = wayland
        && matches!(mode, crate::window::CpuFirst::Auto | crate::window::CpuFirst::Gpu)
        && matches!(policy, crate::gpu::fallback::Policy::Automatic);
    mode.opens_on_cpu_with_pool(policy, transparent && !allow_transparent, has_gpu, pool_gpu)
}

/// Whether `host` opens on the CPU renderer on Linux.
#[doc(hidden)]
pub fn opens_on_cpu(host: &Host) -> bool {
    let mode = host.effective_cpu_first();
    if host.first_present.bypasses_cpu_first(mode, true) {
        return false;
    }
    let pool_gpu = host
        .gpu_pool
        .borrow()
        .upgrade()
        .filter(|gpu| !gpu.is_lost())
        .map(|gpu| gpu.adapter.get_info());
    let ty = pool_gpu.as_ref().map(|info| {
        if crate::gpu::pick::is_auto_deferred_info(info) {
            rune_gpu::DeviceType::Cpu
        } else {
            info.device_type
        }
    });
    opens_on_cpu_with_pool(
        mode,
        crate::gpu::pick::env_policy(),
        host.wayland,
        host.options.transparent,
        host.gpu.is_some() || host.has_parked_gpu() || host.initial_gpu.is_some(),
        ty,
    )
}

/// Creation flags forwarded from `Host::try_create` / `Host::create_gpu` into Linux CPU open.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CpuOpen {
    #[doc(hidden)] pub built: bool,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub own_frame: bool,
    #[doc(hidden)] pub forced_native_frame: bool,
}

#[doc(hidden)] pub type HandoverRejected = (
    Arc<Window>,
    Option<crate::a11y_host::Adapter>,
    Option<crate::platform::wayland::transient::TransientGuard>,
);

impl Host {
    /// The rest of `try_create` for a window that opens on the CPU: no GPU, no surface. A
    /// Wayland window comes on screen with its first frame (it has no buffer, and so isn't
    /// shown, before). `Err` gives the window back when the display takes no CPU frames, for
    /// `try_create` to open it on the GPU.
    // Returns owned window, accessibility adapter, and Wayland transient guard on Err without boxing.
    #[allow(clippy::result_large_err)]
    #[doc(hidden)] pub fn open_on_cpu(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: Arc<Window>,
        a11y: Option<crate::a11y_host::Adapter>,
        wayland_transient: Option<crate::platform::wayland::transient::TransientGuard>,
        open: CpuOpen,
    ) -> Result<(), HandoverRejected> {
        self.open_on_cpu_with_job(event_loop, window, a11y, wayland_transient, open, GpuJob::Waiting { tries: 0, retry_at: None })
    }

    /// Fallback for a transparent window whose pre-swapchain GPU startup failed: opens on the CPU
    /// with alpha buffers (`wl_shm` ARGB8888 or X11 32-bit ARGB, falling back to 24-bit opaque
    /// with the theme background if the display gives no alpha) and `GpuJob::Failed` so Vulkan
    /// is never retried in a loop.
    #[allow(clippy::result_large_err)]
    #[doc(hidden)] pub fn open_on_cpu_fallback(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: Arc<Window>,
        a11y: Option<crate::a11y_host::Adapter>,
        wayland_transient: Option<crate::platform::wayland::transient::TransientGuard>,
        open: CpuOpen,
    ) -> Result<(), HandoverRejected> {
        self.open_on_cpu_with_job(event_loop, window, a11y, wayland_transient, open, GpuJob::Failed)
    }

    #[allow(clippy::result_large_err)]
    fn open_on_cpu_with_job(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: Arc<Window>,
        a11y: Option<crate::a11y_host::Adapter>,
        wayland_transient: Option<crate::platform::wayland::transient::TransientGuard>,
        open: CpuOpen,
        job: GpuJob,
    ) -> Result<(), HandoverRejected> {
        let CpuOpen { built, visible, own_frame, forced_native_frame } = open;
        let phys = window.inner_size();
        let size = drawable_size(None, (phys.width, phys.height), max_surface_dim(None));
        // A client-side frame's window keeps its pixels' alpha for the frame's corner arcs; a
        // transparent window asks for alpha buffers too (falling back to 24-bit opaque on X11
        // servers without a 32-bit ARGB visual).
        let want_alpha = self.client_frame(&window) || self.options.transparent;
        let Some(frames) = Frames::new(&window, size, want_alpha) else { return Err((window, a11y, wayland_transient)) };
        let has_alpha = frames.has_alpha();
        crate::render::cpu_boot::attach_text(&mut self.app.rt_mut().text.atlas);
        let cpu = Cpu { frames, painter: CpuPainter::new(crate::window::cpu_first::painter_threads()), radius: 0., needs_gpu_log: NeedsGpuLogGate::default() };
        crate::marks::mark("cpu.side");
        let actual_transparent = self.options.transparent && has_alpha;
        if self.options.transparent && !actual_transparent {
            let key = self.native_handle.key();
            eprintln!("transparency unavailable for {key}; using an opaque window");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceTransparencyUnavailable,
                Some(key),
                "transparency unavailable; using an opaque window",
            );
        }
        self.app.rt_mut().set_transparent(actual_transparent);
        let scale = window.scale_factor() as f32;
        let render_tier = initial_cpu_render_tier(
            self.effective_cpu_first(),
            matches!(job, GpuJob::Failed),
            true,
        );
        let native_views = {
            let mut nv = crate::window::shell_hooks::LinuxNativeViews::default();
            nv.set_owned_display(event_loop.owned_display_handle());
            let handle = self.native_handle.clone();
            nv.set_wake(std::rc::Rc::new(move || handle.send(crate::window::WakeEvent::App)));
            nv
        };
        let native = Native {
            native_views,
            mode: SurfaceMode::Cpu { cpu, job },
            wayland_present: (self.wayland && self.frame_presented.wanted())
                .then(|| crate::platform::wayland::presentation::SurfacePresentation::for_window(&window))
                .flatten(),
            wayland_present_probed: self.frame_presented.wanted(),
            wayland_transient,
            float_on_open: crate::window::chrome::float_on_open::State::new(self.float_on_open),
            own_frame,
            forced_native_frame,
            // AT-SPI's adapter waits for the first frame, where the loop makes it
            // (`Host::a11y_after_frame`), so its D-Bus thread and session bus stay off launch.
            a11y_start: if crate::a11y::env_a11y_disabled() {
                native::A11yStart::Made
            } else {
                native::A11yStart::AfterFirstFrame
            },
            ..Default::default()
        };
        let init = CpuWinInit {
            size, scale, usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            has_alpha, visible, settle_reveal: self.shown && !built, launcher: false,
            render_tier,
        };
        install_cpu_win(self, window, a11y, native, init);
        self.apply_window_color_scheme();
        self.sync_window_backdrop(false);
        self.sync_keep_awake(); self.sync_shortcuts_inhibit_visibility();
        self.apply_placement(event_loop);
        if !self.announce_created(false) { return Ok(()); }
        sync_cpu_win_after_create(self, visible);
        // The first frame comes with the loop's redraw, as a GPU window's does here: winit draws
        // a Wayland client-side frame (its title bar and shadow, on subsurfaces that show with
        // the window's next commit) just before it asks for that redraw, so the commit that
        // puts the window on screen carries them. Drawn here, the window stood without its
        // title bar until its next frame. Hidden X11 windows stay `Life::Unopened` with zero
        // redraws until shown.
        if visible && let Some(w) = &self.win { w.request_redraw(); }
        Ok(())
    }

    /// A frame drawn by the CPU renderer: the runtime steps, the painter repaints the tiles that
    /// changed, and only those rectangles go to the display.
    #[doc(hidden)] pub fn draw_cpu(&mut self, resizing: bool) {
        run_cpu_frame(self, resizing, LinuxCpuFrame);
    }
}

struct LinuxCpuFrame;

impl CpuFrameBackend for LinuxCpuFrame {
    const LATCH_POST_FRAME: bool = false;

    fn gate(&mut self, host: &mut Host, state: &mut CpuFrameState) -> Gate {
        let rt_scale_bits = host.app.rt().env.scale.to_bits();
        let Some(l) = host.win.as_mut() else { return Gate::Skip };
        let minimized = l.minimized();
        let size = (l.config.width, l.config.height);
        let scale_bits = (l.window.scale_factor() as f32).to_bits();
        let Some(cpu) = l.native.mode.cpu() else { return Gate::Skip };
        // The display threw away what the window showed and asks for it again: the window is in
        // sight, so this frame is drawn and sent whole. Never let a pending X11 Expose override
        // hiding or minimization (which would draw off-screen and emit `RestEvent::Drew`).
        let cpu_has_alpha = cpu.frames.has_alpha();
        let owed = host.life.shown() && !minimized && cpu.frames.exposed(false);
        let backing_mismatch = cpu.frames.painted_size() != Some(size)
            || !cpu.painter.has_retained_size(size)
            || scale_bits != rt_scale_bits;
        if linux_cpu_frame_covered(host.life, minimized, owed) {
            return state.skip_covered(host);
        }
        if !owed && !state.resizing && l.backing_off(crate::time::now()) { return Gate::Skip; }
        l.timer_frame.drawn();
        let under_state = l.native.wayland_under_alpha;
        let meter_paced = l.paced_for_stats();
        let suppress = !host.wayland || !cpu_has_alpha || under_state.is_unsupported();
        host.app.rt_mut().paint.set_suppress_under_punch(suppress);
        state.finish_gate(host, false, owed, meter_paced, backing_mismatch)
    }

    fn after_sync_platform(&mut self, host: &mut Host, _info: &StepInfo) {
        host.sync_wayland_drop();
    }

    fn prepare_render(&mut self, host: &mut Host, state: &mut CpuFrameState) -> RenderPrep<PreparedFrame> {
        let mode = host.effective_cpu_first();
        let policy = crate::gpu::pick::env_policy();
        let radius = host.win.as_ref().map_or(0., |l| host.corner_radius(l));
        let Some(l) = host.win.as_mut() else { return RenderPrep::Abort };
        let size = (l.config.width, l.config.height);
        // What the window draws now, for the GPU thread's warm frame (`handover::Latest`).
        if let SurfaceMode::Cpu { job: GpuJob::Building { latest, .. }, .. } = &l.native.mode {
            *latest.lock().unwrap_or_else(|e| e.into_inner()) = Latest { instances: warm_instances(&host.app.rt().instances), size };
        }
        let first_frame_ready = l.first_frame.ready();
        let gpu_state = match &l.native.mode {
            SurfaceMode::Cpu { job: GpuJob::Waiting { .. }, .. } => CpuGpuState::Waiting,
            SurfaceMode::Cpu { job: GpuJob::Building { .. }, .. } => CpuGpuState::Building,
            SurfaceMode::Cpu { job: GpuJob::SoftwareDeferred, .. } => CpuGpuState::SoftwareDeferred,
            SurfaceMode::Cpu { job: GpuJob::Failed, .. } => CpuGpuState::Failed,
            SurfaceMode::Gpu | SurfaceMode::Handing { .. } => return RenderPrep::Abort,
        };
        let gpu_failed = gpu_state == CpuGpuState::Failed;
        let Some(cpu) = l.native.mode.cpu() else { return RenderPrep::Abort };
        // The corners' arcs moved (the window was maximized, or left it): every pixel is painted
        // again, as nothing says which the last clearing changed.
        if cpu.radius != radius {
            cpu.radius = radius;
            cpu.frames.forget();
        }
        let Cpu { frames, painter, needs_gpu_log, .. } = &mut *cpu;
        let has_alpha = frames.has_alpha();
        let opts = CpuPaintOpts { size, dt: state.dt, update_ms: state.update_ms, sync_resident_caches: true, report_degraded_blocker: true };
        match paint_cpu_frames(
            frames, painter, &mut *host.app, &host.frame_capture, opts,
            |why| mode.needs_gpu_policy(policy, gpu_state, first_frame_ready, why).paint == NeedsGpuPaint::PaintDegraded,
            |bytes, stride, rects| clear_corners(bytes, stride, size, radius, rects),
        ) {
            Ok((mut plan, kept, degraded)) => {
                if let Some((why, cause_idx)) = degraded {
                    crate::marks::mark("cpu_first.degraded_paint");
                    mark_first_paint();
                    let escalation = mode.needs_gpu_policy(policy, gpu_state, first_frame_ready, why).escalation;
                    match escalation {
                        NeedsGpuEscalation::StayOnCpu => {}
                        NeedsGpuEscalation::GpuUnavailable => {
                            if needs_gpu_log.take(escalation) {
                                log_needs_gpu(host.app.rt(), why, cause_idx, !first_frame_ready, false);
                            }
                        }
                        NeedsGpuEscalation::ProbeHardwareOnly => {
                            host.start_gpu_probe_hardware_only(first_frame_ready);
                        }
                        NeedsGpuEscalation::EscalateAllowSoftware => {
                            if needs_gpu_log.take(escalation) {
                                log_needs_gpu(host.app.rt(), why, cause_idx, !first_frame_ready, !gpu_failed);
                            }
                            host.start_gpu_for_needs_gpu();
                        }
                    }
                }
                if !kept { state.owed = true; }
                if radius > 0. { plan.clear_scroll_blit(); }
                if host.wayland
                    && !has_alpha
                    && !gpu_failed
                    && !matches!(mode, crate::window::CpuFirst::Only)
                    && !host.app.rt().native_views().is_empty()
                {
                    host.start_gpu_probe_hardware_only(first_frame_ready);
                }
                RenderPrep::Ready(Some(plan))
            }
            Err(None) => {
                // The compositor holds every buffer, or there's no memory for one: tried again soon.
                l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
                RenderPrep::Abort
            }
            Err(Some((why, cause_idx))) => {
                let escalation = mode.needs_gpu_policy(policy, gpu_state, first_frame_ready, why).escalation;
                let gpu_unavailable = gpu_failed || matches!(escalation, NeedsGpuEscalation::GpuUnavailable);
                let waits_for_gpu = matches!(
                    escalation,
                    NeedsGpuEscalation::ProbeHardwareOnly | NeedsGpuEscalation::EscalateAllowSoftware
                );
                if needs_gpu_log.take(escalation) {
                    log_needs_gpu(host.app.rt(), why, cause_idx, !first_frame_ready, waits_for_gpu);
                }
                if gpu_unavailable && !first_frame_ready {
                    let msg = if gpu_failed {
                        "the window needs a GPU to draw, and none could be made"
                    } else {
                        "the window needs a GPU to draw, and GPU handover is disabled"
                    };
                    host.give_up_surface(msg.into());
                    return RenderPrep::Abort;
                }
                match escalation {
                    NeedsGpuEscalation::StayOnCpu | NeedsGpuEscalation::GpuUnavailable => {}
                    NeedsGpuEscalation::ProbeHardwareOnly => {
                        host.start_gpu_probe_hardware_only(first_frame_ready);
                    }
                    NeedsGpuEscalation::EscalateAllowSoftware => host.start_gpu_for_needs_gpu(),
                }
                if !gpu_unavailable && waits_for_gpu {
                    host.idle = false;
                    if let Some(l) = host.win.as_mut() { l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME)); }
                }
                RenderPrep::Abort
            }
        }
    }

    fn render(&mut self, host: &mut Host, state: &mut CpuFrameState, prepared: &mut PreparedFrame) -> bool {
        let Some(plan) = prepared.as_ref() else { return false };
        let Some(l) = host.win.as_mut() else { return false };
        let size = (l.config.width, l.config.height);
        let visible = host.life.shown() && !l.minimized();
        {
            let (nv_draws, nv_scale) = crate::window::shell_hooks::native_view_present_draws(host.app.rt());
            if host.wayland && !host.options.transparent && !l.is_panel() {
                use crate::window::surface::under_alpha::{
                    WaylandUnderAlphaEffect, WaylandUnderAlphaEvent, draws_need_under_alpha,
                };
                let needed = draws_need_under_alpha(nv_draws);
                let cpu_alpha = l.native.mode.cpu().is_some_and(|c| c.frames.has_alpha());
                if cpu_alpha {
                    for eff in l.native.wayland_under_alpha.step(WaylandUnderAlphaEvent::Observe {
                        needed,
                        alpha_is_opaque: false,
                        client_frame: true,
                    }) {
                        match eff {
                            WaylandUnderAlphaEffect::Enable { .. } => l.window.set_transparent(true),
                            WaylandUnderAlphaEffect::Restore { .. } => l.window.set_transparent(false),
                        }
                        state.owed = true;
                    }
                }
            }
            l.native.native_views.sync(&l.window, nv_draws, nv_scale);
        }
        let Some(cpu) = l.native.mode.cpu() else { return false };
        // A frame that changed nothing looks again, having waited for the display, whether it
        // wants the window's pixels: the request that asked for this frame may be why. Also poll
        // non-blockingly when rects are present so an `Expose` drained during X11 SHM completion
        // wait still repaints the whole window (only when visible, so hidden/minimized windows
        // never repaint off-screen from a stale expose).
        let owed = state.owed || (visible && cpu.frames.exposed(plan.is_empty()));
        let upload = plan.upload_plan(size, cpu.frames.stride());
        let put = Put::from_plan(upload, owed);
        let _present = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Present);
        let _present_wd = crate::watchdog::enter_present();
        // winit asks the compositor for the next frame's time with what is committed now.
        let armed = owed || !plan.is_empty();
        if armed { l.window.pre_present_notify(); }
        let sent = cpu.frames.present(put);
        if sent { l.native.native_views.after_present(); }
        if armed && !sent { l.window.cancel_present_notify(); l.window.request_redraw(); }
        state.presented = sent && visible;
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if !host.wayland && sent {
            crate::platform::x11::resize_sync::ack_after_present(&l.window);
        }
        false
    }

    fn on_presented_win(&mut self, win: &mut Win, _state: &CpuFrameState) {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        win.reveal_x11_pending();
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
        let _ = win;
    }

    fn painter_of(win: &mut Win) -> Option<&mut CpuPainter> {
        win.native.mode.cpu().map(|cpu| &mut cpu.painter)
    }

    fn settle_flags(&self, host: &Host, _state: &CpuFrameState, info: &StepInfo) -> (bool, bool) {
        (info.animating || FrameMove::moving(&host.frame_move), true)
    }

    fn after_settle(&mut self, host: &mut Host, state: &CpuFrameState, _now: Instant) {
        let Some(l) = host.win.as_mut() else { return };
        // Motion's next frame: a Wayland compositor says when (its frame callback holds winit's
        // redraw until then) once we ask for the redraw, if this frame sent it anything; otherwise
        // the display's refresh interval from now, as nothing else paces a CPU frame.
        let paced = state.presented && l.native.mode.cpu().is_some_and(|cpu| cpu.frames.paced());
        match next_cpu_frame(host.idle, paced) {
            NextCpuFrame::Idle => {}
            NextCpuFrame::RequestRedraw => l.request_redraw(),
            NextCpuFrame::Backoff => backoff_to_refresh(l),
        }
        host.meter.set_pacing(l.pacing_state(!host.idle));
    }
}

/// What `render::csd_corners` does to a GPU frame, to the pixels a CPU frame just painted
/// (`rects`): outside the arcs of all four corners (`radius` device pixels) the frame
/// composites nothing, and a pixel an arc crosses keeps the arc's coverage of it.
#[doc(hidden)] pub fn clear_corners(bytes: &mut [u8], stride: usize, size: (u32, u32), radius: f32, rects: &[[u32; 4]]) {
    if radius <= 0. || size.0 == 0 || size.1 == 0 { return; }
    let (width, height) = (size.0 as f32, size.1 as f32);
    let r = radius.min(width * 0.5).min(height * 0.5);
    let reach = r.ceil() as u32;
    let left_xs = 0..reach.min(size.0);
    let right_xs = size.0.saturating_sub(reach)..size.0;
    let top_ys = 0..reach.min(size.1);
    let bottom_ys = size.1.saturating_sub(reach)..size.1;
    let painted = |x: u32, y: u32| rects.iter().any(|rect| x >= rect[0] && x < rect[2] && y >= rect[1] && y < rect[3]);
    for (centre, xs, ys, is_left, is_top) in [
        ((r, r), left_xs.clone(), top_ys.clone(), true, true),
        ((width - r, r), right_xs.clone(), top_ys, false, true),
        ((r, height - r), left_xs, bottom_ys.clone(), true, false),
        ((width - r, height - r), right_xs, bottom_ys, false, false),
    ] {
        for y in ys {
            for x in xs.clone() {
                let at = (x as f32 + 0.5, y as f32 + 0.5);
                // The corner's square: from the arc's centre out to the window's edges.
                let inside_x = if is_left { at.0 <= centre.0 } else { at.0 >= centre.0 };
                let inside_y = if is_top { at.1 <= centre.1 } else { at.1 >= centre.1 };
                if !inside_x || !inside_y || !painted(x, y) { continue; }
                let (dx, dy) = (at.0 - centre.0, at.1 - centre.1);
                let distance = (dx * dx + dy * dy).sqrt();
                let t = (distance - (r - 0.5)).clamp(0., 1.);
                let keep = 1. - t * t * (3. - 2. * t);
                if keep >= 1. { continue; }
                let pixel = y as usize * stride + x as usize * 4;
                for byte in &mut bytes[pixel..pixel + 4] { *byte = (f32::from(*byte) * keep + 0.5) as u8; }
            }
        }
    }
}

/// How a Linux CPU-first window schedules its follow-up frame when settling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum NextCpuFrame {
    /// Nothing asks for another frame.
    Idle,
    /// Wayland frame callback will release winit's throttled redraw once we request it.
    RequestRedraw,
    /// Unpaced path (X11, or Wayland frame that presented nothing): pace by display refresh.
    Backoff,
}

/// Whether a Linux CPU frame must skip as covered. A pending X11 `Expose` (`owed`) only
/// overrides occlusion on a shown, non-minimized window; hidden or minimized windows always skip
/// so stale exposes cannot present off-screen or emit `RestEvent::Drew`.
#[doc(hidden)] pub fn linux_cpu_frame_covered(life: Life, minimized: bool, owed: bool) -> bool {
    !life.shown() || minimized || (!owed && !life.uncovered())
}

#[doc(hidden)] pub fn next_cpu_frame(idle: bool, paced: bool) -> NextCpuFrame {
    if idle {
        NextCpuFrame::Idle
    } else if paced {
        NextCpuFrame::RequestRedraw
    } else {
        NextCpuFrame::Backoff
    }
}
