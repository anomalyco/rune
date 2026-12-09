//! Windows: a window that is live on the CPU from its first frame, and hands its frames to the GPU
//! once one is ready, without a seam (`handover`).
//!
//! The window opens with no GPU: the CPU renderer (`render::cpu_boot`) paints the real view into a
//! DIB section, the changed rectangles are copied to the window with GDI, and the window shows
//! with that frame in it. Input, hover, typing and animation run as on any frame. The view's text
//! and images stay where the CPU frames put them: masks the CPU filled upload on the GPU's first
//! frame, so the swap repaints nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

use super::covered_draw::{CoveredDraw, CoveredDrawEvent};
use super::handover::{CpuLastFrame, GpuJob, NeedsGpuFrameAction, SurfaceMode, needs_gpu_frame_action, warm_instances};
use crate::frame::clock::FrameClock;
use crate::window::DriverBridge;
use crate::frame::host_step::{self, Acquire, FrameHost, Gate, RenderPrep, StepInfo};
use crate::platform::win32::dib::{Blit, Dib, Prefault, cpu_dib_capacity, exceeds_dib_limit};
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::chrome::{self, sync_platform_core};
use crate::window::handle::native_window_number;
use crate::window::host::Host;
use crate::window::state::FirstFrame;
use crate::window::surface::{
    Backoff, BackoffEvent, FRAME_LATENCY, HiddenPace, LoopFrame, Native, Presented, Redraw,
    SurfaceRetries, TIMER_FRAME, TimerFrame, Win, drawable_size, max_surface_dim, native, win,
};
use crate::window::{WakeEvent, sync_screen_origin_core};

/// The CPU renderer's side of a window: the buffer it paints in place and the painter that
/// knows what the buffer last held.
pub(in crate::window) struct Cpu {
    buffer: Buffer,
    pub(super) painter: CpuPainter,
    /// What the window has of the buffer.
    pub(super) shown: Shown,
    /// Until the first frame is painted: the window shows with it, then, activating when `true`.
    show: Option<bool>,
    /// Outcome of the most recent CPU `prepare_render` attempt (so `count_drift` only compares
    /// exact same-scene CPU and GPU frames when the GPU takes over).
    pub(super) last_frame: CpuLastFrame,
    /// Whether this window already recorded/logged its `cpu_first.needs_gpu` diagnostic.
    needs_gpu_logged: bool,
}

/// What a CPU window has of its buffer. GDI draws nothing into a hidden window, so the first
/// frame waits in the buffer until the window shows (cloaked: DWM composes it only once it's in).
pub(super) enum Shown {
    /// Nothing painted yet.
    Nothing,
    /// The first frame is painted; the window gets all of it when it shows.
    Waiting,
    /// The last frame copied was `size` big.
    Copied((u32, u32)),
}

/// A window's frame buffer, as big as the window's display (or the window, if larger): a new one
/// has the first frame's rows touched on a worker while that frame is laid out, then it's the
/// window's for every size that fits, with one row length.
enum Buffer {
    /// Being touched; `capacity` is its size.
    Touching(Prefault, (u32, u32)),
    Ready(Dib),
    /// GDI had no memory for one: the next frame tries again.
    Missing,
}

/// The buffer for a client area of `size`: the one there is while it fits; a bigger one (the
/// painter then repaints every tile) when the window outgrew it.
fn ready<'a>(buffer: &'a mut Buffer, painter: &mut CpuPainter, size: (u32, u32)) -> Option<&'a mut Dib> {
    let was = std::mem::replace(buffer, Buffer::Missing);
    let grown = |at: (u32, u32), painter: &mut CpuPainter| {
        painter.forget();
        Dib::new(size.0.max(at.0), size.1.max(at.1)).map_or(Buffer::Missing, Buffer::Ready)
    };
    *buffer = match was {
        Buffer::Ready(dib) if dib.fits(size) => Buffer::Ready(dib),
        Buffer::Ready(dib) => grown((dib.stride() as u32 / 4, 0), painter),
        Buffer::Touching(prefault, at) if size.0 <= at.0 && size.1 <= at.1 => match prefault.take() {
            Some(dib) => Buffer::Ready(dib),
            None => grown(at, painter),
        },
        Buffer::Touching(_, at) => grown(at, painter),
        Buffer::Missing => grown((0, 0), painter),
    };
    match buffer {
        Buffer::Ready(dib) => Some(dib),
        Buffer::Touching(..) | Buffer::Missing => None,
    }
}

impl Cpu {
    pub(super) fn into_dib(self) -> Option<Dib> {
        match self.buffer {
            Buffer::Ready(dib) => Some(dib),
            Buffer::Touching(prefault, _) => prefault.take(),
            Buffer::Missing => None,
        }
    }
}

/// The last frame copied to the window, whole, again (`draw_cpu`).
fn copy_last(cpu: &Cpu, window: &Window) {
    let (Shown::Copied(size), Buffer::Ready(dib)) = (&cpu.shown, &cpu.buffer) else { return };
    if let Some(hwnd) = crate::platform::win32::hwnd(window) { dib.present(hwnd, *size, Blit::All); }
}

/// The first frame, painted while the window was hidden, into the window that now shows, whole
/// (nothing composes the window before its cloak lifts).
fn copy_first(cpu: &mut Cpu, window: &Window, size: (u32, u32)) {
    let (Shown::Waiting, Buffer::Ready(dib)) = (&cpu.shown, &cpu.buffer) else { return };
    let Some(hwnd) = crate::platform::win32::hwnd(window) else { return };
    dib.present(hwnd, size, Blit::All);
    cpu.shown = Shown::Copied(size);
    crate::marks::mark("frame.first.copied");
}

pub(in crate::window) use crate::window::cpu_first::opens_on_cpu;

impl Host {
    /// The CPU side for a new window of `size` physical pixels on a display of `display`: a
    /// buffer as big as the larger, whose first frame's rows a worker touches while that frame is
    /// laid out, and a painter. The text system queues glyph masks for the painter's fill from
    /// now on. Returns the buffer's size with it.
    pub(in crate::window) fn cpu_side(&mut self, size: (u32, u32), display: (u32, u32)) -> Option<(Prefault, (u32, u32), CpuPainter)> {
        let capacity = cpu_dib_capacity(size, display);
        let dib = Dib::new(capacity.0, capacity.1)?;
        crate::render::cpu_boot::attach_text(&mut self.app.rt_mut().text.atlas);
        Some((Prefault::start(dib, size.1), capacity, CpuPainter::new(crate::window::cpu_first::painter_threads())))
    }

    /// The rest of `try_create` for a window that opens on the CPU: no GPU, no surface. Its first
    /// frame paints into the buffer and the window shows with it, activating when it should
    /// (`focus`); a first frame only the GPU can draw shows cloaked until the GPU has drawn it.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::window) fn open_on_cpu(&mut self, event_loop: &ActiveEventLoop, window: Arc<Window>, a11y: Option<crate::a11y::Adapter>, a11y_start: native::A11yStart,
        frame: Option<crate::platform::win32::CustomFrame>, cloak: crate::platform::win32::Cloak, focus: bool, open_as: crate::windows::OpenAs, built: bool) -> Result<(), String> {
        // Maximizing (or full screen) shows a window: cloaked, so it shows only with its frame.
        if open_as != crate::windows::OpenAs::Normal {
            let until = crate::time::now() + win::READY_FALLBACK;
            if open_as.full_screens() { cloak.hold_without_transitions(&window, until, focus); } else { cloak.hold(&window, until, focus); }
            window.set_visible(true);
            chrome::open_as(&window, open_as);
            crate::platform::win32::apply_window_styles(&window, &self.windows_window);
        }
        let phys = window.inner_size();
        let size = drawable_size(None, (phys.width, phys.height), max_surface_dim(None));
        let display = window.current_monitor().map_or((0, 0), |m| (m.size().width, m.size().height));
        let (buffer, painter) = match self.cpu_side(size, display) {
            Some((prefault, capacity, painter)) => {
                crate::marks::mark("cpu.side");
                (Buffer::Touching(prefault, capacity), painter)
            }
            None if exceeds_dib_limit(size) => {
                crate::render::cpu_boot::attach_text(&mut self.app.rt_mut().text.atlas);
                (Buffer::Missing, CpuPainter::new(crate::window::cpu_first::painter_threads()))
            }
            None => return Err("no memory for the window's frame buffer".into()),
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
            format: wgpu::TextureFormat::Bgra8Unorm,
            width: size.0,
            height: size.1,
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: FRAME_LATENCY,
            alpha_mode: wgpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: Default::default(),
        };
        let scale = window.scale_factor() as f32;
        {
            let rt = self.app.rt_mut();
            rt.set_system_dark(crate::platform::preferences::window_dark(&window, self.args.theme.as_deref()));
            rt.set_viewport((size.0 as f32 / scale, size.1 as f32 / scale), scale);
            rt.set_transparent(false);
            rt.set_renderer_kind(crate::RendererKind::Cpu);
            // Reopening paints the settled state in the first frame (guarantee 8).
            if self.shown && !built { rt.settle_reveal(); }
        }
        self.shown = true;
        self.life.show();
        self.idle = true;
        self.app.set_live_visible(true);
        *crate::sync::lock_unpoisoned(&self.native_handle.native.window) = Arc::downgrade(&window);
        self.native_handle.native.number.store(native_window_number(&window).unwrap_or(0), Ordering::Release);
        self.native_handle.native.concealed.store(false, Ordering::Release);
        let native = {
            let mode = SurfaceMode::Cpu { cpu: Cpu { buffer, painter, shown: Shown::Nothing, show: Some(focus), last_frame: CpuLastFrame::None, needs_gpu_logged: false }, job: GpuJob::Waiting { tries: 0, retry_at: None } };
            let aspect_ratio = self.aspect_ratio.and_then(|r| crate::platform::win32::AspectRatio::install(&window, r));
            let native_views = {
                let nv = crate::native_view::windows::NativeViews::default();
                let handle = self.native_handle.clone();
                nv.set_wake(std::rc::Rc::new(move || handle.send(WakeEvent::App)));
                nv
            };
            Native { cloak, frame, aspect_ratio, mode, a11y_start, native_views, ..Default::default() }
        };
        self.win = Some(Win {
            a11y,
            native,
            first_frame: FirstFrame::opened(crate::time::now()),
            surface: None,
            config,
            surface_ok: true,
            surface_retries: SurfaceRetries::default(),
            window,
            backoff: Backoff::default(),
            hidden_pace: HiddenPace::default(),
            cursor: crate::cursor::os::OsCursor::new(),
            pointer_grab: Default::default(),
            alpha: None,
            corners: None,
            timer_frame: TimerFrame::default(),
            loop_frame: LoopFrame::default(),
            damage: Default::default(),
            presented: None,
            covered_draw: CoveredDraw::Current,
            redraw: std::cell::Cell::new(Redraw::Idle),
        });
        self.sync_keep_awake();
        self.sync_window_opacity_on_create();
        self.apply_placement(event_loop);
        if !self.announce_created(false) { return Ok(()); }
        if let Some(w) = self.win.as_mut() {
            let size = w.window.inner_size();
            let scale = w.window.scale_factor() as f32;
            let rt = self.app.rt_mut();
            if size.width > 0 && size.height > 0 {
                w.resize_surface(None, size, &mut self.meter);
                rt.set_viewport((w.config.width as f32 / scale, w.config.height as f32 / scale), scale);
            }
            sync_screen_origin_core(rt, &w.window);
            self.pacing_config.focused = w.window.has_focus();
            w.set_frame_cap(self.pacing_config.frame_cap());
        }
        // If `on_window` or `on_window_geometry` already asked to close/quit/minimize at creation,
        // skip the synchronous first CPU frame so closing from creation draws zero frames.
        if self.closing_at_creation() { return Ok(()); }
        // The first frame, into the hidden window, then the window with it.
        crate::marks::mark("frame.first.begin");
        self.draw_cpu(false);
        crate::marks::mark("frame.first.done");
        let Some(w) = self.win.as_mut() else { return Ok(()) };
        if !w.first_frame.ready() {
            // Only the GPU draws this frame (`start_gpu` began it): shown cloaked until it has.
            if let SurfaceMode::Cpu { cpu, .. } = &mut w.native.mode { cpu.show = None; }
            w.native.cloak.hold(&w.window, crate::time::now() + win::READY_FALLBACK, focus);
            w.window.set_visible(true);
            crate::platform::win32::apply_window_skip_taskbar(&w.window, &self.windows_window);
            return Ok(());
        }
        // `draw_cpu` showed it with the frame.
        if w.window.has_focus() { self.app.window_focus(true); }
        Ok(())
    }

    /// A frame drawn by the CPU renderer: the runtime steps, the painter repaints the tiles that
    /// changed, and only those rectangles go to the window. While handing over, the GPU draws the
    /// same instances too.
    pub(in crate::window) fn draw_cpu(&mut self, resizing: bool) {
        self.reset_frame_hold();
        let frame_scope = self.observability.enter_frame(&mut self.frame_reports);
        let saved_attempt = frame_scope.saved_attempt();
        let mut frame = CpuWindowFrame {
            host: self,
            resizing,
            owed: false,
            hidden: false,
            now: None,
            encoded: None,
            frame_scope,
        };
        host_step::run(&mut frame);
        self.frame_reports.end_attempt(saved_attempt);
    }
}

struct CpuWindowFrame<'a> {
    host: &'a mut Host,
    resizing: bool,
    owed: bool,
    hidden: bool,
    now: Option<Instant>,
    encoded: Option<Instant>,
    frame_scope: crate::frame::stage::FrameStageScope,
}

impl FrameHost for CpuWindowFrame<'_> {
    type Drawable = ();
    type Prepared = Option<Vec<[u32; 4]>>;

    fn gate(&mut self) -> Gate {
        // The system threw away what the window showed (it was covered whole, then came back) and
        // asks for it again: the window is in sight, whatever the occlusion tracker said last, so
        // this frame is drawn and copied whole. Skipped, the system would count it painted, and the
        // window would show what's behind it until something changed.
        let owed = self.host.win.as_ref().is_some_and(|w| crate::platform::win32::repaint_owed(&w.window));
        // Handing over: input that comes gives way to nothing. The CPU draws it now and the
        // hand-over waits for a frame at rest; otherwise, with the GPU's frame not finished yet,
        // nothing new until it is (a repaint the system asks for meanwhile gets the last frame).
        if let Some(w) = self.host.win.as_mut() && let SurfaceMode::HandingOver { cpu, done, paused, since, readback, .. } = &mut w.native.mode {
            if self.host.app.rt().has_pending_input() {
                if !*paused { crate::marks::mark("gpu.window.paused"); }
                (*done, *readback, *paused, *since) = (None, None, true, crate::time::now());
            } else if done.is_some() {
                if owed { copy_last(cpu, &w.window); }
                return Gate::Skip;
            }
        }
        let launcher = self.host.launcher();
        let Some(l) = self.host.win.as_ref() else { return Gate::Skip };
        let hidden = launcher && !self.host.life.shown();
        // The frame both renderers draw to hand over draws in sight or not: covered, the window
        // would stay on the CPU until it showed again.
        let handing = matches!(l.native.mode, SurfaceMode::HandingOver { done: None, .. });
        // A covered window's owed frame (`CoveredDraw`) draws, settled.
        let cover_owed = !l.minimized() && l.covered_draw.drawing();
        let covered = !owed && !handing && !cover_owed && ((!launcher && !self.host.life.uncovered()) || l.minimized());
        if covered {
            self.frame_scope.end();
            self.host.covered_frame();
            return Gate::Skip;
        }
        if cover_owed {
            self.host.app.rt_mut().settle_reveal();
            if let Some(w) = self.host.win.as_mut() { w.covered_draw = w.covered_draw.step(CoveredDrawEvent::Drawn); }
        }
        let Some(l) = self.host.win.as_ref() else { return Gate::Skip };
        if !owed && !handing && !self.resizing && l.backing_off(crate::time::now()) { return Gate::Skip; }
        let Some(l) = self.host.win.as_mut() else { return Gate::Skip };
        l.timer_frame.drawn();
        if self.host.native_handle.native.number.load(Ordering::Relaxed) == 0 {
            self.host.native_handle.native.number.store(native_window_number(&l.window).unwrap_or(0), Ordering::Release);
        }
        if !hidden { self.host.meter.redraw(l.paced_for_stats()); }
        self.owed = owed;
        self.hidden = hidden;
        Gate::Draw
    }

    fn before_acquire(&mut self) {
        if !self.hidden && !self.resizing { self.host.step_frame(crate::time::now()); }
        let Some(l) = self.host.win.as_mut() else { return };
        l.backoff_step(BackoffEvent::Lapsed);
        l.backoff_step(BackoffEvent::Presented);
        if self.host.frame_reports.wanted() {
            self.host.frame_reports.set_refresh(l.window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).map(|hz| hz as f64 / 1000.0));
        }
    }

    fn acquire(&mut self) -> Acquire<()> { Acquire::Ready(()) }

    fn step_runtime(&mut self) -> StepInfo {
        let _runtime = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Runtime);
        self.host.frame_reports.latch_input();
        let now = crate::time::now();
        self.now = Some(now);
        if self.hidden && self.host.win.as_ref().is_some_and(|l| l.first_frame.settles()) {
            self.host.app.rt_mut().settle_reveal();
        }
        let (animating, dt) = if self.hidden {
            self.host.clock.hold(now);
            (self.host.app.frame(0.0), 0.0)
        } else {
            self.host.app.clock_advance(&mut self.host.clock, now, false)
        };
        if self.hidden && let Some(l) = self.host.win.as_mut() { l.hidden_pace.rendered(now); }
        let _ = self.host.app.rt_mut().take_hold_frame();
        crate::marks::mark_once(&FIRST_LAYOUT, "frame.first.layout");
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
    }

    fn sync_after_step(&mut self, info: &mut StepInfo) {
        let now = self.now.unwrap_or_else(crate::time::now);
        info.update_ms = now.elapsed().as_secs_f64() * 1000.0;
        let menu_scheme = self.host.effective_menu_scheme();
        let Some(l) = self.host.win.as_mut() else { return };
        let rt = self.host.app.rt_mut();
        sync_platform_core(l, rt, &mut self.host.secure_input, &mut self.host.ime, self.host.ime_waits, &self.host.clipboard, menu_scheme);
        let mut quiet_now = false;
        if let SurfaceMode::Cpu { job: GpuJob::Building { latest, animating: moving, ready, .. }, .. } = &mut l.native.mode {
            *latest.lock().unwrap_or_else(|e| e.into_inner()) = warm_instances(&rt.instances);
            *moving = info.animating;
            // The GPU waited for this: a frame at rest, which the hand-over frame draws again.
            quiet_now = !info.animating && ready.is_some();
        }
        if quiet_now { self.host.native_handle.send(WakeEvent::GpuReady); }
    }

    fn prepare_render(&mut self, _drawable: (), _info: &mut StepInfo) -> RenderPrep<Option<Vec<[u32; 4]>>> {
        let has_comp = self.host.app.has_compositor();
        let Some(l) = self.host.win.as_mut() else { return RenderPrep::Abort };
        let (width, height) = (l.config.width, l.config.height);
        let rt = self.host.app.rt_mut();
        let first_frame_ready = l.first_frame.ready();
        let handing_over = matches!(l.native.mode, SurfaceMode::HandingOver { .. });
        let gpu_failed = matches!(l.native.mode, SurfaceMode::Cpu { job: GpuJob::Failed, .. });
        let (SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. }) = &mut l.native.mode else { return RenderPrep::Abort };
        if rt.text.atlas.has_pending_fills() {
            let _atlas = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::GlyphAtlas);
            cpu.painter.fill_masks(&mut rt.text.atlas);
        } else {
            cpu.painter.fill_masks(&mut rt.text.atlas);
        }
        crate::marks::mark_once(&FIRST_MASKS, "frame.first.masks");
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (width, height), rt.clear_color())
            .srgb_blend(rt.srgb_blend())
            .fade_stops(rt.fade_stops())
            .native_surfaces(!rt.surfaces.is_empty())
            .compositor(has_comp)
            .font_smoothing(rt.font_smoothing());
        let Cpu { buffer, painter, .. } = &mut *cpu;
        let Some(dib) = ready(buffer, painter, (width, height)) else {
            if exceeds_dib_limit((width, height)) {
                cpu.last_frame = CpuLastFrame::Held;
                if handing_over {
                    if let SurfaceMode::HandingOver { paused, since, .. } = &mut l.native.mode
                        && *paused
                    {
                        (*paused, *since) = (false, crate::time::now());
                    }
                    return RenderPrep::Ready(None);
                }
                if !gpu_failed {
                    if !cpu.needs_gpu_logged {
                        cpu.needs_gpu_logged = true;
                        crate::window::cpu_first::record_needs_gpu(
                            crate::render::cpu_boot::NeedsGpu::Target,
                            None,
                            !first_frame_ready,
                            true,
                        );
                    }
                    self.host.start_gpu_for_needs_gpu();
                }
                if self.host.win.as_ref().is_some_and(|w| matches!(w.native.mode, SurfaceMode::Cpu { job: GpuJob::Failed, .. })) {
                    static LOGGED: AtomicBool = AtomicBool::new(false);
                    if !LOGGED.swap(true, Ordering::Relaxed) {
                        eprintln!("rune: {width} x {height} window exceeds CPU DIB cap with no usable GPU");
                    }
                    return RenderPrep::Abort;
                }
                self.host.idle = false;
                if let Some(l) = self.host.win.as_mut() {
                    l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
                }
                return RenderPrep::Abort;
            }
            eprintln!("rune: no memory for a {width} x {height} frame buffer");
            l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
            return RenderPrep::Abort;
        };
        let stride = dib.stride();
        let paint_result = {
            let _encode = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Encode);
            painter.paint(&scene, &mut Target::with_stride(dib.bytes(), width, height, stride))
        };
        match paint_result {
            Ok(painted) => {
                if !handing_over {
                    painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
                }
                let captures = rt.take_frame_captures();
                if !captures.is_empty() {
                    crate::frame::capture::capture_cpu_buffer(
                        dib.bytes(),
                        (width, height),
                        stride,
                        rt.env.scale,
                        captures,
                        &mut |id, res| self.host.frame_capture.send(id, res),
                    );
                }
                cpu.last_frame = CpuLastFrame::Exact;
                crate::marks::mark_once(&FIRST_PAINT, "frame.first.painted");
                RenderPrep::Ready(Some(painted.rects))
            }
            Err(why) => {
                let cause_idx = scene.needs_gpu_cause().and_then(|(_, idx)| idx);
                let action = needs_gpu_frame_action(first_frame_ready, handing_over, why);
                // Mid-session degradable NeedsGpu frames paint live without their GPU-only
                // modifier while the GPU builds off the UI thread, avoiding a full-window freeze.
                // Frame 1 stays cloaked; non-degradable features and any NeedsGpu frame during
                // SurfaceMode::HandingOver keep the previous CPU frame until the GPU commits.
                let degraded_rects = if action == NeedsGpuFrameAction::PaintDegraded {
                    let degraded_scene = scene.degraded(true);
                    let Cpu { buffer, painter, last_frame, .. } = &mut *cpu;
                    match buffer {
                        Buffer::Ready(dib) => {
                            let stride = dib.stride();
                            match painter.paint(&degraded_scene, &mut Target::with_stride(dib.bytes(), width, height, stride)) {
                                Ok(painted) => {
                                    if !handing_over {
                                        painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
                                    }
                                    *last_frame = CpuLastFrame::Degraded;
                                    let captures = rt.take_frame_captures();
                                    if !captures.is_empty() {
                                        crate::frame::capture::capture_cpu_buffer(
                                            dib.bytes(),
                                            (width, height),
                                            stride,
                                            rt.env.scale,
                                            captures,
                                            &mut |id, res| self.host.frame_capture.send(id, res),
                                        );
                                    }
                                    crate::marks::mark("cpu_first.degraded_paint");
                                    Some(painted.rects)
                                }
                                Err(_non_degradable) => None,
                            }
                        }
                        Buffer::Touching(..) | Buffer::Missing => None,
                    }
                } else {
                    None
                };
                if degraded_rects.is_none() {
                    cpu.last_frame = CpuLastFrame::Held;
                }
                if !handing_over {
                    if !cpu.needs_gpu_logged {
                        cpu.needs_gpu_logged = true;
                        let element = rt.needs_gpu_element_label(why, cause_idx);
                        crate::window::cpu_first::record_needs_gpu(
                            why,
                            element.as_deref(),
                            !first_frame_ready,
                            true,
                        );
                    }
                    self.host.start_gpu_for_needs_gpu();
                }
                if let Some(rects) = degraded_rects {
                    return RenderPrep::Ready(Some(rects));
                }
                if !handing_over {
                    self.host.idle = false;
                    if let Some(l) = self.host.win.as_mut() { l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME)); }
                    return RenderPrep::Abort;
                }
                // The CPU held its previous frame for this handover turn, so do not leave
                // handover paused waiting for CPU input draws: let gpu_draws_same_frame run now.
                if let Some(l) = self.host.win.as_mut()
                    && let SurfaceMode::HandingOver { paused, since, .. } = &mut l.native.mode
                    && *paused
                {
                    (*paused, *since) = (false, crate::time::now());
                }
                RenderPrep::Ready(None)
            }
        }
    }

    fn render(&mut self, prepared: &mut Option<Vec<[u32; 4]>>, _info: &StepInfo) -> bool {
        let Some(rects) = prepared.as_deref() else { return false };
        let Some(l) = self.host.win.as_mut() else { return false };
        let (width, height) = (l.config.width, l.config.height);
        let (SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. }) = &mut l.native.mode else { return false };
        let _present = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Present);
        if let Buffer::Ready(dib) = &cpu.buffer {
            cpu.shown = match std::mem::replace(&mut cpu.shown, Shown::Nothing) {
                Shown::Copied(size) => {
                    let blit = if size == (width, height) && !self.owed { Blit::Bounds(rects) } else { Blit::All };
                    if let Some(hwnd) = crate::platform::win32::hwnd(&l.window) { dib.present(hwnd, (width, height), blit); }
                    Shown::Copied((width, height))
                }
                Shown::Waiting | Shown::Nothing => Shown::Waiting,
            };
        }
        if let Some(hwnd) = crate::platform::win32::hwnd(&l.window) {
            let (nv_draws, _) = crate::native_view::present_draws(self.host.app.rt());
            l.native.native_views.sync(hwnd, nv_draws);
        }
        if let Some(focus) = cpu.show.take() {
            // The window shows with its first frame, before the frame's hooks run
            // (`App::on_frame_drawn`). GDI draws nothing into a hidden window, and DWM
            // composes a window that just showed with whatever its surface holds (white):
            // it shows cloaked, takes the frame, then comes on screen, activating as the
            // cloak lifts.
            if !l.native.cloak.held() {
                l.native.cloak.hold(&l.window, crate::time::now() + win::READY_FALLBACK, focus);
                crate::marks::mark("window.cloaked");
                l.window.set_visible(true);
                crate::platform::win32::apply_window_skip_taskbar(&l.window, &self.host.windows_window);
                crate::marks::mark("window.visible");
            }
            copy_first(cpu, &l.window, (width, height));
            l.native.cloak.lift(&l.window, self.host.native_handle.is_concealed());
            crate::marks::mark("window.shown");
        } else if l.window.is_visible() == Some(true) {
            // A frame after the show that came before the first copy.
            copy_first(cpu, &l.window, (width, height));
            if l.native.cloak.held() {
                let inner = l.window.inner_size();
                if crate::platform::win32::Cloak::size_matches((width, height), (inner.width, inner.height), crate::window::surface::max_surface_dim(None)) {
                    l.native.cloak.lift(&l.window, self.host.native_handle.is_concealed());
                }
            }
        }
        false
    }

    fn submit_and_present(&mut self, prepared: Option<Vec<[u32; 4]>>, info: &StepInfo) -> Instant {
        self.encoded = self.host.frame_reports.stamp();
        crate::window::frame_presented();
        if let Some(rects) = prepared.as_deref() {
            let rt = self.host.app.rt_mut();
            rt.record_presented_damage_u32(rects);
            let ids = rt.take_after_presented();
            self.host.record_window_presented(ids, Some(crate::frame::after_presented::WaitKind::NextTurn { ready: false }));
        }
        if prepared.is_some() && let Some(l) = self.host.win.as_mut() {
            crate::marks::mark_once(&FIRST_CPU, "frame.first.cpu");
            if !l.first_frame.ready() { l.first_frame.gpu_done(); }
            if self.host.app.rt().has_pending_subtree_captures() {
                let rt = self.host.app.rt_mut();
                let requests = rt.take_subtree_captures();
                if let SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. } = &mut l.native.mode {
                    for (id, key) in requests {
                        let res = cpu.painter.capture_subtree_core(rt, &key);
                        rt.resolve_subtree_capture(id, res);
                    }
                } else {
                    for (id, key) in requests {
                        let res = rt.capture_subtree_pixels_core(&key);
                        rt.resolve_subtree_capture(id, res);
                    }
                }
                l.request_redraw();
            }
        }
        self.host.gpu_draws_same_frame();
        // The input the hand-over paused for is drawn: the next frame at rest hands over.
        if let Some(l) = self.host.win.as_mut()
            && let SurfaceMode::HandingOver { paused, since, .. } = &mut l.native.mode
            && *paused && !info.animating && !self.host.app.rt().has_pending_input()
        {
            (*paused, *since) = (false, crate::time::now());
        }
        crate::time::now()
    }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (Some(&mut self.host.clock), self.host.app.rt_mut())
    }

    fn settle(&mut self, submitted: Instant, info: &StepInfo) {
        let now = self.now.unwrap_or(submitted);
        self.host.meter.presented();
        if !self.hidden { self.host.note_desktop_frame_presented(now, submitted); }
        crate::haptics::flush_live(self.host.app.rt_mut(), false);
        self.frame_scope.end();
        self.host.frame_reports.set_cache_counts(self.host.app.rt().cache_counts());
        self.host.frame_reports.drawn_with_present(self.encoded, self.encoded, None, now, info.update_ms, false);
        self.host.app.inspect_frame();
        let window_moving = self.host.window_motion_moving();
        let Some(l) = self.host.win.as_mut() else { return };
        let next_tick = l.next_tick(now).filter(|_| !self.hidden);
        let async_pending = self.host.gpu.as_ref().is_some_and(|(_, r)| r.async_pipelines_pending());
        self.host.idle = Presented::settle_core(
            &mut l.presented,
            self.host.app.rt(),
            &l.config,
            info.animating || window_moving,
            next_tick,
            !self.hidden && !async_pending,
            false,
        );
        // Motion's next frame comes at the display's next refresh: a CPU frame presents at once,
        // so nothing else paces it.
        if !self.hidden && !self.host.idle {
            l.backoff_step(BackoffEvent::At(crate::platform::win32::next_vblank(crate::time::now())));
            self.host.meter.set_pacing(l.pacing_state(true));
        } else {
            l.stop_pacing();
            self.host.meter.set_pacing(l.pacing_state(false));
        }
        if !self.hidden && !self.resizing {
            self.host.latch_post_frame_requests(now);
        }
    }
}

static FIRST_CPU: AtomicBool = AtomicBool::new(false);
static FIRST_LAYOUT: AtomicBool = AtomicBool::new(false);
static FIRST_MASKS: AtomicBool = AtomicBool::new(false);
static FIRST_PAINT: AtomicBool = AtomicBool::new(false);
