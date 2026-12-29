//! Windows: a window that is live on the CPU from its first frame, and hands its frames to the GPU
//! once one is ready, without a seam (`handover`).
//!
//! The window opens with no GPU: the CPU renderer (`render::cpu_boot`) paints the real view into a
//! DIB section, the changed rectangles are copied to the window with GDI, and the window shows
//! with that frame in it. Input, hover, typing and animation run as on any frame. The view's text
//! and images stay where the CPU frames put them: masks the CPU filled upload on the GPU's first
//! frame, so the swap repaints nothing.

#[doc(hidden)] pub mod pacing;
use pacing::{CpuPacing, Effect, Event, RefreshGrid};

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
use crate::platform::win32::dib::{
    AsyncPresenter, Blit, Dib, Prefault, PresentOutcome, cpu_dib_capacity, exceeds_dib_limit,
};
use crate::platform::win32::paint_wake::{
    BlitDecision, FullBlitReasons, acknowledge_os_expose, decide_cpu_blit,
};
use crate::render::cpu_boot::{CpuPainter, NeedsGpu};
use crate::time::Instant;
use crate::window::chrome;
use crate::window::cpu_first::NeedsGpuLogGate;
use crate::window::cpu_first::frame_host::{
    CpuFrameBackend, CpuFrameState, CpuPaintOpts, CpuPaintOutcome, CpuWinInit, PreparedFrame,
    fill_cpu_masks, initial_cpu_render_tier, install_cpu_win, log_needs_gpu, mark_first_paint,
    note_cpu_frame_rest_with_delay, paint_cpu_buffer, run_cpu_frame, sync_cpu_win_after_create,
};
use crate::window::host::Host;
use crate::window::state::{Life, Rest, rest};
use crate::window::surface::{
    BackoffEvent, Native, TIMER_FRAME, Win, drawable_size, max_surface_dim, native, win,
};
use crate::window::{DriverBridge, WakeEvent};

/// The CPU renderer's side of a window: the buffer it paints in place and the painter that
/// knows what the buffer last held.
#[doc(hidden)] pub struct Cpu {
    buffer: Buffer,
    #[doc(hidden)] pub pacing: CpuPacing,
    grid: RefreshGrid,
    /// Off-thread double-DIB GDI presenter (`front` DIB + `PresentWorker`).
    #[doc(hidden)] pub presenter: AsyncPresenter,
    #[doc(hidden)] pub painter: CpuPainter,
    /// What the window has of the buffer.
    #[doc(hidden)] pub shown: Shown,
    /// `scale_factor() as f32` bits at the last copied frame, so DPI changes always blit whole.
    shown_scale_bits: u32,
    /// Whether the DIB backing was missing, newly created, or replaced since the last full blit.
    #[doc(hidden)] pub backing_lost: bool,
    /// Until the first frame is painted: the window shows with it, then, activating when `true`.
    pub(crate) show: Option<bool>,
    /// Outcome of the most recent CPU `prepare_render` attempt (so `count_drift` only compares
    /// exact same-scene CPU and GPU frames when the GPU takes over).
    #[doc(hidden)] pub last_frame: CpuLastFrame,
    /// Per-window once-gates for `cpu_first.needs_gpu` and permanent `GpuUnavailable` diagnostics.
    needs_gpu_log: NeedsGpuLogGate,
}

/// What a CPU window has of its buffer. GDI draws nothing into a hidden window, so the first
/// frame waits in the buffer until the window shows (cloaked: DWM composes it only once it's in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Shown {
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
#[doc(hidden)] pub enum FirstCopy {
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
    #[doc(hidden)] pub fn advance_render<'a>(
        self,
        size: (u32, u32),
        owed: bool,
        dpi_changed: bool,
        backing_lost: bool,
        rects: &'a [[u32; 4]],
        present: impl FnOnce(Blit<'a>) -> PresentOutcome,
    ) -> (Self, PresentOutcome) {
        let blit = match self {
            Self::Copied(prev) => {
                let reasons = FullBlitReasons {
                    os_expose: owed,
                    resized: prev != size,
                    dpi_changed,
                    backing_lost,
                };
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
        (
            if out == PresentOutcome::Failed {
                Self::Nothing
            } else {
                Self::Copied(size)
            },
            out,
        )
    }

    /// Advances `self` after `copy_first` attempts a full-window present of `size`.
    ///
    /// Transitions `Waiting -> Copied(size)` with [`FirstCopy::Copied`] on a non-empty `BitBlt`
    /// (or [`FirstCopy::Empty`] when nothing needed copying); a failed present keeps
    /// [`Shown::Waiting`] (uncopied) and returns [`FirstCopy::Failed`] so the caller holds any
    /// reveal cloak and schedules a retry redraw. Non-waiting states return [`FirstCopy::Skipped`].
    #[doc(hidden)] pub fn advance_first(
        self,
        size: (u32, u32),
        present: impl FnOnce() -> PresentOutcome,
    ) -> (Self, FirstCopy) {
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
    #[doc(hidden)] pub fn advance_last(
        self,
        owed: bool,
        present: impl FnOnce((u32, u32)) -> PresentOutcome,
    ) -> (Self, PresentOutcome) {
        let size = match (self, owed) {
            (Self::PendingFull(size), _) | (Self::Copied(size), true) => size,
            (Self::Copied(_), false) | (Self::Waiting | Self::Nothing, _) => {
                return (self, PresentOutcome::Empty);
            }
        };
        let out = present(size);
        (
            if out == PresentOutcome::Failed {
                Self::PendingFull(size)
            } else {
                Self::Copied(size)
            },
            out,
        )
    }
}

/// Whether the initial show path may lift the reveal cloak (`copy_first` must have succeeded).
#[doc(hidden)] pub const fn should_lift_show_cloak(first: FirstCopy) -> bool {
    matches!(first, FirstCopy::Copied | FirstCopy::Empty)
}

/// Whether a visible window with a held cloak may lift it (the current frame must be copied).
#[doc(hidden)] pub const fn should_lift_held_cloak(shown: Shown) -> bool {
    matches!(shown, Shown::Copied(_))
}

/// Computes `(animating, rests)` for [`CpuFrameBackend::settle_flags`].
///
/// A failed present forces `animating = true` and `rests = false` so `Presented::settle_core`
/// leaves the window non-idle and invalidates `Presented`, letting `after_settle` arm a
/// next-vblank retry redraw instead of resting with stale pixels.
#[doc(hidden)] pub const fn settle_flags_for(moving: bool, rests: bool, present_failed: bool) -> (bool, bool) {
    (moving || present_failed, rests && !present_failed)
}

/// A window's frame buffer, as big as the window's display (or the window, if larger): a new one
/// has the first frame's rows touched on a worker while that frame is laid out, then it's the
/// window's for every size that fits, with one row length.
#[doc(hidden)] pub enum Buffer {
    /// Being touched; `capacity` is its size.
    Touching(Prefault, (u32, u32)),
    Ready(Dib),
    /// GDI had no memory for one: the next frame tries again.
    Missing,
}

/// The buffer for a client area of `size`: the one there is while it fits; a bigger one (the
/// painter then repaints every tile) when the window outgrew it. Also reports whether the backing
/// buffer was newly created or replaced since the previous ready DIB.
fn ready<'a>(
    buffer: &'a mut Buffer,
    painter: &mut CpuPainter,
    size: (u32, u32),
) -> (Option<&'a mut Dib>, bool) {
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
        Buffer::Touching(prefault, at) if size.0 <= at.0 && size.1 <= at.1 => match prefault.take()
        {
            Some(dib) => {
                replaced = true;
                Buffer::Ready(dib)
            }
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
    #[doc(hidden)] pub fn into_dib(mut self) -> Option<Dib> {
        self.presenter.shutdown_free_later();
        match self.buffer {
            Buffer::Ready(dib) => Some(dib),
            Buffer::Touching(prefault, _) => prefault.take(),
            Buffer::Missing => None,
        }
    }
}

/// Whether a presented Win32 CPU frame counts as a visible draw for `RestEvent::Drew`.
/// Excludes hidden launcher ticks, hidden/unopened/finished/occluded life states, minimized
/// windows, DWM-concealed windows, and windows with a held first-frame or transition `Cloak`.
#[doc(hidden)] pub fn win32_cpu_rest_visible(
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
#[cfg(any(test, feature = "test-hooks"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn note_copy_last_rest(
    rest_state: &mut Rest,
    life: Life,
    minimized: bool,
    concealed: bool,
    cloak_held: bool,
    blitted: bool,
    now: Instant,
    low: bool,
) -> bool {
    note_copy_last_rest_with_delay(
        rest_state,
        life,
        minimized,
        concealed,
        cloak_held,
        blitted,
        now,
        low,
        rest::REST_AFTER,
    )
}

/// Like `note_copy_last_rest`, using the window's configured `rest_after` idle delay.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn note_copy_last_rest_with_delay(
    rest_state: &mut Rest,
    life: Life,
    minimized: bool,
    concealed: bool,
    cloak_held: bool,
    blitted: bool,
    now: Instant,
    low: bool,
    rest_after: std::time::Duration,
) -> bool {
    let visible = win32_cpu_rest_visible(life, minimized, false, concealed, cloak_held);
    note_cpu_frame_rest_with_delay(rest_state, !visible, blitted, now, low, rest_after)
}

/// The last frame copied to the window, whole, again (`draw_cpu`). Runs when `owed` is `true` for
/// [`Shown::Copied`], or unconditionally while a retry is pending ([`Shown::PendingFull`]).
#[doc(hidden)] pub fn copy_last(cpu: &mut Cpu, window: &Window, owed: bool) -> PresentOutcome {
    let Buffer::Ready(dib) = &mut cpu.buffer else {
        return PresentOutcome::Empty;
    };
    let presenter = &mut cpu.presenter;
    let mut copied_hwnd = None;
    let (next, outcome) = cpu.shown.advance_last(owed, |size| {
        let Some(hwnd) = crate::platform::win32::hwnd(window) else {
            return PresentOutcome::Failed;
        };
        let out = presenter.present_sync(dib, hwnd, size, Blit::All);
        if out == PresentOutcome::Blitted {
            copied_hwnd = Some(hwnd);
        }
        out
    });
    cpu.shown = next;
    if let Some(hwnd) = copied_hwnd {
        acknowledge_os_expose(hwnd);
        cpu.backing_lost = false;
    }
    outcome
}

/// The first frame, painted while the window was hidden, into the window that now shows, whole
/// (nothing composes the window before its cloak lifts).
#[doc(hidden)] pub fn copy_first(cpu: &mut Cpu, window: &Window, size: (u32, u32)) -> FirstCopy {
    if !matches!(cpu.shown, Shown::Waiting) {
        return FirstCopy::Skipped;
    }
    let Buffer::Ready(dib) = &mut cpu.buffer else {
        return FirstCopy::Failed;
    };
    let presenter = &mut cpu.presenter;
    let mut copied_hwnd = None;
    let (next, outcome) = cpu.shown.advance_first(size, || {
        let Some(hwnd) = crate::platform::win32::hwnd(window) else {
            return PresentOutcome::Failed;
        };
        let out = presenter.present_sync(dib, hwnd, size, Blit::All);
        if out == PresentOutcome::Blitted {
            copied_hwnd = Some(hwnd);
        }
        out
    });
    cpu.shown = next;
    if outcome == FirstCopy::Copied {
        if let Some(hwnd) = copied_hwnd {
            acknowledge_os_expose(hwnd);
        }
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

fn emit_surface_unavailable(key: &str, msg: &str) {
    use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, emit};
    emit(
        DiagnosticSubsystem::Surface,
        DiagnosticSeverity::Error,
        DiagnosticCode::SurfaceUnavailable,
        Some(key),
        msg,
    );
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
        && let SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. } =
            &mut l.native.mode
        && cpu.needs_gpu_log.take(escalation)
    {
        log_needs_gpu(
            host.app.rt(),
            why,
            cause_idx,
            !first_frame_ready,
            waits_for_gpu,
        );
    }
}

fn log_and_start_gpu(
    host: &mut Host,
    why: NeedsGpu,
    cause_idx: Option<usize>,
    first_frame_ready: bool,
) {
    log_needs_gpu_once(
        host,
        why,
        cause_idx,
        first_frame_ready,
        true,
        NeedsGpuEscalation::EscalateAllowSoftware,
    );
    let begin = crate::marks::span_start();
    host.start_gpu_for_needs_gpu();
    if begin.is_some() {
        crate::marks::span_end(begin, URGENT_START);
        crate::marks::span_note("startup.gpu.urgent_start", host.gpu_job_outcome());
    }
}

/// Whether a Windows window opens on `CpuPainter`: opaque windows follow
/// [`crate::window::cpu_first::opens_on_cpu`], and transparent windows also open on `CpuPainter`
/// once [`TransparentCpuFallback::Active`](crate::window::host::create::recovery::TransparentCpuFallback::Active)
/// pins them there after GPU startup or surface recovery fails.
#[doc(hidden)] pub fn opens_on_cpu(host: &Host) -> bool {
    (host.options.transparent && host.transparent_cpu_fallback.is_active())
        || crate::window::cpu_first::opens_on_cpu(host)
}

/// Whether a Windows window may open on `CpuPainter`, including hidden-start (`visible(false)`)
/// windows (which stay `Life::Unopened` without showing or painting until `open()` / `show()`).
#[doc(hidden)] pub const fn can_open_on_cpu(cpu_boot: bool, launcher: bool, terminal_gpu_policy: bool) -> bool {
    cpu_boot && !launcher && !terminal_gpu_policy
}

impl Host {
    /// The CPU side for a new window of `size` physical pixels on a display of `display`: a
    /// buffer as big as the larger, whose first frame's rows a worker touches while that frame is
    /// laid out, and a painter. The text system queues glyph masks for the painter's fill from
    /// now on. Returns the buffer's size with it.
    #[doc(hidden)] pub fn cpu_side(
        &mut self,
        size: (u32, u32),
        display: (u32, u32),
    ) -> Option<(Prefault, (u32, u32), CpuPainter)> {
        let capacity = cpu_dib_capacity(size, display);
        let dib = Dib::new(capacity.0, capacity.1)?;
        crate::render::cpu_boot::attach_text(&mut self.app.rt_mut().text.atlas);
        Some((
            Prefault::start(dib, size),
            capacity,
            CpuPainter::new(crate::window::cpu_first::painter_threads()),
        ))
    }

    /// The rest of `try_create` for a window that opens on the CPU: no GPU, no surface. Its first
    /// frame paints into the buffer and the window shows with it, activating when it should
    /// (`focus`); a first frame only the GPU can draw shows cloaked until the GPU has drawn it.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn open_on_cpu(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: Arc<Window>,
        a11y: Option<crate::a11y_host::Adapter>,
        a11y_start: native::A11yStart,
        frame: Option<crate::platform::win32::CustomFrame>,
        cloak: crate::platform::win32::Cloak,
        visible: bool,
        focus: bool,
        open_as: crate::windows::OpenAs,
        built: bool,
    ) -> Result<(), String> {
        // Maximizing (or full screen) shows a window: cloaked, so it shows only with its frame.
        if visible && open_as != crate::windows::OpenAs::Normal && !crate::platform::win32::handover::is_incoming_window(&window) {
            let until = crate::time::now() + win::READY_FALLBACK;
            if open_as.full_screens() {
                cloak.hold_fullscreen(&window, until, focus);
            } else {
                cloak.hold(&window, until, focus);
            }
            window.set_visible(true);
            chrome::open_as_on(&window, open_as, self.reopen.full_screen_display.as_ref().and_then(|t| crate::overlay::monitor_at(event_loop, t, None)));
            crate::platform::win32::apply_window_styles(&window, &self.windows_window);
        }
        let phys = window.inner_size();
        let size = drawable_size(None, (phys.width, phys.height), max_surface_dim(None));
        let display = window
            .current_monitor()
            .map_or((0, 0), |m| (m.size().width, m.size().height));
        let (buffer, painter) = match self.cpu_side(size, display) {
            Some((prefault, capacity, painter)) => {
                crate::marks::mark("cpu.side");
                (Buffer::Touching(prefault, capacity), painter)
            }
            None if exceeds_dib_limit(size) => {
                crate::render::cpu_boot::attach_text(&mut self.app.rt_mut().text.atlas);
                (
                    Buffer::Missing,
                    CpuPainter::new(crate::window::cpu_first::painter_threads()),
                )
            }
            None => return Err("no memory for the window's frame buffer".into()),
        };
        let scale = window.scale_factor() as f32;
        let transparent_fallback =
            self.options.transparent && self.transparent_cpu_fallback.is_active();
        let gpu_failed = !cfg!(feature = "dx12-backend") || transparent_fallback;
        self.app.rt_mut().set_transparent(transparent_fallback);
        let native = {
            let mode = SurfaceMode::Cpu {
                cpu: Cpu {
                    pacing: CpuPacing::default(),
                    grid: RefreshGrid::default(),
                    buffer,
                    presenter: AsyncPresenter::with_wake({
                        let h = self.native_handle.clone();
                        Arc::new(move || h.send(WakeEvent::App))
                    }),
                    painter,
                    shown: Shown::Nothing,
                    shown_scale_bits: scale.to_bits(),
                    backing_lost: false,
                    show: visible.then_some(focus),
                    last_frame: CpuLastFrame::None,
                    needs_gpu_log: NeedsGpuLogGate::default(),
                },
                job: if gpu_failed {
                    GpuJob::Failed
                } else {
                    GpuJob::Waiting { tries: 0, retry_at: None }
                },
            };
            let aspect_ratio = self
                .aspect_ratio
                .and_then(|r| crate::platform::win32::AspectRatio::install(&window, r));
            let native_views = {
                let nv = crate::window::shell_hooks::WindowsNativeViews::default();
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
            let monitor = crate::platform::win32::vblank_clock::monitor_key_for_window(&window);
            let compositor_pace = super::compositor_pace::CompositorPace::with_wake(
                self.frame_wake.clone(),
                monitor,
            );
            Native {
                cloak,
                frame,
                aspect_ratio,
                compositor_pace,
                slot,
                mode,
                a11y_start,
                native_views,
                tooltip: crate::platform::win32::tooltip::HelpTooltip::with_owner_excluded(
                    self.windows_window.effective_exclude_from_capture(self.exclude_from_capture).unwrap_or(false),
                ),
                ..Default::default()
            }
        };
        let init = CpuWinInit {
            size,
            scale,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST,
            has_alpha: transparent_fallback,
            visible,
            settle_reveal: self.shown && !built,
            launcher: false,
            render_tier: initial_cpu_render_tier(self.effective_cpu_first(), gpu_failed, !gpu_failed),
        };
        install_cpu_win(self, window, a11y, native, init);
        if transparent_fallback {
            self.sync_window_backdrop(false);
        }
        self.sync_keep_awake(); self.sync_shortcuts_inhibit_visibility();
        self.sync_window_opacity_on_create();
        self.apply_placement(event_loop);
        if !self.announce_created(false) {
            return Ok(());
        }
        sync_cpu_win_after_create(self, false);
        // Hidden starts and windows already closing/minimizing at creation stay unshown and skip
        // the synchronous first CPU frame until `open()` / `show()` (matching `linux::cpu_frame`).
        if !visible || self.closing_at_creation() {
            return Ok(());
        }
        // Clear any stale prior-attempt error before the synchronous first frame so only a
        // fresh failure recorded during `draw_cpu` (e.g. `give_up_surface`) returns `Err`.
        if !self.gpu_loss_failed() {
            self.shared.set_window_error(None);
        }
        // The first frame, into the hidden window, then the window with it.
        crate::marks::mark("frame.first.begin");
        self.draw_cpu(false);
        crate::marks::mark("frame.first.done");
        let Some(w) = self.win.as_mut() else {
            return match self.shared.window_error() {
                Some(error) => Err(error),
                None => Ok(()),
            };
        };
        if !w.first_frame.ready() {
            // Only the GPU draws this frame (`start_gpu` began it): shown cloaked until it has.
            if let SurfaceMode::Cpu { cpu, .. } = &mut w.native.mode {
                cpu.show = None;
            }
            w.native
                .cloak
                .hold(&w.window, crate::time::now() + win::READY_FALLBACK, focus);
            w.window.set_visible(true);
            crate::platform::win32::apply_window_skip_taskbar(&w.window, &self.windows_window);
            return Ok(());
        }
        // `draw_cpu` showed it with the frame.
        if w.window.has_focus() {
            self.app.window_focus(true);
        }
        Ok(())
    }

    /// A frame drawn by the CPU renderer: the runtime steps, the painter repaints the tiles that
    /// changed, and only those rectangles go to the window. While handing over, the GPU draws the
    /// same instances too.
    #[doc(hidden)] pub fn draw_cpu(&mut self, resizing: bool) {
        run_cpu_frame(self, resizing, Win32CpuFrame::default());
    }
}

#[derive(Default)]
struct Win32CpuFrame {
    #[doc(hidden)] pub outcome: CpuRender,
}

#[derive(Default, PartialEq, Eq)]
#[doc(hidden)] pub enum CpuRender {
    #[default]
    Drawn,
    Unchanged,
    Failed,
}

mod backend;
mod demote;
