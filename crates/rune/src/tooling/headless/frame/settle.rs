//! Readiness waits and bounded compositor-pass convergence for headless `--settle`.

use std::time::Duration;

use rune_json::{Value, json};

use crate::app::SharedCore;
use crate::frame::host_step::{RenderPrep, StepInfo, prepare_gpu_resources};
use crate::frame::stage::{FrameStage, StageGuard};
use crate::time::Instant;
use crate::tooling::Shot;

use super::super::HeadlessWake;
use super::super::app::{HeadlessApp, HeadlessRenderArgs};
use super::super::gpu_sink::AcquiredGpuFrame;
use super::{
    FrameShot, HeadlessFrame, HeadlessLoop, PreparedCpuFrame, PreparedGpuFrame,
    PreparedHeadlessFrame, SETTLE_PASSES, take_window_frame,
};

/// Maximum sleep interval between readiness polls when a background worker does not call `wake()`.
const SETTLE_POLL_STEP: Duration = Duration::from_millis(2);

/// Maximum extra zero-dt compositor passes `--settle` runs once `App::settle_ready` is true (or
/// when the timeout deadline overflows `Instant`) and the compositor keeps requesting redraws
/// (`Frame::request_redraw` / `CpuFrame::request_redraw`).
pub(in crate::tooling::headless) const MAX_COMPOSITOR_SETTLE_PASSES: usize = 256;

/// Fallback wall-clock bound for compositor `--settle` convergence when no `App::settle_ready`
/// timeout is registered.
pub(in crate::tooling::headless) const DEFAULT_COMPOSITOR_SETTLE_TIMEOUT: Duration =
    Duration::from_secs(30);

/// Outcome of an `App::settle_ready` wait during headless `--settle`.
#[derive(Clone, Copy, Debug)]
pub(in crate::tooling::headless) struct SettleReadyOutcome {
    pub(in crate::tooling::headless) ready: bool,
    pub(in crate::tooling::headless) timed_out: bool,
    pub(in crate::tooling::headless) wait_ms: f64,
}

impl SettleReadyOutcome {
    pub(in crate::tooling::headless) fn merge(self, other: Self) -> Self {
        Self {
            ready: self.ready && other.ready,
            timed_out: self.timed_out || other.timed_out,
            wait_ms: self.wait_ms + other.wait_ms,
        }
    }

    pub(in crate::tooling::headless) fn to_json(self) -> Value {
        json!({
            "ready": self.ready,
            "timedOut": self.timed_out,
            "waitMs": round_ms(self.wait_ms),
        })
    }
}

/// Aggregate `App::settle_ready` statistics across settled capture frames in a headless run.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::tooling::headless) struct SettleSummary {
    pub(in crate::tooling::headless) frames: usize,
    pub(in crate::tooling::headless) timeouts: usize,
    pub(in crate::tooling::headless) total_wait_ms: f64,
    pub(in crate::tooling::headless) max_wait_ms: f64,
}

impl SettleSummary {
    pub(in crate::tooling::headless) fn record(&mut self, outcome: SettleReadyOutcome) {
        self.frames += 1;
        if outcome.timed_out {
            self.timeouts += 1;
        }
        self.total_wait_ms += outcome.wait_ms;
        self.max_wait_ms = self.max_wait_ms.max(outcome.wait_ms);
    }

    pub(in crate::tooling::headless) fn timeout_summary_line(&self) -> Option<String> {
        (self.timeouts > 0).then(|| format!(
            "rune: --settle timed out on {} of {} frame(s) (total wait {:.1} ms, max {:.1} ms)",
            self.timeouts, self.frames, self.total_wait_ms, self.max_wait_ms,
        ))
    }

    pub(in crate::tooling::headless) fn to_json(&self) -> Option<Value> {
        (self.frames > 0).then(|| json!({
            "frames": self.frames,
            "timeouts": self.timeouts,
            "totalWaitMs": round_ms(self.total_wait_ms),
            "maxWaitMs": round_ms(self.max_wait_ms),
        }))
    }
}

#[inline]
fn round_ms(ms: f64) -> f64 {
    (ms * 1000.0).round() / 1000.0
}

/// Unsubmitted result of the latest compositor pass encoded while converging a settled frame.
pub(in crate::tooling::headless) enum PendingPass {
    Cpu { comp_animating: bool },
    Gpu { encoder: rune_gpu::CommandEncoder, comp_animating: bool },
}

/// Final pass and optional readiness outcome returned by [`settle_compositor_frame`].
pub(in crate::tooling::headless) struct SettledCompositorFrame {
    pub(in crate::tooling::headless) pass: PendingPass,
    pub(in crate::tooling::headless) gpu_frame: Option<AcquiredGpuFrame>,
    pub(in crate::tooling::headless) copy_for_implicit_snap: bool,
    pub(in crate::tooling::headless) outcome: Option<SettleReadyOutcome>,
}

/// Per-frame timing and target flags passed into [`settle_compositor_frame`].
#[derive(Clone, Copy)]
pub(in crate::tooling::headless) struct CompositorSettleParams {
    pub(in crate::tooling::headless) k: usize,
    pub(in crate::tooling::headless) real_t: f64,
    pub(in crate::tooling::headless) log_t: f64,
    pub(in crate::tooling::headless) frame_start: Instant,
    pub(in crate::tooling::headless) dt: f64,
    pub(in crate::tooling::headless) want_pixels: bool,
    pub(in crate::tooling::headless) acquire_sink: bool,
}

pub(in crate::tooling::headless) fn wait_for_settle_wake(
    wake: &HeadlessWake,
    deadline: Option<Instant>,
) {
    match deadline.map(|d| d.saturating_duration_since(crate::time::now())) {
        Some(r) if r.is_zero() => {}
        Some(r) => { wake.wait_timeout(r.min(SETTLE_POLL_STEP)); }
        None => { wake.wait_timeout(SETTLE_POLL_STEP); }
    }
}

fn pump_settle_runtime(
    app: &mut dyn HeadlessApp,
    shortcuts: &rune_host::app::shell_hooks::ShortcutsGuard,
    menus: &mut rune_host::app::shell_hooks::MenuGuard,
    animating: &mut bool,
) -> bool {
    shortcuts.drain();
    menus.drain();
    app.drain_updates(menus);
    let ready_before = app.is_settle_ready();
    *animating = app.frame(0.0);
    if let (_, Some(settled)) = app.settle_layout_passes(SETTLE_PASSES) {
        *animating = settled;
    }
    ready_before
}

/// Drains queued updates and runs a zero-dt runtime and layout pass between compositor settle
/// passes, returning whether `App::settle_ready` holds for the upcoming pass.
pub(in crate::tooling::headless) fn pump_compositor_runtime(
    app: &mut dyn HeadlessApp,
    shortcuts: &rune_host::app::shell_hooks::ShortcutsGuard,
    menus: &mut rune_host::app::shell_hooks::MenuGuard,
    animating: &mut bool,
) -> bool {
    let ready_before = pump_settle_runtime(app, shortcuts, menus, animating);
    if !ready_before && app.is_settle_ready() {
        let _ = pump_settle_runtime(app, shortcuts, menus, animating);
    }
    app.is_settle_ready()
}

/// Evaluates whether the just-encoded compositor pass is settled, returning
/// `(settled, ready_now, local_work)`.
#[inline]
pub(in crate::tooling::headless) fn compositor_pass_settled(
    app: &mut dyn HeadlessApp,
    ready_before_pass: bool,
) -> (bool, bool, bool) {
    let ready_now = app.is_settle_ready();
    let local_work = app.rt().frame.compositor_redraw_requested()
        || app.has_updates()
        || app.rt().layout_settle_pending();
    (ready_before_pass && ready_now && !local_work, ready_now, local_work)
}

#[cold]
#[inline(never)]
fn log_settle_timeout(k: usize, real_t: f64, start: Instant) -> SettleReadyOutcome {
    let wait_ms = start.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "rune: --settle timed out on frame {k} (t={real_t:.3}s) after {wait_ms:.1} ms waiting for settle_ready (capture may be incomplete)"
    );
    SettleReadyOutcome { ready: false, timed_out: true, wait_ms }
}

/// Logs when a compositor settle loop stops while `!ready_now` and returns the recorded outcome
/// whenever `App::settle_ready` is configured (`has_timeout`).
pub(in crate::tooling::headless) fn finish_compositor_settle_stop(
    has_timeout: bool,
    ready_now: bool,
    k: usize,
    real_t: f64,
    start: Instant,
) -> Option<SettleReadyOutcome> {
    if !ready_now {
        let outcome = log_settle_timeout(k, real_t, start);
        has_timeout.then_some(outcome)
    } else {
        has_timeout.then(|| SettleReadyOutcome {
            ready: true,
            timed_out: false,
            wait_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

/// Waits up to `timeout` for `App::settle_ready` on apps without a custom compositor, pumping
/// zero-dt updates and layout-settle passes until readiness holds across a full pass.
#[allow(clippy::too_many_arguments)]
pub(in crate::tooling::headless) fn wait_settle_ready_app(
    app: &mut dyn HeadlessApp,
    shortcuts: &rune_host::app::shell_hooks::ShortcutsGuard,
    menus: &mut rune_host::app::shell_hooks::MenuGuard,
    wake: &HeadlessWake,
    k: usize,
    real_t: f64,
    timeout: Duration,
    animating: &mut bool,
) -> SettleReadyOutcome {
    let start = crate::time::now();
    if app.is_settle_ready() {
        return SettleReadyOutcome { ready: true, timed_out: false, wait_ms: 0.0 };
    }
    let deadline = start.checked_add(timeout);
    loop {
        wait_for_settle_wake(wake, deadline);
        let ready_before = pump_settle_runtime(app, shortcuts, menus, animating);
        if ready_before {
            return SettleReadyOutcome {
                ready: true,
                timed_out: false,
                wait_ms: start.elapsed().as_secs_f64() * 1000.0,
            };
        }
        if app.is_settle_ready() {
            // Ready flipped during or right before the drain/frame above: run one
            // final zero-dt pass so any state published alongside readiness is built.
            let _ = pump_settle_runtime(app, shortcuts, menus, animating);
            return SettleReadyOutcome {
                ready: true,
                timed_out: false,
                wait_ms: start.elapsed().as_secs_f64() * 1000.0,
            };
        }
        if deadline.is_some_and(|d| crate::time::now() >= d) {
            return log_settle_timeout(k, real_t, start);
        }
    }
}

fn promote_to_gpu(
    state: &mut HeadlessLoop<'_>,
    app: &mut dyn HeadlessApp,
    hard: crate::render::cpu_boot::NeedsGpu,
    gpu_frame: &mut Option<AcquiredGpuFrame>,
    copy_for_implicit_snap: &mut bool,
    params: CompositorSettleParams,
) -> bool {
    if let Err(err) = state.promote_cpu_to_gpu(app) {
        state.record_error(format!(
            "CPU renderer cannot draw {} and GPU promotion failed: {err}",
            hard.name()
        ));
        return false;
    }
    if state.gpu.as_ref().is_some_and(|g| g.renderer.srgb_blend() != app.rt().srgb_blend()) {
        state.reblend_offscreen(app.rt_mut());
        if state.error.is_some() {
            return false;
        }
    }
    if params.acquire_sink {
        (*gpu_frame, *copy_for_implicit_snap) =
            state.acquire_gpu_frame(params.k, params.real_t, params.want_pixels);
        if state.error.is_some() {
            return false;
        }
    }
    true
}

fn encode_gpu_compositor_pass(
    state: &mut HeadlessLoop<'_>,
    app: &mut dyn HeadlessApp,
    gpu_frame: Option<&AcquiredGpuFrame>,
    dt: f64,
    update_ms: f64,
) -> (rune_gpu::CommandEncoder, bool) {
    let hdr_encode = state.has_hdr_gpu_encode();
    let (wp, hp) = (state.wp, state.hp);
    let g = state.gpu.as_mut().unwrap();
    {
        let _upload = StageGuard::enter(FrameStage::Upload);
        prepare_gpu_resources(&mut g.renderer, &g.gpu, app.rt_mut(), (wp, hp), false);
    }
    let mut encoder = g.gpu.device.create_command_encoder(&Default::default());
    let out_view = match gpu_frame {
        Some(gf) if !hdr_encode => &gf.view,
        _ => &g.target.view,
    };
    let view = g.alpha.as_ref().map_or(out_view, |a| &a.view);
    let comp_animating = {
        let _encode = StageGuard::enter(FrameStage::Encode);
        app.render_compositor(HeadlessRenderArgs {
            device: &g.gpu.device,
            queue: &g.gpu.queue,
            encoder: &mut encoder,
            target: view,
            format: g.target_format,
            size: (wp, hp),
            dt,
            update_ms,
            ui: &mut g.renderer,
        })
    };
    (encoder, comp_animating)
}

fn encode_compositor_pass(
    state: &mut HeadlessLoop<'_>,
    app: &mut dyn HeadlessApp,
    gpu_frame: &mut Option<AcquiredGpuFrame>,
    copy_for_implicit_snap: &mut bool,
    params: CompositorSettleParams,
    dt: f64,
    update_ms: f64,
) -> Option<PendingPass> {
    let (mut gpu_dt, mut gpu_update_ms) = (dt, update_ms);
    if let Some(c) = state.cpu.as_mut() {
        let ran_cpu_compositor = app.has_compositor() && app.compositor_supports_cpu();
        match c.paint_app(app, dt, update_ms) {
            Ok(comp_animating) => return Some(PendingPass::Cpu { comp_animating }),
            Err(hard) => {
                if !promote_to_gpu(state, app, hard, gpu_frame, copy_for_implicit_snap, params) {
                    return None;
                }
                if ran_cpu_compositor {
                    // `paint_app` already ran `Compositor::render_cpu` with `dt` before failing;
                    // retry on GPU at zero dt so compositor time is not double-counted.
                    gpu_dt = 0.0;
                    gpu_update_ms = 0.0;
                }
            }
        }
    }
    let (encoder, comp_animating) =
        encode_gpu_compositor_pass(state, app, gpu_frame.as_ref(), gpu_dt, gpu_update_ms);
    Some(PendingPass::Gpu { encoder, comp_animating })
}

fn submit_intermediate_pass(state: &mut HeadlessLoop<'_>, pass: PendingPass) {
    if let PendingPass::Gpu { encoder, .. } = pass {
        let g = state.gpu.as_mut().unwrap();
        let submission = {
            let _submit = StageGuard::enter(FrameStage::Submit);
            g.renderer.submit(&g.gpu.queue, encoder)
        };
        g.in_flight.push(submission);
        rune_gpu::health::poll(&g.gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();
        g.in_flight.clear();
    }
    #[cfg(test)]
    super::super::run_pool::note_headless_raster_frame();
}

#[allow(clippy::too_many_arguments)]
fn sync_compositor_settle_step(
    state: &mut HeadlessLoop<'_>,
    app: &mut dyn HeadlessApp,
    shared_core: &SharedCore,
    requested_place: &mut Option<crate::windows::PlaceRequest>,
    gpu_frame: &mut Option<AcquiredGpuFrame>,
    copy_for_implicit_snap: &mut bool,
    params: CompositorSettleParams,
    runtime_animating: bool,
) -> bool {
    if state.gpu.as_ref().is_some_and(|g| g.renderer.srgb_blend() != app.rt().srgb_blend()) {
        let old_sink_format = state.sink_gpu_format();
        state.reblend_offscreen(app.rt_mut());
        if state.error.is_some() {
            return false;
        }
        if params.acquire_sink && gpu_frame.is_some() && state.sink_gpu_format() != old_sink_format {
            *gpu_frame = None;
            (*gpu_frame, *copy_for_implicit_snap) =
                state.acquire_gpu_frame(params.k, params.real_t, params.want_pixels);
            if state.error.is_some() {
                return false;
            }
        }
    }
    if let Some(hard) = state.cpu.as_mut().and_then(|c| c.prepare_and_check_blocker(app.rt_mut()))
        && !promote_to_gpu(state, app, hard, gpu_frame, copy_for_implicit_snap, params)
    {
        return false;
    }
    app.open_popup_headless();
    if let Some(limits) = app.rt_mut().host.window_size_limits.take() {
        state.limits = limits.as_tuple();
    }
    if app.rt().host.window_frame.is_some() {
        take_window_frame(app.rt_mut(), &mut state.frame_anim, params.real_t, &mut state.limits);
    }
    state.idle = !runtime_animating && state.frame_anim.is_none();
    if let Some(place) = shared_core.take_place().or(requested_place.take()).or(state.early_place.take()) {
        let (display, frame) = state.desktop.place(&place, state.size);
        app.rt_mut().set_window_origin((frame[0], frame[1]));
        let record = json!({ "t": params.log_t, "display": display, "frame": frame });
        println!("rune-placed {record}");
        state.placed = Some(record);
    }
    true
}

/// Encodes pass 1 of a custom compositor on a `--settle` frame and, if readiness or queued local
/// work (including `Frame::request_redraw` / `CpuFrame::request_redraw`) remains, submits
/// intermediate passes and pumps zero-dt follow-up passes until converged, timed out, or capped.
/// Returns the final unsubmitted pass and optional readiness outcome so overlays, captures, and
/// readback run once and shuttered callers can merge outcomes across subframes before recording.
#[allow(clippy::too_many_arguments)]
pub(in crate::tooling::headless) fn settle_compositor_frame(
    state: &mut HeadlessLoop<'_>,
    app: &mut dyn HeadlessApp,
    shared_core: &SharedCore,
    shortcuts: &rune_host::app::shell_hooks::ShortcutsGuard,
    menus: &mut rune_host::app::shell_hooks::MenuGuard,
    requested_place: &mut Option<crate::windows::PlaceRequest>,
    params: CompositorSettleParams,
    runtime_animating: &mut bool,
    update_ms: &mut f64,
) -> Option<SettledCompositorFrame> {
    let (mut gpu_frame, mut copy_for_implicit_snap) = if params.acquire_sink && state.gpu.is_some() {
        state.acquire_gpu_frame(params.k, params.real_t, params.want_pixels)
    } else {
        (None, false)
    };
    if state.error.is_some() {
        return None;
    }

    let ready_timeout = app.settle_ready_timeout();
    let has_timeout = ready_timeout.is_some();
    let ready_before_pass = app.is_settle_ready();
    let mut pass = encode_compositor_pass(
        state,
        app,
        &mut gpu_frame,
        &mut copy_for_implicit_snap,
        params,
        params.dt,
        *update_ms,
    )?;
    let (settled, mut ready_now, mut local_work) = compositor_pass_settled(app, ready_before_pass);
    if settled {
        let outcome = has_timeout
            .then_some(SettleReadyOutcome { ready: true, timed_out: false, wait_ms: 0.0 });
        return Some(SettledCompositorFrame { pass, gpu_frame, copy_for_implicit_snap, outcome });
    }

    let start = crate::time::now();
    let timeout = ready_timeout.unwrap_or(DEFAULT_COMPOSITOR_SETTLE_TIMEOUT);
    let deadline = start.checked_add(timeout);
    let mut extra_passes: usize = 0;
    loop {
        let timed_out = deadline.is_some_and(|d| crate::time::now() >= d);
        let cap_hit = (ready_now || deadline.is_none()) && extra_passes >= MAX_COMPOSITOR_SETTLE_PASSES;
        if timed_out || cap_hit {
            let outcome =
                finish_compositor_settle_stop(has_timeout, ready_now, params.k, params.log_t, start);
            return Some(SettledCompositorFrame { pass, gpu_frame, copy_for_implicit_snap, outcome });
        }

        extra_passes += 1;
        submit_intermediate_pass(state, pass);

        if !local_work && !ready_now {
            wait_for_settle_wake(&state.wake, deadline);
        }

        let ready_before = pump_compositor_runtime(app, shortcuts, menus, runtime_animating);
        if !sync_compositor_settle_step(
            state,
            app,
            shared_core,
            requested_place,
            &mut gpu_frame,
            &mut copy_for_implicit_snap,
            params,
            *runtime_animating,
        ) {
            return None;
        }
        *update_ms = params.frame_start.elapsed().as_secs_f64() * 1000.0;

        pass = encode_compositor_pass(
            state,
            app,
            &mut gpu_frame,
            &mut copy_for_implicit_snap,
            params,
            0.0,
            0.0,
        )?;
        let status = compositor_pass_settled(app, ready_before);
        if status.0 {
            let outcome = has_timeout.then(|| SettleReadyOutcome {
                ready: true,
                timed_out: false,
                wait_ms: start.elapsed().as_secs_f64() * 1000.0,
            });
            return Some(SettledCompositorFrame { pass, gpu_frame, copy_for_implicit_snap, outcome });
        }
        ready_now = status.1;
        local_work = status.2;
    }
}

impl<F> HeadlessFrame<'_, '_, F> {
    /// Drives compositor settling for a `--settle` capture frame and returns the final
    /// pre-encoded pass with `prerendered_comp_animating` populated.
    pub(super) fn prepare_settled_compositor_frame(
        &mut self,
        shot: Shot,
        want_pixels: bool,
        first_pixels: bool,
        info: &mut StepInfo,
    ) -> RenderPrep<PreparedHeadlessFrame> {
        let mut runtime_animating = info.runtime_animating;
        let mut update_ms = info.update_ms;
        let settled = settle_compositor_frame(
            self.state,
            self.app,
            self.shared_core,
            self.shortcuts,
            self.menus,
            &mut self.requested_place,
            CompositorSettleParams {
                k: self.k,
                real_t: self.real_t,
                log_t: self.real_t,
                frame_start: self.frame_start,
                dt: info.dt,
                want_pixels,
                acquire_sink: true,
            },
            &mut runtime_animating,
            &mut update_ms,
        );
        info.runtime_animating = runtime_animating;
        info.animating = runtime_animating;
        info.update_ms = update_ms;
        let Some(SettledCompositorFrame { pass, gpu_frame, copy_for_implicit_snap, outcome }) =
            settled
        else {
            self.want_pixels = false;
            self.first_pixels = false;
            return RenderPrep::Ready(PreparedHeadlessFrame::NoGpu);
        };
        if let Some(outcome) = outcome {
            self.state.settle_outcome = Some(outcome);
            self.state.settle_summary.record(outcome);
        }
        let s = &*self.state;
        let chrome =
            (want_pixels && s.args.chrome_overlay).then(|| self.app.rt().headless_chrome_current());
        let frame_shot =
            FrameShot { shot, chrome, size: s.size, wp: s.wp, hp: s.hp, time_s: self.real_t };
        self.want_pixels = want_pixels;
        self.first_pixels = first_pixels;
        match pass {
            PendingPass::Cpu { comp_animating } => {
                RenderPrep::Ready(PreparedHeadlessFrame::Cpu(PreparedCpuFrame {
                    shot: frame_shot,
                    prerendered_comp_animating: Some(comp_animating),
                }))
            }
            PendingPass::Gpu { encoder, comp_animating } => {
                RenderPrep::Ready(PreparedHeadlessFrame::Gpu(PreparedGpuFrame {
                    encoder,
                    shot: frame_shot,
                    capture: None,
                    gpu_frame,
                    copy_for_implicit_snap,
                    prerendered_comp_animating: Some(comp_animating),
                }))
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "settle_tests.rs"]
mod settle_tests;
