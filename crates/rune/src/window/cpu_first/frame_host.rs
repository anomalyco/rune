//! Shared CPU-first `FrameHost` driver, mask/paint/capture prep, startup telemetry, and window setup
//! across Windows, Linux, and macOS.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use winit::window::Window;

use super::gate::{CpuLoopStepGuard, evaluate_cpu_gate, settle_cache_counts, try_cpu_loop_step};
use crate::frame::after_presented::WaitKind;
use crate::frame::capture::CaptureClient;
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire, FrameHost, Gate, RenderPrep, StepInfo};
use crate::frame::stage::{FrameStage, FrameStageScope, StageGuard};
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Painted, Scene, ScrollBlit, Target, UploadPlan};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::DriverBridge;
use crate::window::chrome::sync_platform_core;
use crate::window::handle::native_window_number;
use crate::window::host::Host;
use crate::window::state::{FirstFrame, Rest, RestEvent, rest};
use crate::window::surface::{
    Backoff, BackoffEvent, FRAME_LATENCY, FrameDecision, HiddenPace, LoopFrame, Native, Presented,
    Redraw, SurfaceRetries, TimerFrame, Win,
};
#[cfg(any(target_os = "windows", target_os = "linux"))]
use crate::window::sync_screen_origin_core;
#[cfg(target_os = "windows")]
use crate::window::win32::covered_draw::CoveredDraw;

/// Per-frame state shared with platform [`CpuFrameBackend`] hooks.
pub(in crate::window) struct CpuFrameState {
    pub(in crate::window) resizing: bool,
    pub(in crate::window) owed: bool,
    pub(in crate::window) hidden: bool,
    /// Set by [`CpuFrameBackend::render`] only when pixels actually reached the display.
    pub(in crate::window) presented: bool,
    pub(in crate::window) frame_decision: FrameDecision,
    pub(in crate::window) ran_loop_step: bool,
    pub(in crate::window) frame_scope: FrameStageScope,
}

impl CpuFrameState {
    pub(in crate::window) fn skip_covered(&mut self, host: &mut Host) -> Gate {
        self.frame_scope.end();
        host.covered_frame();
        Gate::Skip
    }

    pub(in crate::window) fn finish_gate(
        &mut self,
        host: &mut Host,
        hidden: bool,
        owed: bool,
        meter_paced: bool,
        force_full: bool,
    ) -> Gate {
        let num = &host.native_handle.native.number;
        if let Some(l) = host.win.as_ref()
            && num.load(Ordering::Relaxed) == 0
        {
            num.store(
                native_window_number(&l.window).unwrap_or(0),
                Ordering::Release,
            );
        }
        if !hidden {
            host.meter.redraw(meter_paced);
        }
        self.frame_decision = evaluate_cpu_gate(host, hidden, self.resizing, owed, force_full);
        self.ran_loop_step = false;
        (self.owed, self.hidden) = (owed, hidden);
        Gate::Draw
    }
}

/// Owned presentation plan for one painted CPU frame.
///
/// [`CpuPainter::paint`] has already moved any integer-scrolled rows in the retained CPU target
/// buffer once; presenters must never re-run the buffer row-move. Presenters with a separate
/// retained display surface can consume `blit` + `uploads` (Wave C3), while `present_rects`
/// carries the conservative full changed footprint for non-scroll presenters, post-paint hooks,
/// captures, and after-present damage tracking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::window) struct CpuPresentPlan {
    pub(in crate::window) blit: Option<ScrollBlit>,
    pub(in crate::window) uploads: Vec<[u32; 4]>,
    pub(in crate::window) present_rects: Vec<[u32; 4]>,
    pub(in crate::window) size: (u32, u32),
    pub(in crate::window) stride: usize,
}

impl CpuPresentPlan {
    fn from_painted(painter: &CpuPainter, painted: Painted, size: (u32, u32), stride: usize) -> Self {
        let plan = painter.upload_plan_for(&painted, size, stride);
        let blit = plan.blit;
        let uploads = if blit.is_some() { plan.uploads.to_vec() } else { Vec::new() };
        Self { blit, uploads, present_rects: painted.rects, size, stride }
    }

    /// Borrowed [`UploadPlan`] re-validated against the presenter's current `(size, stride)`.
    /// Falls back cleanly to no scroll-copy blit if dimensions or stride no longer match.
    pub(in crate::window) fn upload_plan(&self, size: (u32, u32), stride: usize) -> UploadPlan<'_> {
        if self.size == size
            && self.stride == stride
            && let Some(blit) = self.blit.filter(|b| b.is_valid_for(size))
        {
            UploadPlan {
                blit: Some(blit),
                uploads: &self.uploads,
                present_rects: &self.present_rects,
            }
        } else {
            UploadPlan {
                blit: None,
                uploads: &self.present_rects,
                present_rects: &self.present_rects,
            }
        }
    }

    /// Whether this frame changed zero pixels.
    #[cfg(target_os = "linux")]
    pub(in crate::window) fn is_empty(&self) -> bool {
        self.present_rects.is_empty()
    }

    /// Clears the scroll-copy blit hint when a post-paint hook (such as rounded CSD corner
    /// clearing) alters pixels outside the painter's tile model, preserving `present_rects`.
    #[cfg(target_os = "linux")]
    pub(in crate::window) fn clear_scroll_blit(&mut self) {
        self.blit = None;
        self.uploads.clear();
    }
}

pub(in crate::window) type PreparedFrame = Option<CpuPresentPlan>;

/// Platform-specific hooks for the shared CPU-first [`FrameHost`] driver.
pub(in crate::window) trait CpuFrameBackend {
    const STEP_WHEN_HIDDEN: bool = false;
    const RECORD_AFTER_PRESENTED: bool = true;
    const METER_WHEN_HIDDEN: bool = true;
    const REPORT_HIDDEN: bool = false;
    const LATCH_POST_FRAME: bool = true;

    fn gate(&mut self, host: &mut Host, state: &mut CpuFrameState) -> Gate;
    fn advance_runtime(&mut self, h: &mut Host, _s: &CpuFrameState, now: Instant) -> (bool, f64) {
        h.app.clock_advance(&mut h.clock, now, false)
    }
    fn before_sync_platform(
        &mut self,
        _host: &mut Host,
        _state: &mut CpuFrameState,
        _info: &mut StepInfo,
    ) {}
    fn after_sync_platform(&mut self, _host: &mut Host, _info: &StepInfo) {}
    fn prepare_render(&mut self, h: &mut Host, s: &mut CpuFrameState) -> RenderPrep<PreparedFrame>;
    fn render(&mut self, h: &mut Host, s: &mut CpuFrameState, p: &mut PreparedFrame) -> bool;
    fn on_presented_win(&mut self, _win: &mut Win, _state: &CpuFrameState) {}
    fn painter_of(win: &mut Win) -> Option<&mut CpuPainter>;
    fn after_submit(&mut self, _host: &mut Host, _info: &StepInfo) {}
    fn settle_flags(&self, host: &Host, state: &CpuFrameState, info: &StepInfo) -> (bool, bool);
    fn after_settle(&mut self, host: &mut Host, state: &CpuFrameState, now: Instant);
}

/// Runs one CPU-first frame on `host` through [`host_step::run`] using `backend`.
pub(in crate::window) fn run_cpu_frame<B: CpuFrameBackend>(
    host: &mut Host,
    resizing: bool,
    backend: B,
) {
    host.reset_frame_hold();
    let frame_scope = host.observability.enter_frame(&mut host.frame_reports);
    let saved_attempt = frame_scope.saved_attempt();
    let state = CpuFrameState {
        resizing,
        owed: false,
        hidden: false,
        presented: false,
        frame_decision: FrameDecision::Full,
        ran_loop_step: false,
        frame_scope,
    };
    let mut frame = CpuFrame {
        host,
        state,
        now: None,
        encoded: None,
        backend,
    };
    host_step::run(&mut frame);
    host.frame_reports.end_attempt(saved_attempt);
}

struct CpuFrame<'a, B> {
    host: &'a mut Host,
    state: CpuFrameState,
    now: Option<Instant>,
    encoded: Option<Instant>,
    backend: B,
}

impl<B: CpuFrameBackend> FrameHost for CpuFrame<'_, B> {
    type Drawable = ();
    type Prepared = PreparedFrame;

    fn gate(&mut self) -> Gate {
        self.backend.gate(self.host, &mut self.state)
    }

    fn before_acquire(&mut self) {
        if (B::STEP_WHEN_HIDDEN || !self.state.hidden) && !self.state.resizing {
            self.host.step_frame(crate::time::now());
        }
        let Some(l) = self.host.win.as_mut() else {
            return;
        };
        l.backoff_step(BackoffEvent::Lapsed);
        l.backoff_step(BackoffEvent::Presented);
        if self.host.frame_reports.wanted() {
            let mon = l.window.current_monitor();
            let hz = mon
                .and_then(|m| m.refresh_rate_millihertz())
                .map(|m| m as f64 / 1000.0);
            self.host.frame_reports.set_refresh(hz);
        }
    }

    fn acquire(&mut self) -> Acquire<()> {
        Acquire::Ready(())
    }

    fn step_runtime(&mut self) -> StepInfo {
        let _runtime = StageGuard::enter(FrameStage::Runtime);
        self.host.frame_reports.latch_input();
        let now = crate::time::now();
        self.now = Some(now);
        if self.host.flush_edr_for_frame() {
            self.state.frame_decision = FrameDecision::Full;
        }
        let virtual_clock = self.host.virtual_clock_enabled() || self.host.has_pending_virtual_dt();
        let app_wake_pending = self.host.app_woken.is_pending();
        let (animating, dt) = if let Some(stepped) = try_cpu_loop_step(
            self.state.frame_decision,
            CpuLoopStepGuard {
                hidden: self.state.hidden,
                resizing: self.state.resizing,
                virtual_clock,
                app_wake_pending,
            },
            &mut self.host.clock,
            self.host.app.rt_mut(),
            now,
        ) {
            self.state.ran_loop_step = true;
            stepped
        } else {
            self.state.frame_decision = FrameDecision::Full;
            self.backend.advance_runtime(self.host, &self.state, now)
        };
        // `RUNE_LOOP_CHECK=1`: consume any loop-check prediction so `check_clock` / `check_t`
        // never leak across frames after `loop_step` yields to `advance_runtime`.
        let _ = self.host.app.rt_mut().loop_checked();
        let _ = self.host.app.rt_mut().take_urgent_frame();
        let _ = self.host.app.rt_mut().take_hold_frame();
        self.host.ensure_edr_observer();
        crate::marks::mark_once(&FIRST_LAYOUT, "frame.first.layout");
        StepInfo {
            runtime_animating: animating,
            animating,
            dt,
            update_ms: 0.0,
            presents_at: None,
        }
    }

    fn sync_after_step(&mut self, info: &mut StepInfo) {
        self.backend
            .before_sync_platform(self.host, &mut self.state, info);
        let now = self.now.unwrap_or_else(crate::time::now);
        info.update_ms = now.elapsed().as_secs_f64() * 1000.0;
        let menu = self.host.effective_menu_scheme();
        let h = &mut *self.host;
        let Some(l) = h.win.as_mut() else {
            return;
        };
        sync_platform_core(
            l,
            h.app.rt_mut(),
            &mut h.secure_input,
            &mut h.ime,
            h.ime_waits,
            &h.clipboard,
            menu,
        );
        self.backend.after_sync_platform(self.host, info);
    }

    fn prepare_render(&mut self, _: (), _: &mut StepInfo) -> RenderPrep<PreparedFrame> {
        self.backend.prepare_render(self.host, &mut self.state)
    }

    fn render(&mut self, prepared: &mut PreparedFrame, _: &StepInfo) -> bool {
        self.backend.render(self.host, &mut self.state, prepared)
    }

    fn submit_and_present(&mut self, prepared: PreparedFrame, info: &StepInfo) -> Instant {
        self.encoded = self.host.frame_reports.stamp();
        crate::window::frame_presented();
        if let Some(plan) = prepared.as_ref() {
            let rt = self.host.app.rt_mut();
            rt.record_presented_damage_u32(&plan.present_rects);
            if B::RECORD_AFTER_PRESENTED {
                let ids = rt.take_after_presented();
                self.host
                    .record_window_presented(ids, Some(WaitKind::NextTurn { ready: false }));
            }
        }
        if prepared.is_some()
            && let Some(l) = self.host.win.as_mut()
        {
            crate::marks::mark_once(&FIRST_CPU, "frame.first.cpu");
            if !l.first_frame.ready() {
                l.first_frame.gpu_done();
            }
            self.backend.on_presented_win(l, &self.state);
            if self.host.app.rt().has_pending_subtree_captures() {
                let rt = self.host.app.rt_mut();
                let requests = rt.take_subtree_captures();
                let mut painter = B::painter_of(l);
                for (id, key) in requests {
                    let res = match painter.as_deref_mut() {
                        Some(p) => p.capture_subtree_core(rt, &key),
                        None => rt.capture_subtree_pixels_core(&key),
                    };
                    rt.resolve_subtree_capture(id, res);
                }
                l.request_redraw();
            }
        }
        self.backend.after_submit(self.host, info);
        crate::time::now()
    }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (Some(&mut self.host.clock), self.host.app.rt_mut())
    }

    fn settle(&mut self, submitted: Instant, info: &StepInfo) {
        let now = self.now.unwrap_or(submitted);
        if B::METER_WHEN_HIDDEN || !self.state.hidden {
            self.host.meter.presented();
        }
        if !self.state.hidden {
            self.host.note_desktop_frame_presented(now, submitted);
        }
        crate::haptics::flush_live(self.host.app.rt_mut(), false);
        self.state.frame_scope.end();
        let counts = settle_cache_counts(self.state.ran_loop_step, self.host.app.rt());
        self.host.frame_reports.set_cache_counts(counts);
        crate::window::host::draw::emit_fast_paths_if_observed(
            &self.host.frame_reports,
            self.encoded,
            self.host.app.rt(),
            None,
        );
        let hidden = B::REPORT_HIDDEN && self.state.hidden;
        self.host.frame_reports.drawn_with_present(
            self.encoded,
            self.encoded,
            None,
            now,
            info.update_ms,
            hidden,
        );
        self.host.app.inspect_frame();
        let (animating, rests) = self.backend.settle_flags(self.host, &self.state, info);
        let Some(l) = self.host.win.as_mut() else {
            return;
        };
        let next_tick = l.next_tick(now).filter(|_| !self.state.hidden);
        let rt = self.host.app.rt();
        self.host.idle = Presented::settle_core(
            &mut l.presented,
            rt,
            &l.config,
            animating,
            next_tick,
            rests,
            false,
        );
        note_cpu_frame_rest(
            &mut self.host.rest,
            self.state.hidden,
            self.state.presented,
            now,
            rest::low_memory(),
        );
        self.backend.after_settle(self.host, &self.state, now);
        if B::LATCH_POST_FRAME && !self.state.hidden && !self.state.resizing {
            self.host.latch_post_frame_requests(now);
        }
    }
}

/// Notifies the window's rest state machine once when a visible CPU frame actually presented
/// pixels to the display, skipping hidden ticks, failed paints, blocked slots, and idle no-ops.
pub(in crate::window) fn note_cpu_frame_rest(
    rest_state: &mut Rest,
    hidden: bool,
    presented: bool,
    now: Instant,
    low: bool,
) -> bool {
    if !hidden && presented {
        for _effect in rest::step(rest_state, RestEvent::Drew { now, low }) {
            debug_assert!(false, "RestEvent::Drew must not emit rest effects");
        }
        true
    } else {
        false
    }
}

/// Per-frame target dimensions and policy switches for [`paint_cpu_buffer`].
#[derive(Clone, Copy)]
pub(in crate::window) struct CpuPaintOpts {
    pub(in crate::window) size: (u32, u32),
    pub(in crate::window) has_comp: bool,
    pub(in crate::window) sync_resident_caches: bool,
    pub(in crate::window) report_degraded_blocker: bool,
}

/// Outcome of painting one CPU frame into a target buffer.
pub(in crate::window) enum CpuPaintOutcome {
    Exact(CpuPresentPlan),
    Degraded {
        plan: CpuPresentPlan,
        why: NeedsGpu,
        cause_idx: Option<usize>,
    },
    NeedsGpu {
        why: NeedsGpu,
        cause_idx: Option<usize>,
    },
}

/// Clears stale `El::cache()` residency entries when installing a fresh empty [`CpuPainter`]
/// (for example when reopening a dropped hidden launcher window) and invalidates `rt` if any
/// entries were present so cached subtrees never elide against an empty painter.
pub(in crate::window) fn clear_stale_resident_caches(rt: &mut RuntimeCore) {
    if !rt.text.atlas.resident_caches.is_empty() {
        rt.text.atlas.resident_caches.clear();
        rt.invalidate();
    }
}

/// Fills queued CPU glyph/icon masks (timed under `GlyphAtlas` when pending) and marks
/// `frame.first.masks` once.
pub(in crate::window) fn fill_cpu_masks(painter: &mut CpuPainter, rt: &mut RuntimeCore) {
    if rt.text.atlas.has_pending_fills() {
        let _guard = StageGuard::enter(FrameStage::GlyphAtlas);
        painter.fill_masks(&mut rt.text.atlas);
    }
    crate::marks::mark_once(&FIRST_MASKS, "frame.first.masks");
}

/// Records `frame.first.painted` once per process.
pub(in crate::window) fn mark_first_paint() {
    crate::marks::mark_once(&FIRST_PAINT, "frame.first.painted");
}

/// Paints `rt`'s current scene into `(bytes, stride)`, retrying in degraded mode when
/// `allow_degraded` permits it, syncing resident caches, running `post_paint`, and fulfilling
/// pending CPU frame captures.
pub(in crate::window) fn paint_cpu_buffer(
    painter: &mut CpuPainter,
    rt: &mut RuntimeCore,
    frame_capture: &CaptureClient,
    (bytes, stride): (&mut [u8], usize),
    opts: CpuPaintOpts,
    allow_degraded: impl FnOnce(NeedsGpu) -> bool,
    post_paint: impl FnOnce(&mut [u8], usize, &[[u32; 4]]),
) -> CpuPaintOutcome {
    let (w, h) = opts.size;
    let painted = {
        let (inst, atlas, imgs) = (&rt.instances, &rt.text.atlas, &rt.images);
        let scene = Scene::new(inst, atlas, imgs, opts.size, rt.clear_color_for([w as f32, h as f32]))
            .lcd(!rt.transparent && atlas.lcd)
            .srgb_blend(rt.srgb_blend())
            .fade_stops(rt.fade_stops())
            .backdrop_filters(rt.backdrop_filters())
            .native_surfaces(!rt.surfaces.is_empty())
            .compositor(opts.has_comp)
            .font_smoothing(rt.font_smoothing());
        let first = {
            let _encode = StageGuard::enter(FrameStage::Encode);
            painter.paint(&scene, &mut Target::with_stride(bytes, w, h, stride))
        };
        match first {
            Ok(p) => Ok((p, None)),
            Err(why) => {
                let mut report = if why.is_cosmetic_modifier()
                    && let Some(hard) = scene.hard_needs_gpu_cause()
                {
                    hard
                } else {
                    (why, scene.needs_gpu_cause().and_then(|(_, i)| i))
                };
                if allow_degraded(report.0) {
                    let deg = scene.degraded(true);
                    match painter.paint(&deg, &mut Target::with_stride(bytes, w, h, stride)) {
                        Ok(p) => Ok((p, Some(report))),
                        Err(blk) => {
                            if opts.report_degraded_blocker {
                                report = (blk, deg.blocking_needs_gpu_cause().and_then(|(_, i)| i));
                            }
                            Err(report)
                        }
                    }
                } else {
                    Err(report)
                }
            }
        }
    };
    let (plan, degraded) = match painted {
        Ok((p, deg)) => (CpuPresentPlan::from_painted(painter, p, opts.size, stride), deg),
        Err((why, cause_idx)) => return CpuPaintOutcome::NeedsGpu { why, cause_idx },
    };
    if opts.sync_resident_caches {
        painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
    }
    post_paint(bytes, stride, &plan.present_rects);
    let captures = rt.take_frame_captures();
    if !captures.is_empty() {
        let send = &mut |id, res| frame_capture.send(id, res);
        crate::frame::capture::capture_cpu_buffer(
            bytes,
            opts.size,
            stride,
            rt.env.scale,
            captures,
            send,
        );
    }
    match degraded {
        None => {
            mark_first_paint();
            CpuPaintOutcome::Exact(plan)
        }
        Some((why, cause_idx)) => CpuPaintOutcome::Degraded {
            plan,
            why,
            cause_idx,
        },
    }
}

/// Fills queued CPU masks, acquires a [`crate::platform::cpu_frames::Frames`] canvas, and paints
/// into it via [`paint_cpu_buffer`]. Returns `Ok((plan, kept, degraded))`, `Err(None)` if no
/// buffer was available, or `Err(Some((why, cause_idx)))` on a blocking `NeedsGpu`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::window) fn paint_cpu_frames(
    frames: &mut crate::platform::cpu_frames::Frames,
    painter: &mut CpuPainter,
    rt: &mut RuntimeCore,
    frame_capture: &CaptureClient,
    opts: CpuPaintOpts,
    allow_degraded: impl FnOnce(NeedsGpu) -> bool,
    post_paint: impl FnOnce(&mut [u8], usize, &[[u32; 4]]),
) -> Result<(CpuPresentPlan, bool, Option<(NeedsGpu, Option<usize>)>), Option<(NeedsGpu, Option<usize>)>> {
    fill_cpu_masks(painter, rt);
    let canvas = frames.begin(opts.size).ok_or(None)?;
    if !canvas.kept {
        painter.forget();
    }
    let (kept, stride) = (canvas.kept, canvas.stride);
    let tgt = (&mut *canvas.bytes, stride);
    match paint_cpu_buffer(
        painter,
        rt,
        frame_capture,
        tgt,
        opts,
        allow_degraded,
        post_paint,
    ) {
        CpuPaintOutcome::Exact(plan) => Ok((plan, kept, None)),
        CpuPaintOutcome::Degraded { plan, why, cause_idx } => Ok((plan, kept, Some((why, cause_idx)))),
        CpuPaintOutcome::NeedsGpu { why, cause_idx } => Err(Some((why, cause_idx))),
    }
}

/// Resolves the keyed element path for `(why, cause_idx)` and records `cpu_first.needs_gpu`.
pub(in crate::window) fn log_needs_gpu(
    rt: &RuntimeCore,
    why: NeedsGpu,
    cause_idx: Option<usize>,
    first_frame: bool,
    waits_for_gpu: bool,
) {
    let element = rt.needs_gpu_element_label(why, cause_idx);
    super::record_needs_gpu(why, element.as_deref(), first_frame, waits_for_gpu);
}

/// Schedules a timer backoff matching `win`'s monitor refresh interval (default 60 Hz).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::window) fn backoff_to_refresh(win: &mut Win) {
    let mon = win.window.current_monitor();
    let mhz = mon.and_then(|m| m.refresh_rate_millihertz());
    let next = crate::time::now() + super::monitor_frame_interval(mhz);
    win.backoff_step(BackoffEvent::At(next));
}

/// Initial window-scoped [`RenderTier`](crate::RenderTier) when opening a window on
/// `CpuPainter`: settled [`RenderTier::SoftwareCpu`](crate::RenderTier::SoftwareCpu) when no
/// background GPU handover will run (`!handover_possible`, `CpuFirst::Only`, or permanent GPU
/// startup failure), and `None` (pending) while `CpuFirst::Auto` or `CpuFirst::Gpu` awaits its
/// background GPU handover.
#[inline]
pub(in crate::window) const fn initial_cpu_render_tier(
    mode: crate::CpuFirst,
    gpu_failed: bool,
    handover_possible: bool,
) -> Option<crate::RenderTier> {
    if !handover_possible || gpu_failed || matches!(mode, crate::CpuFirst::Only) {
        Some(crate::RenderTier::SoftwareCpu)
    } else {
        None
    }
}

/// Parameters for [`install_cpu_win`].
pub(in crate::window) struct CpuWinInit {
    pub(in crate::window) size: (u32, u32),
    pub(in crate::window) scale: f32,
    pub(in crate::window) usage: wgpu::TextureUsages,
    pub(in crate::window) has_alpha: bool,
    pub(in crate::window) visible: bool,
    pub(in crate::window) settle_reveal: bool,
    pub(in crate::window) launcher: bool,
    pub(in crate::window) render_tier: Option<crate::RenderTier>,
}

/// Initializes runtime/host CPU-first state and installs `host.win` for a newly opened window.
pub(in crate::window) fn install_cpu_win(
    host: &mut Host,
    window: Arc<Window>,
    a11y: Option<crate::a11y::Adapter>,
    native: Native,
    init: CpuWinInit,
) {
    {
        let rt = host.app.rt_mut();
        let dark = crate::platform::preferences::window_dark(&window, host.args.theme.as_deref());
        rt.set_system_dark(dark);
        let (w, h) = (
            init.size.0 as f32 / init.scale,
            init.size.1 as f32 / init.scale,
        );
        rt.set_viewport((w, h), init.scale);
        rt.set_renderer_kind(crate::RendererKind::Cpu);
        rt.set_render_tier(init.render_tier);
        clear_stale_resident_caches(rt);
        if init.settle_reveal {
            rt.settle_reveal();
        }
    }
    host.shown = true;
    if init.visible {
        host.life.show();
    }
    host.idle = true;
    host.app.set_live_visible(init.visible);
    *crate::sync::lock_unpoisoned(&host.native_handle.native.window) = Arc::downgrade(&window);
    #[cfg(target_os = "linux")]
    if let Some(app_id) = host.app_id.as_deref() {
        crate::taskbar::linux::register_window_app_id(u64::from(window.id()), app_id);
    }
    let nh = &host.native_handle.native;
    nh.number.store(
        native_window_number(&window).unwrap_or(0),
        Ordering::Release,
    );
    nh.concealed.store(false, Ordering::Release);
    let alpha_mode = if init.has_alpha {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else {
        wgpu::CompositeAlphaMode::Opaque
    };
    let config = wgpu::SurfaceConfiguration {
        usage: init.usage,
        format: wgpu::TextureFormat::Bgra8Unorm,
        width: init.size.0,
        height: init.size.1,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: FRAME_LATENCY,
        alpha_mode,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let mut first_frame = FirstFrame::opened(crate::time::now());
    if init.launcher {
        first_frame.prepare(crate::time::now());
    }
    host.win = Some(Win {
        a11y,
        native,
        first_frame,
        surface: None,
        config,
        surface_ok: true,
        swap_generation: 0,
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
        #[cfg(target_os = "windows")]
        covered_draw: CoveredDraw::Current,
        redraw: std::cell::Cell::new(Redraw::Idle),
        display_hz: std::cell::Cell::default(),
    });
}

/// Syncs inner size, viewport, screen origin, and initial focus/frame-cap after `announce_created`
/// on Windows and Linux CPU-first windows.
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub(in crate::window) fn sync_cpu_win_after_create(host: &mut Host, notify_focus: bool) {
    if let Some(w) = host.win.as_mut() {
        let size = w.window.inner_size();
        let scale = w.window.scale_factor() as f32;
        let rt = host.app.rt_mut();
        if size.width > 0 && size.height > 0 {
            w.resize_surface(None, size, &mut host.meter);
            let (cw, ch) = (w.config.width as f32, w.config.height as f32);
            rt.set_viewport((cw / scale, ch / scale), scale);
        }
        sync_screen_origin_core(rt, &w.window);
        let focused = w.window.has_focus();
        host.pacing_config.focused = focused;
        w.set_frame_cap(host.pacing_config.frame_cap());
        if notify_focus && focused {
            host.app.window_focus(true);
        }
    }
}

static FIRST_CPU: AtomicBool = AtomicBool::new(false);
static FIRST_LAYOUT: AtomicBool = AtomicBool::new(false);
static FIRST_MASKS: AtomicBool = AtomicBool::new(false);
static FIRST_PAINT: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
#[path = "frame_host_tests.rs"]
mod tests;
