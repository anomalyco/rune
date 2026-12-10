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
use super::handover::{
    CpuGpuState, CpuLastFrame, GpuJob, NeedsGpuEscalation, NeedsGpuPaint, SurfaceMode,
    Win32NeedsGpuDecision, warm_instances, win32_needs_gpu_decision,
};
use crate::frame::host_step::{Gate, RenderPrep, StepInfo};
use crate::platform::win32::dib::{Blit, Dib, Prefault, PresentOutcome, cpu_dib_capacity, exceeds_dib_limit};
use crate::platform::win32::paint_wake::{
    BlitDecision, FullBlitReasons, acknowledge_os_expose, decide_cpu_blit,
};
use crate::render::cpu_boot::{CpuPainter, NeedsGpu};
use crate::time::Instant;
use crate::window::{DriverBridge, WakeEvent};
use crate::window::chrome;
use crate::window::cpu_first::NeedsGpuLogGate;
use crate::window::cpu_first::frame_host::{
    CpuFrameBackend, CpuFrameState, CpuPaintOpts, CpuPaintOutcome, CpuWinInit, PreparedFrame,
    fill_cpu_masks, initial_cpu_render_tier, install_cpu_win, log_needs_gpu, mark_first_paint,
    note_cpu_frame_rest, paint_cpu_buffer, run_cpu_frame, sync_cpu_win_after_create,
};
use crate::window::host::Host;
use crate::window::state::{Life, Rest, rest};
use crate::window::surface::{BackoffEvent, Native, TIMER_FRAME, Win, drawable_size, max_surface_dim, native, win};

/// The CPU renderer's side of a window: the buffer it paints in place and the painter that
/// knows what the buffer last held.
pub(in crate::window) struct Cpu {
    buffer: Buffer,
    pub(super) painter: CpuPainter,
    /// What the window has of the buffer.
    pub(super) shown: Shown,
    /// `scale_factor() as f32` bits at the last copied frame, so DPI changes always blit whole.
    shown_scale_bits: u32,
    /// Whether the DIB backing was missing, newly created, or replaced since the last full blit.
    backing_lost: bool,
    /// Until the first frame is painted: the window shows with it, then, activating when `true`.
    show: Option<bool>,
    /// Outcome of the most recent CPU `prepare_render` attempt (so `count_drift` only compares
    /// exact same-scene CPU and GPU frames when the GPU takes over).
    pub(super) last_frame: CpuLastFrame,
    /// Per-window once-gates for `cpu_first.needs_gpu` and permanent `GpuUnavailable` diagnostics.
    needs_gpu_log: NeedsGpuLogGate,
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
    /// Full-window first copy succeeded via a non-empty `BitBlt` and advanced to [`Shown::Copied`].
    Copied,
    /// `cpu.shown` was [`Shown::Waiting`] and nothing needed copying (zero dimensions).
    Empty,
    /// `cpu.shown` was [`Shown::Waiting`] and presenting the first frame failed.
    Failed,
}

impl Shown {
    /// Advances `self` after `render` attempts to present a painted frame of `size`.
    ///
    /// Returns `(next, outcome)`. When `self` is [`Shown::Copied`], routes through
    /// [`decide_cpu_blit`] so unchanged internal-wake frames skip blitting (`BlitDecision::Skip`),
    /// dirty-only frames blit `Blit::Rects`, and OS expose / resize / DPI change / lost backing
    /// blit `Blit::All`, transitioning to [`Shown::Copied`] unless `present` fails. A failed
    /// present drops back to [`Shown::Nothing`] (uncopied) rather than [`Shown::Waiting`] so
    /// `copy_first` does not issue a second `BitBlt` in the same frame; the retry redraw then
    /// promotes `Nothing -> Waiting` and retries a full `Blit::All`.
    fn advance_render<'a>(
        self, size: (u32, u32), owed: bool, dpi_changed: bool, backing_lost: bool,
        rects: &'a [[u32; 4]], present: impl FnOnce(Blit<'a>) -> PresentOutcome,
    ) -> (Self, PresentOutcome) {
        let blit = match self {
            Self::Copied(prev) => {
                let reasons = FullBlitReasons { os_expose: owed, resized: prev != size, dpi_changed, backing_lost };
                match decide_cpu_blit(reasons, !rects.is_empty()) {
                    BlitDecision::Skip => return (Self::Copied(size), PresentOutcome::Empty),
                    BlitDecision::DirtyRects => Blit::Rects(rects),
                    BlitDecision::Full => Blit::All,
                }
            }
            Self::PendingFull(_) => Blit::All,
            Self::Waiting | Self::Nothing => return (Self::Waiting, PresentOutcome::Empty),
        };
        let out = present(blit);
        (if out == PresentOutcome::Failed { Self::Nothing } else { Self::Copied(size) }, out)
    }

    /// Advances `self` after `copy_first` attempts a full-window present of `size`.
    ///
    /// Transitions `Waiting -> Copied(size)` with [`FirstCopy::Copied`] on a non-empty `BitBlt`
    /// (or [`FirstCopy::Empty`] when nothing needed copying); a failed present keeps
    /// [`Shown::Waiting`] (uncopied) and returns [`FirstCopy::Failed`] so the caller holds any
    /// reveal cloak and schedules a retry redraw. Non-waiting states return [`FirstCopy::Skipped`].
    fn advance_first(self, size: (u32, u32), present: impl FnOnce() -> PresentOutcome) -> (Self, FirstCopy) {
        if !matches!(self, Self::Waiting) {
            return (self, FirstCopy::Skipped);
        }
        match present() {
            PresentOutcome::Blitted => (Self::Copied(size), FirstCopy::Copied),
            PresentOutcome::Empty => (Self::Copied(size), FirstCopy::Empty),
            PresentOutcome::Failed => (self, FirstCopy::Failed),
        }
    }

    /// Advances `self` after `copy_last` attempts a full-window present while handing over.
    ///
    /// Presents when `owed` is `true` for [`Shown::Copied`], or unconditionally for
    /// [`Shown::PendingFull`] so a scheduled retry invokes `present` again even after the OS clears
    /// its update region. A failed present preserves [`Shown::PendingFull`]; non-copied states (or
    /// `Copied` when `!owed`) skip with [`PresentOutcome::Empty`] without calling `present`.
    fn advance_last(self, owed: bool, present: impl FnOnce((u32, u32)) -> PresentOutcome) -> (Self, PresentOutcome) {
        let size = match (self, owed) {
            (Self::PendingFull(size), _) | (Self::Copied(size), true) => size,
            (Self::Copied(_), false) | (Self::Waiting | Self::Nothing, _) => return (self, PresentOutcome::Empty),
        };
        match present(size) {
            PresentOutcome::Blitted => (Self::Copied(size), PresentOutcome::Blitted),
            PresentOutcome::Empty => (Self::Copied(size), PresentOutcome::Empty),
            PresentOutcome::Failed => (Self::PendingFull(size), PresentOutcome::Failed),
        }
    }
}

/// Whether the initial show path may lift the reveal cloak (`copy_first` must have succeeded).
const fn should_lift_show_cloak(first: FirstCopy) -> bool {
    matches!(first, FirstCopy::Copied | FirstCopy::Empty)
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
/// painter then repaints every tile) when the window outgrew it. Also reports whether the backing
/// buffer was newly created or replaced since the previous ready DIB.
fn ready<'a>(buffer: &'a mut Buffer, painter: &mut CpuPainter, size: (u32, u32)) -> (Option<&'a mut Dib>, bool) {
    let was = std::mem::replace(buffer, Buffer::Missing);
    let mut replaced = false;
    let grown = |at: (u32, u32), painter: &mut CpuPainter, replaced: &mut bool| {
        *replaced = true;
        painter.forget();
        Dib::new(size.0.max(at.0), size.1.max(at.1)).map_or(Buffer::Missing, Buffer::Ready)
    };
    *buffer = match was {
        Buffer::Ready(dib) if dib.fits(size) => Buffer::Ready(dib),
        Buffer::Ready(dib) => grown(dib.size(), painter, &mut replaced),
        Buffer::Touching(prefault, at) if size.0 <= at.0 && size.1 <= at.1 => match prefault.take() {
            Some(dib) => { replaced = true; Buffer::Ready(dib) }
            None => grown(at, painter, &mut replaced),
        },
        Buffer::Touching(_, at) => grown(at, painter, &mut replaced),
        Buffer::Missing => grown((0, 0), painter, &mut replaced),
    };
    let dib = match buffer {
        Buffer::Ready(dib) => Some(dib),
        Buffer::Touching(..) | Buffer::Missing => None,
    };
    (dib, replaced)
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

/// Whether a presented Win32 CPU frame counts as a visible draw for `RestEvent::Drew`.
/// Excludes hidden launcher ticks, hidden/unopened/finished life states, occluded (`Covered`)
/// windows (such as `CoveredDraw` or covered handover frames), minimized windows, DWM-concealed
/// (`concealed`) windows, and windows whose first-frame or fullscreen-transition `Cloak` is still
/// held (`cloak_held`).
pub(super) fn win32_cpu_rest_visible(
    life: Life,
    minimized: bool,
    hidden: bool,
    concealed: bool,
    cloak_held: bool,
) -> bool {
    !hidden && !minimized && !concealed && !cloak_held && life.uncovered()
}

/// Notifies `rest_state` with `RestEvent::Drew` when a `copy_last` blit succeeded on a visible
/// window before `Win32CpuFrame::gate` short-circuits with `Gate::Skip`.
#[allow(clippy::too_many_arguments)]
pub(super) fn note_copy_last_rest(
    rest_state: &mut Rest,
    life: Life,
    minimized: bool,
    concealed: bool,
    cloak_held: bool,
    blitted: bool,
    now: Instant,
    low: bool,
) -> bool {
    let visible = win32_cpu_rest_visible(life, minimized, false, concealed, cloak_held);
    note_cpu_frame_rest(rest_state, !visible, blitted, now, low)
}

/// The last frame copied to the window, whole, again (`draw_cpu`). Runs when `owed` is `true` for
/// [`Shown::Copied`], or unconditionally while a retry is pending ([`Shown::PendingFull`]).
fn copy_last(cpu: &mut Cpu, window: &Window, owed: bool) -> PresentOutcome {
    let Buffer::Ready(dib) = &cpu.buffer else { return PresentOutcome::Empty };
    let mut copied_hwnd = None;
    let (next, outcome) = cpu.shown.advance_last(owed, |size| {
        let Some(hwnd) = crate::platform::win32::hwnd(window) else { return PresentOutcome::Failed };
        let out = dib.present(hwnd, size, Blit::All);
        if out == PresentOutcome::Blitted { copied_hwnd = Some(hwnd); }
        out
    });
    cpu.shown = next;
    if let Some(hwnd) = copied_hwnd { acknowledge_os_expose(hwnd); cpu.backing_lost = false; }
    outcome
}

/// The first frame, painted while the window was hidden, into the window that now shows, whole
/// (nothing composes the window before its cloak lifts).
fn copy_first(cpu: &mut Cpu, window: &Window, size: (u32, u32)) -> FirstCopy {
    if !matches!(cpu.shown, Shown::Waiting) { return FirstCopy::Skipped; }
    let Buffer::Ready(dib) = &cpu.buffer else { return FirstCopy::Failed };
    let mut copied_hwnd = None;
    let (next, outcome) = cpu.shown.advance_first(size, || {
        let Some(hwnd) = crate::platform::win32::hwnd(window) else { return PresentOutcome::Failed };
        let out = dib.present(hwnd, size, Blit::All);
        if out == PresentOutcome::Blitted { copied_hwnd = Some(hwnd); }
        out
    });
    cpu.shown = next;
    if outcome == FirstCopy::Copied {
        if let Some(hwnd) = copied_hwnd { acknowledge_os_expose(hwnd); }
        cpu.shown_scale_bits = (window.scale_factor() as f32).to_bits();
        cpu.backing_lost = false;
        crate::marks::mark("frame.first.copied");
    } else if outcome == FirstCopy::Failed {
        cpu.backing_lost = true;
    }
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

fn log_needs_gpu_once(
    host: &mut Host,
    why: NeedsGpu,
    cause_idx: Option<usize>,
    first_frame_ready: bool,
    waits_for_gpu: bool,
    escalation: NeedsGpuEscalation,
) {
    if let Some(l) = host.win.as_mut()
        && let SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. } = &mut l.native.mode
        && cpu.needs_gpu_log.take(escalation)
    {
        log_needs_gpu(host.app.rt(), why, cause_idx, !first_frame_ready, waits_for_gpu);
    }
}

fn log_and_start_gpu(host: &mut Host, why: NeedsGpu, cause_idx: Option<usize>, first_frame_ready: bool) {
    log_needs_gpu_once(host, why, cause_idx, first_frame_ready, true, NeedsGpuEscalation::EscalateAllowSoftware);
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
                cpu: Cpu {
                    buffer, painter, shown: Shown::Nothing, shown_scale_bits: scale.to_bits(), backing_lost: false,
                    show: Some(focus), last_frame: CpuLastFrame::None, needs_gpu_log: NeedsGpuLogGate::default(),
                },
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
            render_tier: initial_cpu_render_tier(self.effective_cpu_first(), false, true),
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
        let minimized = host.win.as_ref().is_some_and(Win::minimized);
        if let Some(w) = host.win.as_mut() && let SurfaceMode::HandingOver { cpu, done, paused, since, readback, .. } = &mut w.native.mode {
            if host.app.rt().has_pending_input() {
                if !*paused { crate::marks::mark("gpu.window.paused"); }
                (*done, *readback, *paused, *since) = (None, None, true, crate::time::now());
            } else if done.is_some() {
                match copy_last(cpu, &w.window, owed) {
                    PresentOutcome::Blitted => {
                        note_copy_last_rest(
                            &mut host.rest,
                            host.life,
                            minimized,
                            host.native_handle.is_concealed(),
                            w.native.cloak.held(),
                            true,
                            crate::time::now(),
                            rest::low_memory(),
                        );
                        return Gate::Skip;
                    }
                    PresentOutcome::Empty => return Gate::Skip,
                    PresentOutcome::Failed => copy_last_failed = true,
                }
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
        let cover_owed = !minimized && l.covered_draw.drawing();
        let covered = !owed && !handing && !cover_owed && ((!launcher && !host.life.uncovered()) || minimized);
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

    fn prepare_render(&mut self, host: &mut Host, _state: &mut CpuFrameState) -> RenderPrep<PreparedFrame> {
        let has_comp = host.app.has_compositor();
        let mode = host.effective_cpu_first();
        let policy = crate::gpu::pick::env_policy();
        let Some(l) = host.win.as_mut() else { return RenderPrep::Abort };
        let (width, height) = (l.config.width, l.config.height);
        let rt = host.app.rt_mut();
        let first_frame_ready = l.first_frame.ready();
        let handing_over = matches!(l.native.mode, SurfaceMode::HandingOver { .. });
        let gpu_state = match &l.native.mode {
            SurfaceMode::Cpu { job: GpuJob::Waiting { .. }, .. } => CpuGpuState::Waiting,
            SurfaceMode::Cpu { job: GpuJob::Building { .. }, .. } => CpuGpuState::Building,
            SurfaceMode::Cpu { job: GpuJob::SoftwareDeferred, .. } => CpuGpuState::SoftwareDeferred,
            SurfaceMode::Cpu { job: GpuJob::Failed, .. } => CpuGpuState::Failed,
            SurfaceMode::HandingOver { .. } => CpuGpuState::HandingOver,
            SurfaceMode::Gpu | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => return RenderPrep::Abort,
        };
        let gpu_failed = gpu_state == CpuGpuState::Failed;
        let (SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. }) = &mut l.native.mode else { return RenderPrep::Abort };
        fill_cpu_masks(&mut cpu.painter, rt);
        let Cpu { buffer, painter, backing_lost, .. } = &mut *cpu;
        let (dib, replaced) = ready(buffer, painter, (width, height));
        if replaced || dib.is_none() { *backing_lost = true; }
        let Some(dib) = dib else {
            if exceeds_dib_limit((width, height)) {
                cpu.last_frame = CpuLastFrame::Held;
                if handing_over {
                    unpause_handover(host.win.as_mut());
                    return RenderPrep::Ready(None);
                }
                if !gpu_failed { log_and_start_gpu(host, NeedsGpu::Target, None, first_frame_ready); }
                if host.win.as_ref().is_some_and(|w| matches!(w.native.mode, SurfaceMode::Cpu { job: GpuJob::Failed, .. })) {
                    static LOGGED: AtomicBool = AtomicBool::new(false);
                    let first_log = !LOGGED.swap(true, Ordering::Relaxed);
                    if first_log || rune_core::diagnostic::has_listeners() {
                        let msg = format!("{width} x {height} window exceeds CPU DIB cap with no usable GPU");
                        if first_log {
                            eprintln!("rune: {msg}");
                        }
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Surface,
                            rune_core::diagnostic::DiagnosticSeverity::Error,
                            rune_core::diagnostic::DiagnosticCode::SurfaceUnavailable,
                            Some(host.native_handle.key()),
                            &msg,
                        );
                    }
                    return RenderPrep::Abort;
                }
                host.idle = false;
                if let Some(l) = host.win.as_mut() { l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME)); }
                return RenderPrep::Abort;
            }
            let msg = format!("no memory for a {width} x {height} frame buffer");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::SurfaceUnavailable,
                Some(host.native_handle.key()),
                &msg,
            );
            l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
            return RenderPrep::Abort;
        };
        let stride = dib.stride();
        let opts = CpuPaintOpts { size: (width, height), has_comp, sync_resident_caches: !handing_over, report_degraded_blocker: false };
        let mut decision: Option<Win32NeedsGpuDecision> = None;
        let outcome = paint_cpu_buffer(
            painter, rt, &host.frame_capture, (dib.bytes(), stride), opts,
            |why| {
                let d = win32_needs_gpu_decision(
                    mode,
                    policy,
                    gpu_state,
                    first_frame_ready,
                    why,
                    crate::gpu::pick::dxgi_has_hardware_adapter,
                );
                decision = Some(d);
                d.policy.paint == NeedsGpuPaint::PaintDegraded
            },
            |_, _, _| {},
        );
        match outcome {
            CpuPaintOutcome::Exact(plan) => {
                cpu.last_frame = CpuLastFrame::Exact;
                RenderPrep::Ready(Some(plan))
            }
            CpuPaintOutcome::Degraded { plan, why, cause_idx } => {
                cpu.last_frame = CpuLastFrame::Degraded;
                let d = decision.unwrap_or_else(|| {
                    win32_needs_gpu_decision(
                        mode,
                        policy,
                        gpu_state,
                        first_frame_ready,
                        why,
                        crate::gpu::pick::dxgi_has_hardware_adapter,
                    )
                });
                if d.defer_software_now
                    && let Some(w) = host.win.as_mut()
                    && let SurfaceMode::Cpu { job, .. } = &mut w.native.mode
                {
                    *job = GpuJob::SoftwareDeferred;
                    crate::marks::mark("gpu.window.software_deferred");
                    if host.app.rt_mut().set_render_tier(Some(crate::RenderTier::SoftwareCpu)) {
                        w.request_redraw();
                    }
                }
                mark_first_paint();
                crate::marks::mark("cpu_first.degraded_paint");
                match d.policy.escalation {
                    NeedsGpuEscalation::StayOnCpu => {}
                    NeedsGpuEscalation::GpuUnavailable => {
                        log_needs_gpu_once(host, why, cause_idx, first_frame_ready, false, d.policy.escalation);
                    }
                    NeedsGpuEscalation::ProbeHardwareOnly => {
                        host.start_gpu_probe_hardware_only(first_frame_ready);
                    }
                    NeedsGpuEscalation::EscalateAllowSoftware => {
                        log_and_start_gpu(host, why, cause_idx, first_frame_ready);
                    }
                }
                RenderPrep::Ready(Some(plan))
            }
            CpuPaintOutcome::NeedsGpu { why, cause_idx } => {
                cpu.last_frame = CpuLastFrame::Held;
                if !handing_over {
                    let escalation = decision.map_or_else(
                        || mode.needs_gpu_policy(policy, gpu_state, first_frame_ready, why).escalation,
                        |d| d.policy.escalation,
                    );
                    match escalation {
                        NeedsGpuEscalation::StayOnCpu | NeedsGpuEscalation::GpuUnavailable => {
                            log_needs_gpu_once(host, why, cause_idx, first_frame_ready, false, escalation);
                        }
                        NeedsGpuEscalation::ProbeHardwareOnly => {
                            log_needs_gpu_once(host, why, cause_idx, first_frame_ready, true, escalation);
                            host.start_gpu_probe_hardware_only(first_frame_ready);
                        }
                        NeedsGpuEscalation::EscalateAllowSoftware => {
                            log_and_start_gpu(host, why, cause_idx, first_frame_ready);
                        }
                    }
                    if !gpu_failed {
                        host.idle = false;
                        if let Some(l) = host.win.as_mut() { l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME)); }
                    }
                    return RenderPrep::Abort;
                }
                // The CPU held its previous frame for this handover turn, so do not leave
                // handover paused waiting for CPU input draws: let gpu_draws_same_frame run now.
                unpause_handover(host.win.as_mut());
                RenderPrep::Ready(None)
            }
        }
    }

    fn render(&mut self, host: &mut Host, state: &mut CpuFrameState, prepared: &mut PreparedFrame) -> bool {
        let Some(plan) = prepared.as_ref() else { return false };
        let Some(l) = host.win.as_mut() else { return false };
        let (width, height) = (l.config.width, l.config.height);
        let scale_bits = (l.window.scale_factor() as f32).to_bits();
        let minimized = l.minimized();
        let (SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. }) = &mut l.native.mode else { return false };
        let _present = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Present);
        let mut present_failed = false;
        let mut sent = false;
        if let Buffer::Ready(dib) = &cpu.buffer {
            let upload = plan.upload_plan((width, height), dib.stride());
            let mut full_copied_hwnd = None;
            let (next, outcome) = cpu.shown.advance_render(
                (width, height), state.owed, cpu.shown_scale_bits != scale_bits, cpu.backing_lost, upload.present_rects,
                |blit| {
                    let Some(hwnd) = crate::platform::win32::hwnd(&l.window) else { return PresentOutcome::Failed };
                    let is_all = matches!(blit, Blit::All);
                    let out = dib.present(hwnd, (width, height), blit);
                    if out == PresentOutcome::Blitted && is_all { full_copied_hwnd = Some(hwnd); }
                    out
                },
            );
            cpu.shown = next;
            sent |= outcome == PresentOutcome::Blitted;
            if outcome == PresentOutcome::Failed {
                cpu.backing_lost = true;
                present_failed = true;
            } else {
                if let Some(hwnd) = full_copied_hwnd { acknowledge_os_expose(hwnd); cpu.backing_lost = false; }
                if matches!(cpu.shown, Shown::Copied(_)) { cpu.shown_scale_bits = scale_bits; }
            }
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
            let first = copy_first(cpu, &l.window, (width, height));
            sent |= first == FirstCopy::Copied;
            if should_lift_show_cloak(first) {
                l.native.cloak.lift(&l.window, host.native_handle.is_concealed());
                crate::marks::mark("window.shown");
            } else {
                present_failed = true;
            }
        } else if l.window.is_visible() == Some(true) {
            // A frame after the show that came before the first copy.
            let first = copy_first(cpu, &l.window, (width, height));
            sent |= first == FirstCopy::Copied;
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
        state.presented = sent
            && win32_cpu_rest_visible(
                host.life,
                minimized,
                state.hidden,
                host.native_handle.is_concealed(),
                l.native.cloak.held(),
            );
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
#[path = "cpu_frame_tests.rs"]
mod tests;
