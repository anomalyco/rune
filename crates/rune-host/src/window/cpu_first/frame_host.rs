//! Shared CPU-first `FrameHost` driver, mask/paint/capture prep, startup telemetry, and window setup
//! across Windows, Linux, and macOS.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use winit::window::Window;

use super::gate::{
    CpuLoopStepGuard, evaluate_cpu_gate, restore_cpu_live_visible, settle_cache_counts,
    try_cpu_loop_step,
};
use crate::frame::after_presented::WaitKind;
use crate::frame::capture::CaptureClient;
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire, FrameHost, Gate, RenderPrep, StepInfo};
use crate::frame::stage::{FrameStage, FrameStageScope, StageGuard};
use crate::render::cpu_boot::{
    CpuPainter, NeedsGpu, Painted, Scene, ScrollBlit, Target, UploadPlan,
};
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
#[doc(hidden)] pub struct CpuFrameState {
    #[doc(hidden)] pub resizing: bool,
    #[doc(hidden)] pub owed: bool,
    #[doc(hidden)] pub hidden: bool,
    /// Set by [`CpuFrameBackend::render`] only when pixels actually reached the display.
    #[doc(hidden)] pub presented: bool,
    #[doc(hidden)] pub frame_decision: FrameDecision,
    #[doc(hidden)] pub ran_loop_step: bool,
    #[doc(hidden)] pub dt: f64,
    #[doc(hidden)] pub update_ms: f64,
    #[doc(hidden)] pub frame_scope: FrameStageScope,
}

impl CpuFrameState {
    #[doc(hidden)] pub fn skip_covered(&mut self, host: &mut Host) -> Gate {
        self.frame_scope.end();
        host.covered_frame();
        Gate::Skip
    }

    #[doc(hidden)] pub fn finish_gate(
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
        let win = host.win.as_ref();
        restore_cpu_live_visible(host.app.as_mut(), hidden, host.life, || win.is_some_and(Win::minimized));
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
#[doc(hidden)] pub struct CpuPresentPlan {
    #[doc(hidden)] pub blit: Option<ScrollBlit>,
    #[doc(hidden)] pub uploads: Vec<[u32; 4]>,
    #[doc(hidden)] pub present_rects: Vec<[u32; 4]>,
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub stride: usize,
}

impl CpuPresentPlan {
    fn from_painted(
        painter: &CpuPainter,
        painted: Painted,
        size: (u32, u32),
        stride: usize,
    ) -> Self {
        let plan = painter.upload_plan_for(&painted, size, stride);
        let blit = plan.blit;
        let uploads = if blit.is_some() {
            plan.uploads.to_vec()
        } else {
            Vec::new()
        };
        Self {
            blit,
            uploads,
            present_rects: painted.rects,
            size,
            stride,
        }
    }

    /// Borrowed [`UploadPlan`] re-validated against the presenter's current `(size, stride)`.
    /// Falls back cleanly to no scroll-copy blit if dimensions or stride no longer match.
    #[doc(hidden)] pub fn upload_plan(&self, size: (u32, u32), stride: usize) -> UploadPlan<'_> {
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
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.present_rects.is_empty()
    }

    /// Clears the scroll-copy blit hint when a post-paint hook (such as rounded CSD corner
    /// clearing) alters pixels outside the painter's tile model, preserving `present_rects`.
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn clear_scroll_blit(&mut self) {
        self.blit = None;
        self.uploads.clear();
    }
}

#[doc(hidden)] pub type PreparedFrame = Option<CpuPresentPlan>;

/// Platform-specific hooks for the shared CPU-first [`FrameHost`] driver.
#[doc(hidden)] pub trait CpuFrameBackend {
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
    ) {
    }
    fn after_sync_platform(&mut self, _host: &mut Host, _info: &StepInfo) {}
    fn prepare_render(&mut self, h: &mut Host, s: &mut CpuFrameState) -> RenderPrep<PreparedFrame>;
    fn render(&mut self, h: &mut Host, s: &mut CpuFrameState, p: &mut PreparedFrame) -> bool;
    fn on_presented_win(&mut self, _win: &mut Win, _state: &CpuFrameState) {}
    fn unchanged(&self) -> bool {
        false
    }
    fn after_presented_ready(&self, _state: &CpuFrameState) -> bool {
        true
    }
    fn painter_of(win: &mut Win) -> Option<&mut CpuPainter>;
    fn after_submit(&mut self, _host: &mut Host, _info: &StepInfo) {}
    fn settle_flags(&self, host: &Host, state: &CpuFrameState, info: &StepInfo) -> (bool, bool);
    fn after_settle(&mut self, host: &mut Host, state: &CpuFrameState, now: Instant);
}

#[derive(Clone, Copy)]
struct CpuFramePolicy {
    step_when_hidden: bool,
    record_after_presented: bool,
    meter_when_hidden: bool,
    report_hidden: bool,
    latch_post_frame: bool,
    painter_of: fn(&mut Win) -> Option<&mut CpuPainter>,
}

// `CpuFrameBackend` has associated constants and receiverless `painter_of`, so erase its methods here.
trait DynCpuFrameBackend {
    fn gate(&mut self, host: &mut Host, state: &mut CpuFrameState) -> Gate;
    fn advance_runtime(&mut self, h: &mut Host, s: &CpuFrameState, now: Instant) -> (bool, f64);
    fn before_sync_platform(&mut self, host: &mut Host, state: &mut CpuFrameState, info: &mut StepInfo);
    fn after_sync_platform(&mut self, host: &mut Host, info: &StepInfo);
    fn prepare_render(&mut self, h: &mut Host, s: &mut CpuFrameState) -> RenderPrep<PreparedFrame>;
    fn render(&mut self, h: &mut Host, s: &mut CpuFrameState, p: &mut PreparedFrame) -> bool;
    fn on_presented_win(&mut self, win: &mut Win, state: &CpuFrameState);
    fn unchanged(&self) -> bool;
    fn after_presented_ready(&self, state: &CpuFrameState) -> bool;
    fn after_submit(&mut self, host: &mut Host, info: &StepInfo);
    fn settle_flags(&self, host: &Host, state: &CpuFrameState, info: &StepInfo) -> (bool, bool);
    fn after_settle(&mut self, host: &mut Host, state: &CpuFrameState, now: Instant);
}

const _: Option<&dyn DynCpuFrameBackend> = None;

impl<B: CpuFrameBackend> DynCpuFrameBackend for B {
    fn gate(&mut self, host: &mut Host, state: &mut CpuFrameState) -> Gate { CpuFrameBackend::gate(self, host, state) }
    fn advance_runtime(&mut self, h: &mut Host, s: &CpuFrameState, now: Instant) -> (bool, f64) { CpuFrameBackend::advance_runtime(self, h, s, now) }
    fn before_sync_platform(&mut self, host: &mut Host, state: &mut CpuFrameState, info: &mut StepInfo) { CpuFrameBackend::before_sync_platform(self, host, state, info) }
    fn after_sync_platform(&mut self, host: &mut Host, info: &StepInfo) { CpuFrameBackend::after_sync_platform(self, host, info) }
    fn prepare_render(&mut self, h: &mut Host, s: &mut CpuFrameState) -> RenderPrep<PreparedFrame> { CpuFrameBackend::prepare_render(self, h, s) }
    fn render(&mut self, h: &mut Host, s: &mut CpuFrameState, p: &mut PreparedFrame) -> bool { CpuFrameBackend::render(self, h, s, p) }
    fn on_presented_win(&mut self, win: &mut Win, state: &CpuFrameState) { CpuFrameBackend::on_presented_win(self, win, state) }
    fn unchanged(&self) -> bool { CpuFrameBackend::unchanged(self) }
    fn after_presented_ready(&self, state: &CpuFrameState) -> bool { CpuFrameBackend::after_presented_ready(self, state) }
    fn after_submit(&mut self, host: &mut Host, info: &StepInfo) { CpuFrameBackend::after_submit(self, host, info) }
    fn settle_flags(&self, host: &Host, state: &CpuFrameState, info: &StepInfo) -> (bool, bool) { CpuFrameBackend::settle_flags(self, host, state, info) }
    fn after_settle(&mut self, host: &mut Host, state: &CpuFrameState, now: Instant) { CpuFrameBackend::after_settle(self, host, state, now) }
}

/// Runs one CPU-first frame on `host` through [`host_step::run`] using `backend`.
#[inline]
#[doc(hidden)] pub fn run_cpu_frame<B: CpuFrameBackend>(
    host: &mut Host,
    resizing: bool,
    mut backend: B,
) {
    let policy = CpuFramePolicy {
        step_when_hidden: B::STEP_WHEN_HIDDEN, record_after_presented: B::RECORD_AFTER_PRESENTED,
        meter_when_hidden: B::METER_WHEN_HIDDEN, report_hidden: B::REPORT_HIDDEN,
        latch_post_frame: B::LATCH_POST_FRAME, painter_of: B::painter_of,
    };
    run_cpu_frame_dyn(host, resizing, &mut backend, policy);
}

#[inline(never)]
fn run_cpu_frame_dyn(
    host: &mut Host,
    resizing: bool,
    backend: &mut dyn DynCpuFrameBackend,
    policy: CpuFramePolicy,
) {
    host.reset_frame_hold();
    let frame_scope = host.observability.enter_frame(&mut host.frame_reports);
    let saved_attempt = frame_scope.saved_attempt();
    let state = CpuFrameState {
        resizing, owed: false, hidden: false, presented: false,
        frame_decision: FrameDecision::Full, ran_loop_step: false,
        dt: 0.0, update_ms: 0.0, frame_scope,
    };
    let mut frame = CpuFrame { host, state, now: None, encoded: None, backend, policy };
    host_step::run(&mut frame);
    frame.host.frame_reports.end_attempt(saved_attempt);
}

struct CpuFrame<'a, 'b, 'c> {
    host: &'a mut Host,
    state: CpuFrameState,
    now: Option<Instant>,
    encoded: Option<Instant>,
    backend: &'b mut (dyn DynCpuFrameBackend + 'c),
    policy: CpuFramePolicy,
}

impl FrameHost for CpuFrame<'_, '_, '_> {
    type Drawable = ();
    type Prepared = PreparedFrame;

    fn gate(&mut self) -> Gate { self.backend.gate(self.host, &mut self.state) }

    fn before_acquire(&mut self) {
        if (self.policy.step_when_hidden || !self.state.hidden) && !self.state.resizing {
            self.host.step_frame(crate::time::now());
        }
        let Some(l) = self.host.win.as_mut() else { return };
        l.backoff_step(BackoffEvent::Lapsed);
        l.backoff_step(BackoffEvent::Presented);
        if self.host.frame_reports.wanted() {
            self.host.frame_reports.set_refresh(l.cached_display_hz());
        }
    }

    fn acquire(&mut self) -> Acquire<()> { Acquire::Ready(()) }

    #[inline(never)]
    fn step_runtime(&mut self) -> StepInfo {
        let _runtime = StageGuard::enter(FrameStage::Runtime);
        self.host.frame_reports.latch_input();
        let now = crate::time::now();
        self.now = Some(now);
        if self.host.flush_edr_for_frame() {
            self.state.frame_decision = FrameDecision::Full;
        }
        let guard = CpuLoopStepGuard {
            hidden: self.state.hidden,
            resizing: self.state.resizing,
            virtual_clock: self.host.virtual_clock_enabled() || self.host.has_pending_virtual_dt(),
            app_wake_pending: self.host.app_woken.is_pending(),
        };
        let (animating, dt) = if let Some(stepped) = try_cpu_loop_step(
            self.state.frame_decision, guard, &mut self.host.clock, self.host.app.rt_mut(), now,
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
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
    }

    fn sync_after_step(&mut self, info: &mut StepInfo) {
        self.backend.before_sync_platform(self.host, &mut self.state, info);
        let now = self.now.unwrap_or_else(crate::time::now);
        info.update_ms = now.elapsed().as_secs_f64() * 1000.0;
        let menu = self.host.effective_menu_scheme();
        let h = &mut *self.host;
        let Some(l) = h.win.as_mut() else { return };
        sync_platform_core(l, h.app.rt_mut(), &mut h.secure_input, &mut h.ime, h.ime_waits, &h.clipboard, menu);
        self.backend.after_sync_platform(self.host, info);
    }

    fn prepare_render(&mut self, _: (), info: &mut StepInfo) -> RenderPrep<PreparedFrame> {
        (self.state.dt, self.state.update_ms) = (info.dt, info.update_ms);
        self.backend.prepare_render(self.host, &mut self.state)
    }

    fn render(&mut self, prepared: &mut PreparedFrame, _: &StepInfo) -> bool {
        self.backend.render(self.host, &mut self.state, prepared)
    }

    #[inline(never)]
    fn submit_and_present(&mut self, prepared: PreparedFrame, info: &StepInfo) -> Instant {
        self.encoded = self.host.frame_reports.stamp();
        if !self.backend.unchanged() {
            crate::window::frame_presented_for(self.host.app.rt().text.async_fallbacks_unresolved());
        }
        if let Some(plan) = prepared.as_ref() {
            let rt = self.host.app.rt_mut();
            rt.record_presented_damage_u32(&plan.present_rects);
            if self.policy.record_after_presented && self.backend.after_presented_ready(&self.state) {
                let ids = rt.take_after_presented();
                self.host.record_window_presented(ids, Some(WaitKind::NextTurn { ready: false }));
            }
        }
        if prepared.is_some() && let Some(l) = self.host.win.as_mut() {
            crate::marks::mark_once(&FIRST_CPU, "frame.first.cpu");
            if !l.first_frame.ready() { l.first_frame.gpu_done(); }
            self.backend.on_presented_win(l, &self.state);
            if self.host.app.rt().has_pending_subtree_captures() {
                let rt = self.host.app.rt_mut();
                let requests = rt.take_subtree_captures();
                let detached = rt.take_detached_captures();
                let mut painter = (self.policy.painter_of)(l);
                for (id, key, options) in requests {
                    let res = match (painter.as_deref_mut(), options) {
                        (Some(p), Some(o)) => p.capture_subtree_with_core(rt, &key, o),
                        (Some(p), None) => p.capture_subtree_core(rt, &key),
                        (None, Some(o)) => rt.capture_subtree_pixels_with_core(&key, o),
                        (None, None) => rt.capture_subtree_pixels_core(&key),
                    };
                    rt.resolve_subtree_capture(id, res);
                }
                for (id, root, size, opts) in detached {
                    let res = match painter.as_deref_mut() {
                        Some(p) => p.capture_el_with_core(rt, *root, size, opts),
                        None => rt.capture_el_pixels_with_core(*root, size, opts),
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

    #[inline(never)]
    fn settle(&mut self, submitted: Instant, info: &StepInfo) {
        let now = self.now.unwrap_or(submitted);
        let unchanged = self.backend.unchanged();
        if !unchanged && (self.policy.meter_when_hidden || !self.state.hidden) {
            self.host.meter.presented();
        }
        if !unchanged && !self.state.hidden {
            self.host.note_desktop_frame_presented(now, submitted);
            #[cfg(not(target_arch = "wasm32"))]
            if self.state.presented {
                crate::platform::ready_signal::note_ready(crate::platform::ready_signal::ReadySource::Presented);
            }
        }
        crate::haptics::flush_live(self.host.app.rt_mut(), false);
        self.state.frame_scope.end();
        if unchanged {
            self.host.frame_reports.unchanged(None);
            self.host.a11y_turn.note_unchanged();
        } else {
            let counts = settle_cache_counts(self.state.ran_loop_step, self.host.app.rt());
            self.host.frame_reports.set_cache_counts(counts);
            crate::window::host::draw::emit_fast_paths_if_observed(
                &self.host.frame_reports, self.encoded, self.host.app.rt(), None,
            );
            let hidden = self.policy.report_hidden && self.state.hidden;
            let frame_seq = self.host.frame_reports.drawn_with_present(
                self.encoded, self.encoded, None, now, info.update_ms, hidden,
            );
            self.host.a11y_turn.note_drawn(frame_seq);
            self.host.app.inspect_frame();
        }
        let (mut animating, rests) = self.backend.settle_flags(self.host, &self.state, info);
        if self.host.app.has_compositor() && self.host.app.compositor_supports_cpu() {
            animating |= self.host.app.compositor_animating();
        }
        let Some(l) = self.host.win.as_mut() else { return };
        let next_tick = l.next_tick(now).filter(|_| !self.state.hidden);
        let rt = self.host.app.rt();
        self.host.idle = Presented::settle_with_policy(
            &mut l.presented, rt, &l.config, crate::window::surface::PresentedSurface::default(),
            animating, next_tick, rests, false, cfg!(target_os = "macos"),
        );
        #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
        let drew = note_cpu_frame_rest_with_delay(
            &mut self.host.rest, self.state.hidden, self.state.presented,
            now, rest::low_memory(), self.host.rest_after,
        );
        #[cfg(target_os = "macos")]
        if drew { rest::note_active_frame_at(now); }
        self.backend.after_settle(self.host, &self.state, now);
        if self.policy.latch_post_frame && !self.state.hidden && !self.state.resizing {
            self.host.latch_post_frame_requests(now);
        }
        self.host.apply_post_frame_cold_trim();
    }
}

/// Notifies the window's rest state machine once when a visible CPU frame actually presented
/// pixels to the display, skipping hidden ticks, failed paints, blocked slots, and idle no-ops.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn note_cpu_frame_rest(
    rest_state: &mut Rest,
    hidden: bool,
    presented: bool,
    now: Instant,
    low: bool,
) -> bool {
    note_cpu_frame_rest_with_delay(rest_state, hidden, presented, now, low, rest::REST_AFTER)
}

/// Like `note_cpu_frame_rest`, using the window's configured `rest_after` idle delay.
#[doc(hidden)] pub fn note_cpu_frame_rest_with_delay(
    rest_state: &mut Rest,
    hidden: bool,
    presented: bool,
    now: Instant,
    low: bool,
    rest_after: std::time::Duration,
) -> bool {
    if !hidden && presented {
        for _effect in rest::step_with_delay(rest_state, RestEvent::Drew { now, low }, rest_after) {
            debug_assert!(false, "RestEvent::Drew must not emit rest effects");
        }
        true
    } else {
        false
    }
}

/// Per-frame target dimensions and policy switches for [`paint_cpu_buffer`].
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CpuPaintOpts {
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub dt: f64,
    #[doc(hidden)] pub update_ms: f64,
    #[doc(hidden)] pub sync_resident_caches: bool,
    #[doc(hidden)] pub report_degraded_blocker: bool,
}

/// Outcome of painting one CPU frame into a target buffer.
#[doc(hidden)] pub enum CpuPaintOutcome {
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
#[doc(hidden)] pub fn clear_stale_resident_caches(rt: &mut RuntimeCore) {
    if !rt.text.atlas.resident_caches.is_empty() {
        rt.text.atlas.resident_caches.clear();
        rt.invalidate();
    }
}

/// Fills queued CPU glyph/icon masks (timed under `GlyphAtlas` when pending) and marks
/// `frame.first.masks` once.
#[doc(hidden)] pub fn fill_cpu_masks(painter: &mut CpuPainter, rt: &mut RuntimeCore) {
    if rt.text.atlas.has_pending_fills() {
        let _guard = StageGuard::enter(FrameStage::GlyphAtlas);
        painter.fill_masks(&mut rt.text.atlas);
    }
    crate::marks::mark_once(&FIRST_MASKS, "frame.first.masks");
}

/// Records `frame.first.painted` once per process.
#[doc(hidden)] pub fn mark_first_paint() {
    crate::marks::mark_once(&FIRST_PAINT, "frame.first.painted");
}

fn build_cpu_scene(rt: &RuntimeCore, size: (u32, u32), has_gpu_only_comp: bool) -> Scene<'_> {
    let atlas = &rt.text.atlas;
    let clear = rt.clear_color_for([size.0 as f32, size.1 as f32]);
    let mut scene = Scene::new(&rt.instances, atlas, &rt.images, size, clear)
        .lcd(!rt.transparent && atlas.lcd)
        .srgb_blend(rt.srgb_blend())
        .dither(rt.dither())
        .fade_stops(rt.fade_stops())
        .backdrop_filters(rt.backdrop_filters()).layer_render_effects(rt.layer_render_effects())
        .effect_backdrops(rt.effect_backdrops())
        .native_surfaces(!rt.surfaces.is_empty())
        .compositor(has_gpu_only_comp)
        .font_smoothing(rt.font_smoothing());
    let spatial_nodes = rt.spatial_nodes();
    if !spatial_nodes.is_empty() { scene = scene.spatial_nodes(spatial_nodes); }
    scene
}

fn resolve_cpu_needs_gpu(why: NeedsGpu, scene: &Scene<'_>) -> (NeedsGpu, Option<usize>) {
    if why.is_cosmetic_modifier() && let Some(hard) = scene.hard_needs_gpu_cause() {
        hard
    } else {
        (why, scene.needs_gpu_cause().filter(|(w, _)| *w == why).and_then(|(_, i)| i))
    }
}

/// Paints `rt`'s current scene into `(bytes, stride)`, retrying in degraded mode when
/// `allow_degraded` permits it, syncing resident caches, running `post_paint`, and fulfilling
/// pending CPU frame captures.
#[doc(hidden)] pub fn paint_cpu_buffer(
    painter: &mut CpuPainter,
    app: &mut dyn crate::window::host::WindowApp,
    frame_capture: &CaptureClient,
    (bytes, stride): (&mut [u8], usize),
    opts: CpuPaintOpts,
    allow_degraded: impl FnOnce(NeedsGpu) -> bool,
    post_paint: impl FnOnce(&mut [u8], usize, &[[u32; 4]]),
) -> CpuPaintOutcome {
    let (w, h) = opts.size;
    let has_comp = app.has_compositor();
    let cpu_comp = has_comp && app.compositor_supports_cpu();
    let painted = if cpu_comp {
        let lcd = {
            let rt = app.rt();
            !rt.transparent && rt.text.atlas.lcd
        };
        let first = {
            let _encode = StageGuard::enter(FrameStage::Encode);
            app.render_cpu_compositor(crate::frame::compositor::CpuCompositorArgs {
                painter,
                pixels: bytes,
                size: opts.size,
                stride,
                lcd,
                degraded: false,
                dt: opts.dt,
                update_ms: opts.update_ms,
            })
            .painted
        };
        match first {
            Ok(p) => Ok((p, None)),
            Err(why) => {
                // CPU compositors handle `Kind::Effect` on CPU, matching `draw_ui`/`paint_with`.
                let mut report = resolve_cpu_needs_gpu(why, &build_cpu_scene(app.rt(), opts.size, false));
                if allow_degraded(report.0) {
                    let deg = app
                        .render_cpu_compositor(crate::frame::compositor::CpuCompositorArgs {
                            painter,
                            pixels: bytes,
                            size: opts.size,
                            stride,
                            lcd,
                            degraded: true,
                            dt: opts.dt,
                            update_ms: opts.update_ms,
                        })
                        .painted;
                    match deg {
                        Ok(p) => Ok((p, Some(report))),
                        Err(blk) => {
                            if opts.report_degraded_blocker {
                                let deg_scene = build_cpu_scene(app.rt(), opts.size, false).degraded(true);
                                report = (blk, deg_scene.blocking_needs_gpu_cause().filter(|(w, _)| *w == blk).and_then(|(_, i)| i));
                            }
                            Err(report)
                        }
                    }
                } else {
                    Err(report)
                }
            }
        }
    } else {
        let scene = build_cpu_scene(app.rt(), opts.size, has_comp);
        let first = {
            let _encode = StageGuard::enter(FrameStage::Encode);
            painter.paint(&scene, &mut Target::with_stride(bytes, w, h, stride))
        };
        match first {
            Ok(p) => Ok((p, None)),
            Err(why) => {
                let mut report = resolve_cpu_needs_gpu(why, &scene);
                if allow_degraded(report.0) {
                    let deg = scene.degraded(true);
                    match painter.paint(&deg, &mut Target::with_stride(bytes, w, h, stride)) {
                        Ok(p) => Ok((p, Some(report))),
                        Err(blk) => {
                            if opts.report_degraded_blocker {
                                report = (blk, deg.blocking_needs_gpu_cause().filter(|(w, _)| *w == blk).and_then(|(_, i)| i));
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
        Ok((p, deg)) => (
            CpuPresentPlan::from_painted(painter, p, opts.size, stride),
            deg,
        ),
        Err((why, cause_idx)) => return CpuPaintOutcome::NeedsGpu { why, cause_idx },
    };
    let rt = app.rt_mut();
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
#[doc(hidden)] pub fn paint_cpu_frames(
    frames: &mut crate::platform::cpu_frames::Frames,
    painter: &mut CpuPainter,
    app: &mut dyn crate::window::host::WindowApp,
    frame_capture: &CaptureClient,
    opts: CpuPaintOpts,
    allow_degraded: impl FnOnce(NeedsGpu) -> bool,
    post_paint: impl FnOnce(&mut [u8], usize, &[[u32; 4]]),
) -> Result<
    (CpuPresentPlan, bool, Option<(NeedsGpu, Option<usize>)>),
    Option<(NeedsGpu, Option<usize>)>,
> {
    fill_cpu_masks(painter, app.rt_mut());
    let canvas = frames.begin(opts.size).ok_or(None)?;
    if !canvas.kept {
        painter.forget();
    }
    let (kept, stride) = (canvas.kept, canvas.stride);
    let tgt = (&mut *canvas.bytes, stride);
    match paint_cpu_buffer(
        painter,
        app,
        frame_capture,
        tgt,
        opts,
        allow_degraded,
        post_paint,
    ) {
        CpuPaintOutcome::Exact(plan) => Ok((plan, kept, None)),
        CpuPaintOutcome::Degraded {
            plan,
            why,
            cause_idx,
        } => Ok((plan, kept, Some((why, cause_idx)))),
        CpuPaintOutcome::NeedsGpu { why, cause_idx } => Err(Some((why, cause_idx))),
    }
}

/// Resolves the keyed element path for `(why, cause_idx)` and records `cpu_first.needs_gpu`.
#[doc(hidden)] pub fn log_needs_gpu(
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
#[doc(hidden)] pub fn backoff_to_refresh(win: &mut Win) {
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
#[doc(hidden)] pub const fn initial_cpu_render_tier(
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

mod setup;
#[cfg(any(target_os = "windows", target_os = "linux"))]
#[doc(hidden)] pub use setup::sync_cpu_win_after_create;
#[doc(hidden)] pub use setup::{CpuWinInit, install_cpu_win};

static FIRST_CPU: AtomicBool = AtomicBool::new(false);
static FIRST_LAYOUT: AtomicBool = AtomicBool::new(false);
static FIRST_MASKS: AtomicBool = AtomicBool::new(false);
static FIRST_PAINT: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
#[cfg(feature = "cpu-boot")]
mod tests {
    use std::sync::Arc;

    use rune_paint::{
        Instance, KIND_EFFECT, KIND_LAYER, KIND_LAYER_END, KIND_RECT, LAYER_MASK_PARAM,
        LAYER_SHADER_PARAM, NO_CLIP,
    };

    use super::{CpuPaintOpts, CpuPaintOutcome, paint_cpu_buffer, resolve_cpu_needs_gpu};
    use crate::compose::{Compositor, CpuFrame, Frame};
    use crate::frame::capture::CaptureClient;
    use crate::pixels::ImageAtlas;
    use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene};
    use crate::text::Atlas;
    use crate::window::host::WindowApp;
    use crate::window::host::app::TypedWindowApp;
    use crate::{App, AppSpec};

    struct CpuComp;

    impl Compositor<()> for CpuComp {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            f.draw_ui();
        }

        fn supports_cpu(&self) -> bool {
            true
        }

        fn render_cpu(&mut self, f: &mut CpuFrame<'_, ()>) {
            let _result = f.draw_ui_with(&mut |_| {});
        }
    }

    fn inst(params: [f32; 4]) -> Instance {
        Instance {
            rect: [8.0, 8.0, 16.0, 16.0],
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params,
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }

    fn blur_then(tail: &[Instance]) -> Vec<Instance> {
        let rect = inst([0.0, KIND_RECT, 0.0, 0.0]);
        let blur = inst([0.0, KIND_LAYER, 6.0, 0.0]);
        let end = inst([0.0, KIND_LAYER_END, 0.0, 0.0]);
        let mut out = vec![blur, rect, end];
        out.extend_from_slice(tail);
        out
    }

    fn layer(param: f32) -> [Instance; 3] {
        [
            inst([0.0, KIND_LAYER, 0.0, param]),
            inst([0.0, KIND_RECT, 0.0, 0.0]),
            inst([0.0, KIND_LAYER_END, 0.0, 0.0]),
        ]
    }

    fn paint_with_cpu_comp(
        instances: Vec<Instance>,
        allow: impl FnOnce(NeedsGpu) -> bool,
    ) -> (Option<NeedsGpu>, CpuPaintOutcome) {
        let mut app = TypedWindowApp::from_app(
            App::new(AppSpec::new("Test", (64.0, 64.0), || (), |_, _| crate::el::el()))
                .compositor(CpuComp),
            Arc::new(|| {}),
        );
        app.rt_mut().instances = instances;
        let mut painter = CpuPainter::new(1);
        let capture = CaptureClient::default();
        let mut buf = vec![0u8; 64 * 64 * 4];
        let opts = CpuPaintOpts {
            size: (64, 64),
            dt: 0.0,
            update_ms: 0.0,
            sync_resident_caches: false,
            report_degraded_blocker: true,
        };
        let mut seen = None;
        let outcome = paint_cpu_buffer(
            &mut painter,
            &mut app,
            &capture,
            (&mut buf, 64 * 4),
            opts,
            |why| {
                seen = Some(why);
                allow(why)
            },
            |_, _, _| {},
        );
        (seen, outcome)
    }

    #[test]
    fn resolve_cpu_needs_gpu_rescans_hard_blockers_and_respects_cpu_effects() {
        let atlas = Atlas::new();
        let images = ImageAtlas::default();
        let size = (64, 64);
        let clear = [0.0, 0.0, 0.0, 1.0];

        let shader = blur_then(&layer(LAYER_SHADER_PARAM));
        let shader_scene = Scene::new(&shader, &atlas, &images, size, clear);
        assert_eq!(
            resolve_cpu_needs_gpu(NeedsGpu::LayerBlur, &shader_scene),
            (NeedsGpu::ElementShader, Some(3)),
        );

        let mask = blur_then(&layer(LAYER_MASK_PARAM));
        let mask_scene = Scene::new(&mask, &atlas, &images, size, clear);
        assert_eq!(
            resolve_cpu_needs_gpu(NeedsGpu::LayerBlur, &mask_scene),
            (NeedsGpu::LayerMask, Some(3)),
        );

        let effect = blur_then(&[inst([0.0, KIND_EFFECT, 0.0, 1.0])]);
        let cpu_fx_scene = Scene::new(&effect, &atlas, &images, size, clear).compositor(false);
        assert_eq!(
            resolve_cpu_needs_gpu(NeedsGpu::LayerBlur, &cpu_fx_scene),
            (NeedsGpu::LayerBlur, Some(0)),
        );
        let gpu_fx_scene = Scene::new(&effect, &atlas, &images, size, clear).compositor(true);
        assert_eq!(
            resolve_cpu_needs_gpu(NeedsGpu::LayerBlur, &gpu_fx_scene),
            (NeedsGpu::Effect, Some(3)),
        );

        // Non-cosmetic causes do not inherit an unrelated instance's index.
        assert_eq!(
            resolve_cpu_needs_gpu(NeedsGpu::Target, &shader_scene),
            (NeedsGpu::Target, None),
        );
    }

    #[test]
    fn paint_cpu_buffer_cpu_comp_does_not_mask_hard_blockers_behind_layer_blur() {
        let shader = blur_then(&layer(LAYER_SHADER_PARAM));
        let (seen, outcome) = paint_with_cpu_comp(shader, NeedsGpu::is_cosmetic_modifier);
        assert_eq!(seen, Some(NeedsGpu::ElementShader));
        assert!(matches!(
            outcome,
            CpuPaintOutcome::NeedsGpu {
                why: NeedsGpu::ElementShader,
                cause_idx: Some(3),
            }
        ));

        let mask = blur_then(&layer(LAYER_MASK_PARAM));
        let (seen, outcome) = paint_with_cpu_comp(mask, NeedsGpu::is_degradable);
        assert_eq!(seen, Some(NeedsGpu::LayerMask));
        assert!(matches!(
            outcome,
            CpuPaintOutcome::Degraded {
                why: NeedsGpu::LayerMask,
                cause_idx: Some(3),
                ..
            }
        ));

        let effect = blur_then(&[inst([0.0, KIND_EFFECT, 0.0, 1.0])]);
        let (seen, outcome) = paint_with_cpu_comp(effect, NeedsGpu::is_cosmetic_modifier);
        assert_eq!(seen, Some(NeedsGpu::LayerBlur));
        assert!(matches!(
            outcome,
            CpuPaintOutcome::Degraded {
                why: NeedsGpu::LayerBlur,
                cause_idx: Some(0),
                ..
            }
        ));

        let mut shader_and_unknown = blur_then(&layer(LAYER_SHADER_PARAM));
        shader_and_unknown.push(inst([0.0, 255.0, 0.0, 0.0]));
        let (seen, outcome) = paint_with_cpu_comp(shader_and_unknown, NeedsGpu::is_degradable);
        assert_eq!(seen, Some(NeedsGpu::ElementShader));
        assert!(matches!(
            outcome,
            CpuPaintOutcome::NeedsGpu {
                why: NeedsGpu::UnknownKind,
                cause_idx: Some(6),
            }
        ));
    }

    #[test]
    fn finish_gate_restores_live_visible_only_when_shown_uncovered_and_unminimized() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::restore_cpu_live_visible;
        use crate::window::DriverBridge;
        use crate::window::state::Life;
        use crate::window::state::sight::{Cover, Sight};

        let mut app = TypedWindowApp::from_app(
            App::new(AppSpec::new("Test", (64.0, 64.0), || (), |_, _| crate::el::el())),
            Arc::new(|| {}),
        );
        let app: &mut dyn WindowApp = &mut app;
        let seen = Life::Shown { sight: Sight::Seen };
        let mut covered = seen;
        covered.cover(Cover::System, true);
        let hidden_life = Life::Hidden { at: 1 };

        // Hidden, covered, non-shown, or minimized frames must leave live_visible false.
        for (hidden, life, minimized) in [
            (true, seen, false),
            (false, covered, false),
            (false, hidden_life, false),
            (false, seen, true),
        ] {
            app.set_live_visible(false);
            assert!(
                !restore_cpu_live_visible(app, hidden, life, || minimized),
                "hidden={hidden} life={life:?} minimized={minimized}"
            );
            assert!(!app.rt().live_visible());
        }

        // Visible, uncovered, unminimized frame restores live_visible to true.
        app.set_live_visible(false);
        assert!(restore_cpu_live_visible(app, false, seen, || false));
        assert!(app.rt().live_visible());

        // Steady live frame returns false without calling the minimized probe.
        let calls = AtomicUsize::new(0);
        assert!(!restore_cpu_live_visible(app, false, seen, || {
            calls.fetch_add(1, Ordering::Relaxed);
            false
        }));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
}
