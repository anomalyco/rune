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

use super::covered_draw::CoveredDrawEvent;
use super::handover::{CpuLastFrame, GpuJob, NeedsGpuFrameAction, SurfaceMode, needs_gpu_frame_action, warm_instances};
use crate::frame::host_step::{Gate, RenderPrep, StepInfo};
use crate::platform::win32::dib::{Blit, Dib, Prefault, cpu_dib_capacity, exceeds_dib_limit};
use crate::render::cpu_boot::{CpuPainter, NeedsGpu};
use crate::time::Instant;
use crate::window::{DriverBridge, WakeEvent};
use crate::window::chrome;
use crate::window::cpu_first::frame_host::{
    CpuFrameBackend, CpuFrameState, CpuPaintOpts, CpuPaintOutcome, CpuWinInit, fill_cpu_masks,
    install_cpu_win, log_needs_gpu, paint_cpu_buffer, run_cpu_frame, sync_cpu_win_after_create,
};
use crate::window::host::Host;
use crate::window::surface::{BackoffEvent, Native, TIMER_FRAME, Win, drawable_size, max_surface_dim, native, win};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shown {
    /// Nothing painted yet.
    Nothing,
    /// The first frame is painted; the window gets all of it when it shows.
    Waiting,
    /// The last frame copied was `size` big.
    Copied((u32, u32)),
    /// A full-window `copy_last` of `size` failed while handing over; the scheduled retry (even
    /// when `owed` is now `false`) or next normal render must present the whole buffer (`Blit::All`).
    PendingFull((u32, u32)),
}

/// Outcome of attempting to copy the first painted CPU frame into a visible window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FirstCopy {
    /// `cpu.shown` was not [`Shown::Waiting`] (already copied, or `render` just failed).
    Skipped,
    /// Full-window first copy succeeded and advanced to [`Shown::Copied`].
    Copied,
    /// `cpu.shown` was [`Shown::Waiting`] and presenting the first frame failed.
    Failed,
}

impl Shown {
    /// Advances `self` after `render` attempts to present a painted frame of `size`.
    ///
    /// Returns `(next, present_failed)`. When `self` is [`Shown::Copied`], calls `present` with
    /// `Blit::Rects` (or `Blit::All` on size change or an OS-owed repaint) and transitions to
    /// [`Shown::Copied`] only when `present` returns `true`. A failed present drops back to
    /// [`Shown::Nothing`] (uncopied) with `present_failed = true` rather than [`Shown::Waiting`]
    /// so `copy_first` does not issue a second `BitBlt` in the same frame; the retry redraw then
    /// promotes `Nothing -> Waiting` and retries a full `Blit::All` copy.
    fn advance_render<'a>(
        self,
        size: (u32, u32),
        owed: bool,
        rects: &'a [[u32; 4]],
        present: impl FnOnce(Blit<'a>) -> bool,
    ) -> (Self, bool) {
        match self {
            Self::Copied(prev) => {
                let blit = if prev == size && !owed { Blit::Rects(rects) } else { Blit::All };
                if present(blit) { (Self::Copied(size), false) } else { (Self::Nothing, true) }
            }
            Self::PendingFull(_) => {
                if present(Blit::All) { (Self::Copied(size), false) } else { (Self::Nothing, true) }
            }
            Self::Waiting | Self::Nothing => (Self::Waiting, false),
        }
    }

    /// Advances `self` after `copy_first` attempts a full-window present of `size`.
    ///
    /// Transitions `Waiting -> Copied(size)` with [`FirstCopy::Copied`] only when `present`
    /// returns `true`; a failed present keeps [`Shown::Waiting`] (uncopied) and returns
    /// [`FirstCopy::Failed`] so the caller holds any reveal cloak and schedules a retry redraw.
    /// Non-waiting states return [`FirstCopy::Skipped`] without calling `present`.
    fn advance_first(self, size: (u32, u32), present: impl FnOnce() -> bool) -> (Self, FirstCopy) {
        if !matches!(self, Self::Waiting) {
            return (self, FirstCopy::Skipped);
        }
        if present() { (Self::Copied(size), FirstCopy::Copied) } else { (self, FirstCopy::Failed) }
    }

    /// Advances `self` after `copy_last` attempts a full-window present while handing over.
    ///
    /// Presents when `owed` is `true` for [`Shown::Copied`], or unconditionally for
    /// [`Shown::PendingFull`] so a scheduled retry invokes `present` again even after the OS clears
    /// its update region. A failed present preserves [`Shown::PendingFull`] with
    /// `present_failed = true`; non-copied states (or `Copied` when `!owed`) skip without calling
    /// `present`.
    fn advance_last(self, owed: bool, present: impl FnOnce((u32, u32)) -> bool) -> (Self, bool) {
        let size = match (self, owed) {
            (Self::PendingFull(size), _) | (Self::Copied(size), true) => size,
            (Self::Copied(_), false) | (Self::Waiting | Self::Nothing, _) => return (self, false),
        };
        if present(size) { (Self::Copied(size), false) } else { (Self::PendingFull(size), true) }
    }
}

/// Whether the initial show path may lift the reveal cloak (`copy_first` must have succeeded).
const fn should_lift_show_cloak(first: FirstCopy) -> bool {
    matches!(first, FirstCopy::Copied)
}

/// Whether a visible window with a held cloak may lift it (the current frame must be copied).
const fn should_lift_held_cloak(shown: Shown) -> bool {
    matches!(shown, Shown::Copied(_))
}

/// Computes `(animating, rests)` for [`CpuFrameBackend::settle_flags`].
///
/// A failed present forces `animating = true` and `rests = false` so `Presented::settle_core`
/// leaves the window non-idle and invalidates `Presented`, letting `after_settle` arm a
/// next-vblank retry redraw instead of resting with stale pixels.
const fn settle_flags_for(moving: bool, rests: bool, present_failed: bool) -> (bool, bool) {
    (moving || present_failed, rests && !present_failed)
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
        Buffer::Ready(dib) => grown(dib.size(), painter),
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

/// The last frame copied to the window, whole, again (`draw_cpu`). Runs when `owed` is `true` for
/// [`Shown::Copied`], or unconditionally while a retry is pending ([`Shown::PendingFull`]).
/// Returns `true` when `Dib::present` failed and the caller must schedule a retry redraw.
fn copy_last(cpu: &mut Cpu, window: &Window, owed: bool) -> bool {
    let Buffer::Ready(dib) = &cpu.buffer else { return false };
    let (next, failed) = cpu.shown.advance_last(owed, |size| {
        crate::platform::win32::hwnd(window).is_some_and(|hwnd| dib.present(hwnd, size, Blit::All))
    });
    cpu.shown = next;
    failed
}

/// The first frame, painted while the window was hidden, into the window that now shows, whole
/// (nothing composes the window before its cloak lifts).
fn copy_first(cpu: &mut Cpu, window: &Window, size: (u32, u32)) -> FirstCopy {
    if !matches!(cpu.shown, Shown::Waiting) { return FirstCopy::Skipped; }
    let Buffer::Ready(dib) = &cpu.buffer else { return FirstCopy::Failed };
    let (next, outcome) = cpu.shown.advance_first(size, || {
        crate::platform::win32::hwnd(window).is_some_and(|hwnd| dib.present(hwnd, size, Blit::All))
    });
    cpu.shown = next;
    if outcome == FirstCopy::Copied { crate::marks::mark("frame.first.copied"); }
    outcome
}

/// Schedules a retry redraw after a `Dib::present` failure on an early-return path (`copy_last`).
fn schedule_present_retry(host: &mut Host) {
    host.idle = false;
    if let Some(l) = host.win.as_mut() {
        l.presented = None;
        l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
    }
}

fn unpause_handover(win: Option<&mut Win>) {
    if let Some(l) = win
        && let SurfaceMode::HandingOver { paused, since, .. } = &mut l.native.mode
        && *paused
    {
        (*paused, *since) = (false, crate::time::now());
    }
}

/// Startup spans: the first frame both renderers draw, on the GPU's side.
const HANDOVER_FRAME: (&str, &str) = (
    "startup.gpu.handover_frame.begin",
    "startup.gpu.handover_frame.end",
);
/// Startup spans: a `NeedsGpu` frame starting or escalating the GPU.
const URGENT_START: (&str, &str) = (
    "startup.gpu.urgent_start.begin",
    "startup.gpu.urgent_start.end",
);

/// Whether the hand-over still waits for its first frame both renderers draw.
fn handover_frame_owed(win: Option<&Win>) -> bool {
    win.is_some_and(|l| {
        matches!(
            l.native.mode,
            SurfaceMode::HandingOver {
                paused: false,
                done: None,
                ..
            }
        )
    })
}

/// Whether the hand-over's frame both renderers draw is presented, waiting for the GPU.
fn handover_frame_drawn(win: Option<&Win>) -> bool {
    win.is_some_and(|l| {
        matches!(
            l.native.mode,
            SurfaceMode::HandingOver { done: Some(_), .. }
        )
    })
}

fn log_and_start_gpu(host: &mut Host, why: NeedsGpu, cause_idx: Option<usize>, first_frame_ready: bool) {
    if let Some(l) = host.win.as_mut()
        && let SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. } = &mut l.native.mode
        && !cpu.needs_gpu_logged
    {
        cpu.needs_gpu_logged = true;
        log_needs_gpu(host.app.rt(), why, cause_idx, !first_frame_ready, true);
    }
    let begin = crate::marks::span_start();
    host.start_gpu_for_needs_gpu();
    if begin.is_some() {
        crate::marks::span_end(begin, URGENT_START);
        crate::marks::span_note("startup.gpu.urgent_start", host.gpu_job_outcome());
    }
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
        let scale = window.scale_factor() as f32;
        self.app.rt_mut().set_transparent(false);
        let native = {
            let mode = SurfaceMode::Cpu {
                cpu: Cpu { buffer, painter, shown: Shown::Nothing, show: Some(focus), last_frame: CpuLastFrame::None, needs_gpu_logged: false },
                job: GpuJob::Waiting { tries: 0, retry_at: None },
            };
            let aspect_ratio = self.aspect_ratio.and_then(|r| crate::platform::win32::AspectRatio::install(&window, r));
            let native_views = {
                let nv = crate::native_view::windows::NativeViews::default();
                let handle = self.native_handle.clone();
                nv.set_wake(std::rc::Rc::new(move || handle.send(WakeEvent::App)));
                nv
            };
            let slot = {
                let handle = self.native_handle.clone();
                super::slot::Slot::with_wake(Arc::new(move |ticket| {
                    handle.send(move |slot| WakeEvent::FrameSlot(slot, ticket));
                }))
            };
            Native { cloak, frame, aspect_ratio, slot, mode, a11y_start, native_views, ..Default::default() }
        };
        let init = CpuWinInit {
            size, scale, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
            has_alpha: false, visible: true, settle_reveal: self.shown && !built, launcher: false,
        };
        install_cpu_win(self, window, a11y, native, init);
        self.sync_keep_awake();
        self.sync_window_opacity_on_create();
        self.apply_placement(event_loop);
        if !self.announce_created(false) { return Ok(()); }
        sync_cpu_win_after_create(self, false);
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
        run_cpu_frame(self, resizing, Win32CpuFrame::default());
    }
}

#[derive(Default)]
struct Win32CpuFrame {
    present_failed: bool,
}

impl CpuFrameBackend for Win32CpuFrame {
    fn gate(&mut self, host: &mut Host, state: &mut CpuFrameState) -> Gate {
        // The system threw away what the window showed (it was covered whole, then came back) and
        // asks for it again: the window is in sight, whatever the occlusion tracker said last, so
        // this frame is drawn and copied whole. Skipped, the system would count it painted, and the
        // window would show what's behind it until something changed.
        let owed = host.win.as_ref().is_some_and(|w| crate::platform::win32::repaint_owed(&w.window));
        // Handing over: input that comes gives way to nothing. The CPU draws it now and the
        // hand-over waits for a frame at rest; otherwise, with the GPU's frame not finished yet,
        // nothing new until it is (a repaint the system asks for meanwhile gets the last frame).
        let mut copy_last_failed = false;
        if let Some(w) = host.win.as_mut() && let SurfaceMode::HandingOver { cpu, done, paused, since, readback, .. } = &mut w.native.mode {
            if host.app.rt().has_pending_input() {
                if !*paused { crate::marks::mark("gpu.window.paused"); }
                (*done, *readback, *paused, *since) = (None, None, true, crate::time::now());
            } else if done.is_some() {
                copy_last_failed = copy_last(cpu, &w.window, owed);
                if !copy_last_failed { return Gate::Skip; }
            }
        }
        if copy_last_failed {
            schedule_present_retry(host);
            return Gate::Skip;
        }
        let launcher = host.launcher();
        let Some(l) = host.win.as_ref() else { return Gate::Skip };
        let hidden = launcher && !host.life.shown();
        // The frame both renderers draw to hand over draws in sight or not: covered, the window
        // would stay on the CPU until it showed again.
        let handing = matches!(l.native.mode, SurfaceMode::HandingOver { done: None, .. });
        // A covered window's owed frame (`CoveredDraw`) draws, settled.
        let cover_owed = !l.minimized() && l.covered_draw.drawing();
        let covered = !owed && !handing && !cover_owed && ((!launcher && !host.life.uncovered()) || l.minimized());
        if covered { return state.skip_covered(host); }
        if cover_owed {
            host.app.rt_mut().settle_reveal();
            if let Some(w) = host.win.as_mut() { w.covered_draw = w.covered_draw.step(CoveredDrawEvent::Drawn); }
        }
        let Some(l) = host.win.as_ref() else { return Gate::Skip };
        if !owed && !handing && !state.resizing && l.backing_off(crate::time::now()) { return Gate::Skip; }
        let Some(l) = host.win.as_mut() else { return Gate::Skip };
        l.timer_frame.drawn();
        let meter_paced = l.paced_for_stats();
        state.finish_gate(host, hidden, owed, meter_paced)
    }

    fn advance_runtime(&mut self, host: &mut Host, state: &CpuFrameState, now: Instant) -> (bool, f64) {
        if state.hidden {
            if host.win.as_ref().is_some_and(|l| l.first_frame.settles()) {
                host.app.rt_mut().settle_reveal();
            }
            host.clock.hold(now);
            let animating = host.app.frame(0.0);
            if let Some(l) = host.win.as_mut() { l.hidden_pace.rendered(now); }
            (animating, 0.0)
        } else {
            host.app.clock_advance(&mut host.clock, now, false)
        }
    }

    fn after_sync_platform(&mut self, host: &mut Host, info: &StepInfo) {
        let Some(l) = host.win.as_mut() else { return };
        let rt = host.app.rt_mut();
        let mut quiet_now = false;
        if let SurfaceMode::Cpu { job: GpuJob::Building { latest, animating: moving, ready, .. }, .. } = &mut l.native.mode {
            let next = warm_instances(&rt.instances);
            let prev = std::mem::replace(&mut *latest.lock().unwrap_or_else(|e| e.into_inner()), next);
            drop(prev);
            *moving = info.animating;
            // The GPU waited for this: a frame at rest, which the hand-over frame draws again.
            quiet_now = !info.animating && ready.is_some();
        }
        if quiet_now { host.native_handle.send(WakeEvent::GpuReady); }
    }

    fn prepare_render(&mut self, host: &mut Host, _state: &mut CpuFrameState) -> RenderPrep<Option<Vec<[u32; 4]>>> {
        let has_comp = host.app.has_compositor();
        let Some(l) = host.win.as_mut() else { return RenderPrep::Abort };
        let (width, height) = (l.config.width, l.config.height);
        let rt = host.app.rt_mut();
        let first_frame_ready = l.first_frame.ready();
        let handing_over = matches!(l.native.mode, SurfaceMode::HandingOver { .. });
        let gpu_failed = matches!(l.native.mode, SurfaceMode::Cpu { job: GpuJob::Failed, .. });
        let (SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. }) = &mut l.native.mode else { return RenderPrep::Abort };
        fill_cpu_masks(&mut cpu.painter, rt);
        let Cpu { buffer, painter, .. } = &mut *cpu;
        let Some(dib) = ready(buffer, painter, (width, height)) else {
            if exceeds_dib_limit((width, height)) {
                cpu.last_frame = CpuLastFrame::Held;
                if handing_over {
                    unpause_handover(host.win.as_mut());
                    return RenderPrep::Ready(None);
                }
                if !gpu_failed { log_and_start_gpu(host, NeedsGpu::Target, None, first_frame_ready); }
                if host.win.as_ref().is_some_and(|w| matches!(w.native.mode, SurfaceMode::Cpu { job: GpuJob::Failed, .. })) {
                    static LOGGED: AtomicBool = AtomicBool::new(false);
                    if !LOGGED.swap(true, Ordering::Relaxed) {
                        eprintln!("rune: {width} x {height} window exceeds CPU DIB cap with no usable GPU");
                    }
                    return RenderPrep::Abort;
                }
                host.idle = false;
                if let Some(l) = host.win.as_mut() { l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME)); }
                return RenderPrep::Abort;
            }
            eprintln!("rune: no memory for a {width} x {height} frame buffer");
            l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
            return RenderPrep::Abort;
        };
        let stride = dib.stride();
        let opts = CpuPaintOpts { size: (width, height), has_comp, sync_resident_caches: !handing_over, report_degraded_blocker: false };
        // Mid-session degradable NeedsGpu frames paint live without their GPU-only modifier while
        // the GPU builds off the UI thread, avoiding a full-window freeze. Frame 1 stays cloaked;
        // non-degradable features and any NeedsGpu frame during SurfaceMode::HandingOver keep the
        // previous CPU frame until the GPU commits.
        match paint_cpu_buffer(
            painter, rt, &host.frame_capture, (dib.bytes(), stride), opts,
            |why| needs_gpu_frame_action(first_frame_ready, handing_over, why) == NeedsGpuFrameAction::PaintDegraded,
            |_, _, _| {},
        ) {
            CpuPaintOutcome::Exact(rects) => {
                cpu.last_frame = CpuLastFrame::Exact;
                RenderPrep::Ready(Some(rects))
            }
            CpuPaintOutcome::Degraded { rects, why, cause_idx } => {
                cpu.last_frame = CpuLastFrame::Degraded;
                crate::marks::mark("cpu_first.degraded_paint");
                if !handing_over { log_and_start_gpu(host, why, cause_idx, first_frame_ready); }
                RenderPrep::Ready(Some(rects))
            }
            CpuPaintOutcome::NeedsGpu { why, cause_idx } => {
                cpu.last_frame = CpuLastFrame::Held;
                if !handing_over {
                    log_and_start_gpu(host, why, cause_idx, first_frame_ready);
                    host.idle = false;
                    if let Some(l) = host.win.as_mut() { l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME)); }
                    return RenderPrep::Abort;
                }
                // The CPU held its previous frame for this handover turn, so do not leave
                // handover paused waiting for CPU input draws: let gpu_draws_same_frame run now.
                unpause_handover(host.win.as_mut());
                RenderPrep::Ready(None)
            }
        }
    }

    fn render(&mut self, host: &mut Host, state: &mut CpuFrameState, prepared: &mut Option<Vec<[u32; 4]>>) -> bool {
        let Some(rects) = prepared.as_deref() else { return false };
        let Some(l) = host.win.as_mut() else { return false };
        let (width, height) = (l.config.width, l.config.height);
        let (SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. }) = &mut l.native.mode else { return false };
        let _present = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Present);
        let mut present_failed = false;
        if let Buffer::Ready(dib) = &cpu.buffer {
            let (next, failed) = cpu.shown.advance_render((width, height), state.owed, rects, |blit| {
                crate::platform::win32::hwnd(&l.window).is_some_and(|hwnd| dib.present(hwnd, (width, height), blit))
            });
            cpu.shown = next;
            present_failed |= failed;
        }
        if let Some(hwnd) = crate::platform::win32::hwnd(&l.window) {
            let (nv_draws, _) = crate::native_view::present_draws(host.app.rt());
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
                crate::platform::win32::apply_window_skip_taskbar(&l.window, &host.windows_window);
                crate::marks::mark("window.visible");
            }
            if should_lift_show_cloak(copy_first(cpu, &l.window, (width, height))) {
                l.native.cloak.lift(&l.window, host.native_handle.is_concealed());
                crate::marks::mark("window.shown");
            } else {
                present_failed = true;
            }
        } else if l.window.is_visible() == Some(true) {
            // A frame after the show that came before the first copy.
            let first = copy_first(cpu, &l.window, (width, height));
            present_failed |= first == FirstCopy::Failed;
            if l.native.cloak.held() && should_lift_held_cloak(cpu.shown) {
                let inner = l.window.inner_size();
                if crate::platform::win32::Cloak::size_matches((width, height), (inner.width, inner.height), max_surface_dim(None)) {
                    l.native.cloak.lift(&l.window, host.native_handle.is_concealed());
                    if first == FirstCopy::Copied {
                        crate::marks::mark("window.shown");
                    }
                }
            }
        }
        self.present_failed = present_failed;
        false
    }

    fn painter_of(win: &mut Win) -> Option<&mut CpuPainter> {
        match &mut win.native.mode {
            SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. } => Some(&mut cpu.painter),
            SurfaceMode::Gpu | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => None,
        }
    }

    fn after_submit(&mut self, host: &mut Host, info: &StepInfo) {
        // Startup spans: the first frame both renderers draw, timed on the GPU's side
        // (`startup.gpu.handover_frame`): drawn, submitted and presented, before the commit.
        let owed = crate::marks::spans_on() && handover_frame_owed(host.win.as_ref());
        let begin = owed.then(crate::time::now);
        host.gpu_draws_same_frame();
        if begin.is_some() && handover_frame_drawn(host.win.as_ref()) {
            crate::marks::span_end(begin, HANDOVER_FRAME);
        }
        // The input the hand-over paused for is drawn: the next frame at rest hands over.
        if !info.animating && !host.app.rt().has_pending_input() { unpause_handover(host.win.as_mut()); }
    }

    fn settle_flags(&self, host: &Host, state: &CpuFrameState, info: &StepInfo) -> (bool, bool) {
        let async_pending = host.gpu.as_ref().is_some_and(|(_, r)| r.async_pipelines_pending());
        settle_flags_for(
            info.animating || host.window_motion_moving(),
            !state.hidden && !async_pending,
            self.present_failed,
        )
    }

    fn after_settle(&mut self, host: &mut Host, state: &CpuFrameState, _now: Instant) {
        let Some(l) = host.win.as_mut() else { return };
        // Motion's next frame comes at the display's next refresh: a CPU frame presents at once,
        // so nothing else paces it.
        if !state.hidden && !host.idle {
            l.backoff_step(BackoffEvent::At(crate::platform::win32::next_vblank(crate::time::now())));
            host.meter.set_pacing(l.pacing_state(true));
        } else {
            l.stop_pacing();
            host.meter.set_pacing(l.pacing_state(false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BackoffEvent, Blit, FirstCopy, Shown, TIMER_FRAME, settle_flags_for,
        should_lift_held_cloak, should_lift_show_cloak,
    };
    use crate::window::surface::Backoff;

    #[test]
    fn failed_present_leaves_shown_uncopied_and_retries_full_copy_next_frame() {
        let rects = [[0, 0, 16, 16]];

        // Successful steady-state present advances to Copied using Blit::Rects with no retry.
        let mut saw_rects = false;
        let (shown, failed) = Shown::Copied((64, 48)).advance_render((64, 48), false, &rects, |blit| {
            saw_rects = matches!(blit, Blit::Rects(r) if r == rects.as_slice());
            true
        });
        assert!(saw_rects);
        assert!(!failed);
        assert_eq!(shown, Shown::Copied((64, 48)));

        // Failed present must not transition to Copied; it drops to Nothing (uncopied) and flags
        // retry so copy_first does not issue a second BitBlt in the same frame.
        let (failed_shown, present_failed) =
            Shown::Copied((64, 48)).advance_render((64, 48), false, &rects, |_| false);
        assert!(present_failed);
        assert_eq!(failed_shown, Shown::Nothing);

        // copy_first in the same frame is a no-op on Shown::Nothing (single-BitBlt invariant).
        let mut same_frame_called = false;
        let (after_same_frame, outcome) = failed_shown.advance_first((64, 48), || {
            same_frame_called = true;
            true
        });
        assert!(!same_frame_called);
        assert_eq!(outcome, FirstCopy::Skipped);
        assert_eq!(after_same_frame, Shown::Nothing);

        // Next frame promotes Nothing -> Waiting without blitting in advance_render, then
        // copy_first retries Blit::All; if that fails it stays Waiting and flags retry, and once
        // it succeeds it transitions to Copied.
        let mut next_render_called = false;
        let (waiting, waiting_failed) = after_same_frame.advance_render((64, 48), false, &rects, |_| {
            next_render_called = true;
            true
        });
        assert!(!next_render_called);
        assert!(!waiting_failed);
        assert_eq!(waiting, Shown::Waiting);

        let (still_waiting, first_fail) = waiting.advance_first((64, 48), || false);
        assert_eq!(first_fail, FirstCopy::Failed);
        assert_eq!(still_waiting, Shown::Waiting);

        let (recovered, first_ok) = still_waiting.advance_first((64, 48), || true);
        assert_eq!(first_ok, FirstCopy::Copied);
        assert_eq!(recovered, Shown::Copied((64, 48)));

        // Size change or OS-owed repaint uses Blit::All and also flags retry on failure.
        let mut saw_all = false;
        let (resized_fail, resized_present_failed) =
            Shown::Copied((64, 48)).advance_render((80, 48), false, &rects, |blit| {
                saw_all = matches!(blit, Blit::All);
                false
            });
        assert!(saw_all);
        assert!(resized_present_failed);
        assert_eq!(resized_fail, Shown::Nothing);

        // If normal rendering resumes while a full copy is pending, advance_render uses Blit::All.
        let mut saw_pending_all = false;
        let (resumed, resumed_failed) =
            Shown::PendingFull((64, 48)).advance_render((64, 48), false, &rects, |blit| {
                saw_pending_all = matches!(blit, Blit::All);
                true
            });
        assert!(saw_pending_all);
        assert!(!resumed_failed);
        assert_eq!(resumed, Shown::Copied((64, 48)));
    }

    #[test]
    fn failed_copy_last_retries_full_present_while_handover_pending() {
        // Non-owed handover tick on Copied skips without calling present.
        let mut idle_called = false;
        let (unchanged, idle_failed) = Shown::Copied((64, 48)).advance_last(false, |_| {
            idle_called = true;
            true
        });
        assert!(!idle_called);
        assert!(!idle_failed);
        assert_eq!(unchanged, Shown::Copied((64, 48)));

        // Owed handover tick that succeeds stays Copied without retry.
        let (last_ok, last_ok_failed) = Shown::Copied((64, 48)).advance_last(true, |size| {
            assert_eq!(size, (64, 48));
            true
        });
        assert!(!last_ok_failed);
        assert_eq!(last_ok, Shown::Copied((64, 48)));

        // Failed copy_last preserves PendingFull (not Nothing) and flags retry so the scheduled
        // retry while handover is still pending actually invokes present again even when !owed.
        let (pending, first_failed) = Shown::Copied((64, 48)).advance_last(true, |_| false);
        assert!(first_failed);
        assert_eq!(pending, Shown::PendingFull((64, 48)));
        assert!(!should_lift_held_cloak(pending));

        let mut retry_calls = 0usize;
        let (still_pending, retry_failed) = pending.advance_last(false, |size| {
            retry_calls += 1;
            assert_eq!(size, (64, 48));
            false
        });
        assert_eq!(retry_calls, 1);
        assert!(retry_failed);
        assert_eq!(still_pending, Shown::PendingFull((64, 48)));

        let (recovered, recover_failed) = still_pending.advance_last(false, |size| {
            retry_calls += 1;
            assert_eq!(size, (64, 48));
            true
        });
        assert_eq!(retry_calls, 2);
        assert!(!recover_failed);
        assert_eq!(recovered, Shown::Copied((64, 48)));

        // Once recovered, non-owed handover ticks and non-copied states skip without calling present.
        let mut skip_called = false;
        for (state, owed) in [
            (recovered, false),
            (Shown::Nothing, true),
            (Shown::Waiting, true),
        ] {
            let (next, failed) = state.advance_last(owed, |_| {
                skip_called = true;
                false
            });
            assert!(!skip_called);
            assert!(!failed);
            assert_eq!(next, state);
        }
    }

    #[test]
    fn failed_present_schedules_retry_and_holds_reveal_cloak() {
        // An idle visible window settles idle when present succeeds, but a failed present forces
        // moving=true and rests=false so settle invalidates Presented and after_settle arms a
        // retry redraw deadline instead of leaving stale pixels on an idle window.
        assert_eq!(settle_flags_for(false, true, false), (false, true));
        assert_eq!(settle_flags_for(false, true, true), (true, false));

        // Arming the retry backoff deadline wakes the loop to request a redraw.
        let now = crate::time::now();
        let mut backoff = Backoff::default();
        assert_eq!(backoff.deadline(), None);
        drop(backoff.step(BackoffEvent::At(now + TIMER_FRAME)));
        assert_eq!(backoff.deadline(), Some(now + TIMER_FRAME));

        // Failed initial copy_first must keep the reveal cloak held until a retry copy succeeds.
        let (still_waiting, failed_first) = Shown::Waiting.advance_first((64, 48), || false);
        assert_eq!(failed_first, FirstCopy::Failed);
        assert!(!should_lift_show_cloak(failed_first));
        assert!(!should_lift_held_cloak(still_waiting));
        assert_eq!(settle_flags_for(false, true, failed_first == FirstCopy::Failed), (true, false));

        // A skipped first copy (e.g. after advance_render failed on the same frame) must also keep
        // any held cloak in place until a subsequent copy succeeds.
        assert!(!should_lift_show_cloak(FirstCopy::Skipped));
        assert!(!should_lift_held_cloak(Shown::Nothing));

        // Once the retry copy_first succeeds, the reveal cloak may lift and the idle window rests.
        let (copied, ok_first) = still_waiting.advance_first((64, 48), || true);
        assert_eq!(ok_first, FirstCopy::Copied);
        assert!(should_lift_show_cloak(ok_first));
        assert!(should_lift_held_cloak(copied));
        assert_eq!(settle_flags_for(false, true, ok_first == FirstCopy::Failed), (false, true));
    }
}