//! Advances and settles the runtime, then renders and records a headless frame.

use std::cell::RefCell;
use std::time::Duration;

use crate::app::args::Shutter;
use crate::app::headless_stepper::HeadlessWake;
use crate::app::headless_stepper::gpu_sink::GpuSinkDriver;
use crate::app::headless_stepper::rgba::HeadlessStepperConfig;
use crate::app::headless_stepper::shutter::ShutterAccumulator;
#[cfg(not(target_arch = "wasm32"))]
use crate::app::headless_stepper::timings::GpuTimer;
use crate::app::headless_stepper::timings::{PassTimings, StageAccumulator, sanitize_ms};
use crate::app::{CaptureEncode, FrameSink, OnWindow, Shared};
use crate::compose::Compositor;
use crate::frame::encoded::FrameReports;
use crate::frame::stage::{FrameStage, FrameStageScope, HostObservability, StageGuard};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{Gpu, Offscreen, Renderer};
use crate::runtime::{Runtime, RuntimeCore};

use super::HeadlessStepper;
use super::render::{
    FinishTimingsArgs, SubmitArgs, acquire_gpu_sink_frame_core, encode_default_ui_pass_core,
    ensure_sinks_healthy_core, fail_pending_captures_core, finish_timings_core,
    post_draw_encode_core, submit_and_deliver_core, sync_blend_mode_core,
    upload_gpu_resources_core,
};
#[cfg(not(target_arch = "wasm32"))]
use super::render::deliver_shuttered_sinks_core;

/// Maximum sleep interval between `App::settle_ready` checks when a background worker does not
/// signal the waker immediately.
const SETTLE_POLL_STEP: Duration = Duration::from_millis(2);

#[derive(Clone, Copy)]
pub(super) struct StepperStepParams {
    pub(super) dt: f64,
    pub(super) frame_index: u64,
    pub(super) time_s: f64,
    pub(super) is_first_frame: bool,
}

#[derive(Clone, Copy)]
pub(super) struct StepperFrameParams {
    pub(super) step: StepperStepParams,
    pub(super) record: bool,
    pub(super) deliver_sinks: bool,
}

pub(super) struct StepperRefs<'a> {
    pub(super) wake: &'a HeadlessWake,
    pub(super) window_key: &'a str,
    pub(super) on_ready: &'a mut Option<OnWindow>,
    pub(super) reports: &'a mut FrameReports,
    pub(super) observability: &'a HostObservability,
    pub(super) stage_acc: &'a RefCell<StageAccumulator>,
    pub(super) renderer: &'a mut Renderer,
    pub(super) gpu: &'a Gpu,
    pub(super) target: &'a mut Offscreen,
    pub(super) alpha: &'a mut Option<AlphaSurface>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) gpu_timer: &'a mut Option<GpuTimer>,
    pub(super) frame_sink: &'a mut Option<Box<dyn FrameSink>>,
    pub(super) frame_sink_used: &'a mut bool,
    pub(super) gpu_sink: &'a mut Option<GpuSinkDriver>,
    pub(super) sink_failed: &'a mut bool,
    pub(super) sink_frame_index: &'a mut usize,
    pub(super) config: &'a HeadlessStepperConfig,
    pub(super) target_format: &'a mut rune_gpu::TextureFormat,
    pub(super) wp: u32,
    pub(super) hp: u32,
    pub(super) frame_index: &'a mut u64,
    pub(super) time_s: &'a mut f64,
    pub(super) virtual_clock_s: &'a mut f64,
    pub(super) shutter_accum: &'a mut ShutterAccumulator,
    pub(super) rendered_any: &'a mut bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) target_has_readback_frame: &'a mut bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) cached_raw_readback: &'a mut Option<Vec<u8>>,
    pub(super) last_timings: &'a mut Option<PassTimings>,
    pub(super) prev_layer_allocations: &'a mut u64,
    pub(super) timings_history: &'a mut Vec<PassTimings>,
    pub(super) record_history: bool,
}

impl StepperRefs<'_> {
    #[inline]
    pub(super) fn active_shutter(&self) -> Option<Shutter> {
        self.config.shutter.filter(|s| s.is_active())
    }
}

pub(super) trait StepperRuntimeOps {
    fn drain_shared_updates(&mut self);
    fn frame(&mut self, dt: f64);
    fn open_popup_headless(&mut self);
    fn settle_layout_passes(&mut self, max_passes: usize) -> usize;
    fn settle_timeout(&self) -> Option<Duration>;
    fn is_settle_ready(&mut self) -> bool;
    fn core(&self) -> &RuntimeCore;
    fn core_mut(&mut self) -> &mut RuntimeCore;
    fn has_comp(&self) -> bool;
    fn render_comp(&mut self, args: crate::frame::compositor::CompositorArgs<'_>);
    fn fail_pending_captures(
        &mut self,
        batch: Option<crate::frame::capture::GpuCaptureBatch>,
        reason: &str,
    );
}

const _: Option<&dyn StepperRuntimeOps> = None;

pub(super) struct StepperRuntimeAdapter<'a, S: 'static> {
    rt: &'a mut Runtime<S>,
    shared: &'a Shared<S>,
    comp: &'a mut Option<Box<dyn Compositor<S>>>,
    #[allow(clippy::type_complexity)]
    settle_ready: &'a mut Option<(Duration, Box<dyn FnMut(&S) -> bool>)>,
}

impl<S: 'static> StepperRuntimeOps for StepperRuntimeAdapter<'_, S> {
    fn drain_shared_updates(&mut self) {
        for update in self.shared.take_updates() {
            let _ = self.rt.update_if(update);
        }
    }

    fn frame(&mut self, dt: f64) {
        let _ = self.rt.frame(dt);
    }

    fn open_popup_headless(&mut self) {
        let (core, mut driver) = self.rt.split_mut();
        core.open_popup_headless(&mut driver);
    }

    fn settle_layout_passes(&mut self, max_passes: usize) -> usize {
        let (core, mut driver) = self.rt.split_mut();
        core.settle_layout_passes(&mut driver, max_passes).0
    }

    fn settle_timeout(&self) -> Option<Duration> {
        self.settle_ready.as_ref().map(|(timeout, _)| *timeout)
    }

    fn is_settle_ready(&mut self) -> bool {
        self.settle_ready.as_mut().is_none_or(|(_, pred)| pred(&self.rt.state))
    }

    fn core(&self) -> &RuntimeCore {
        self.rt.core()
    }

    fn core_mut(&mut self) -> &mut RuntimeCore {
        self.rt.core_mut()
    }

    fn has_comp(&self) -> bool {
        self.comp.is_some()
    }

    fn render_comp(&mut self, args: crate::frame::compositor::CompositorArgs<'_>) {
        if let Some(comp) = self.comp.as_deref_mut() {
            let _ = crate::frame::compositor::render(Some(comp), self.rt, args);
        }
    }

    fn fail_pending_captures(
        &mut self,
        batch: Option<crate::frame::capture::GpuCaptureBatch>,
        reason: &str,
    ) {
        let (core, mut driver) = self.rt.split_mut();
        fail_pending_captures_core(core, &mut driver, batch, reason);
    }
}

fn run_settle_layout_dyn(ops: &mut dyn StepperRuntimeOps, max_passes: usize) -> u32 {
    if max_passes == 0 {
        return 0;
    }
    ops.settle_layout_passes(max_passes) as u32
}

#[inline(never)]
fn step_runtime_and_settle_dyn(
    s: &mut StepperRefs<'_>,
    ops: &mut dyn StepperRuntimeOps,
    dt: f64,
    is_first_frame: bool,
) -> (u32, bool) {
    ops.drain_shared_updates();
    ops.frame(dt);
    ops.open_popup_headless();
    let max_passes = s.config.settle_passes;
    let mut settle_passes = run_settle_layout_dyn(ops, max_passes);
    let mut settled = true;
    if let Some(timeout) = ops.settle_timeout() {
        let start = crate::time::now();
        let deadline = start.checked_add(timeout);
        loop {
            if ops.is_settle_ready() {
                break;
            }
            if deadline.is_some_and(|d| crate::time::now() >= d) {
                settled = false;
                break;
            }
            let wait = deadline.map_or(SETTLE_POLL_STEP, |d| {
                d.saturating_duration_since(crate::time::now()).min(SETTLE_POLL_STEP)
            });
            let _ = s.wake.wait_timeout(wait);
            ops.drain_shared_updates();
            let ready_before = ops.is_settle_ready();
            ops.frame(0.0);
            settle_passes = settle_passes.saturating_add(run_settle_layout_dyn(ops, max_passes));
            if ready_before {
                break;
            }
            if ops.is_settle_ready() {
                ops.drain_shared_updates();
                ops.frame(0.0);
                settle_passes =
                    settle_passes.saturating_add(run_settle_layout_dyn(ops, max_passes));
                break;
            }
        }
    }
    if is_first_frame && let Some(mut on_ready) = s.on_ready.take() {
        let handle = crate::WindowHandle::new(s.window_key);
        on_ready(&handle);
    }
    (settle_passes, settled)
}

#[inline(never)]
pub(super) fn step_intermediate_dyn(
    s: &mut StepperRefs<'_>,
    ops: &mut dyn StepperRuntimeOps,
    step: StepperStepParams,
) -> Result<(), String> {
    ensure_sinks_healthy_core(*s.sink_failed)?;
    if ops.has_comp()
        || ops.core().has_pending_frame_captures()
        || ops.core().has_pending_after_presented()
    {
        s.shutter_accum.clear();
        drop(execute_rendered_frame_dyn(
            s,
            ops,
            StepperFrameParams { step, record: true, deliver_sinks: false },
        )?);
        return Ok(());
    }
    let _ = step_runtime_and_settle_dyn(s, ops, step.dt, step.is_first_frame);
    *s.frame_index = step.frame_index;
    *s.time_s = step.time_s;
    *s.virtual_clock_s += step.dt;
    s.shutter_accum.clear();
    *s.rendered_any = true;
    #[cfg(not(target_arch = "wasm32"))]
    {
        *s.target_has_readback_frame = false;
        *s.cached_raw_readback = None;
    }
    Ok(())
}

#[inline(never)]
pub(super) fn execute_rendered_frame_dyn(
    s: &mut StepperRefs<'_>,
    ops: &mut dyn StepperRuntimeOps,
    p: StepperFrameParams,
) -> Result<PassTimings, String> {
    let StepperStepParams { dt, frame_index, time_s, is_first_frame } = p.step;
    let StepperFrameParams { record, deliver_sinks, .. } = p;
    ensure_sinks_healthy_core(*s.sink_failed)?;
    if s.gpu.is_lost() {
        return Err("GPU device was lost during headless stepping".into());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        *s.cached_raw_readback = None;
        *s.target_has_readback_frame = false;
    }
    s.stage_acc.borrow_mut().reset();
    let frame_start = crate::time::now();
    let mut frame_scope = record.then(|| s.observability.enter_frame(s.reports));
    let saved_attempt = frame_scope.as_ref().map(FrameStageScope::saved_attempt);

    let (settle_passes, settled) = {
        let _runtime = StageGuard::enter(FrameStage::Runtime);
        step_runtime_and_settle_dyn(s, ops, dt, is_first_frame)
    };
    let shutter_active = s.active_shutter().is_some();
    if let Err(err) = sync_blend_mode_core(
        ops.core_mut(),
        s.gpu,
        s.renderer,
        s.target,
        s.alpha,
        s.target_format,
        s.gpu_sink,
        s.frame_sink.is_some(),
        s.sink_failed,
        s.config.pixel_format,
        shutter_active,
        s.wp,
        s.hp,
    ) {
        ops.fail_pending_captures(None, &err);
        end_frame_attempt(s.reports, &mut frame_scope, saved_attempt);
        return Err(err);
    }
    let update_ms = sanitize_ms(frame_start.elapsed().as_secs_f64() * 1000.0);

    crate::frame::encoded::begin_sampled_surfaces(s.reports, s.renderer);
    let upload_ms = upload_gpu_resources_core(s.renderer, s.gpu, ops.core_mut(), (s.wp, s.hp));

    let hdr_encode = s
        .gpu_sink
        .as_ref()
        .map_or(CaptureEncode::Native, GpuSinkDriver::encode)
        .is_hdr();
    let want_cpu_sink = deliver_sinks && s.frame_sink.is_some();
    let sink_index = *s.sink_frame_index;
    let acquired = match acquire_gpu_sink_frame_core(
        deliver_sinks,
        want_cpu_sink,
        ops.core().has_pending_frame_captures(),
        ops.core().srgb_blend(),
        s.renderer.srgb_blend(),
        s.config.pixel_format,
        s.config.scale,
        (s.wp, s.hp),
        sink_index,
        time_s,
        s.gpu,
        s.gpu_sink,
        s.sink_failed,
    ) {
        Ok(frame) => frame,
        Err(err) => {
            ops.fail_pending_captures(None, &err);
            end_frame_attempt(s.reports, &mut frame_scope, saved_attempt);
            return Err(err);
        }
    };

    let encode_start = crate::time::now();
    let mut encoder = s.gpu.device.create_command_encoder(&Default::default());
    let has_comp = ops.has_comp();
    let draw_start = crate::time::now();
    #[cfg(not(target_arch = "wasm32"))]
    let mut recorded_gpu_timestamps = false;
    let (draw_ms, alpha_ms, capture_batch, copied_to_target) = {
        let (out_texture, out_view) = match acquired.as_ref() {
            Some(gf) if !hdr_encode => (&gf.texture, &gf.view),
            _ => (s.target.texture(), &s.target.view),
        };
        let view = s.alpha.as_ref().map_or(out_view, |a| &a.view);
        if has_comp {
            let _encode = StageGuard::enter(FrameStage::Encode);
            #[cfg(not(target_arch = "wasm32"))]
            let bracketed = s
                .gpu_timer
                .as_ref()
                .is_some_and(|timer| timer.write_begin(&mut encoder));
            ops.render_comp(crate::frame::compositor::CompositorArgs {
                device: &s.gpu.device,
                queue: &s.gpu.queue,
                encoder: &mut encoder,
                target: view,
                format: *s.target_format,
                size: (s.wp, s.hp),
                dt,
                update_ms,
                ui: s.renderer,
            });
            #[cfg(not(target_arch = "wasm32"))]
            if bracketed && let Some(timer) = s.gpu_timer.as_ref() {
                timer.write_end(&mut encoder);
                recorded_gpu_timestamps = true;
            }
        } else {
            let did_ts = encode_default_ui_pass_core(
                ops.core_mut(),
                s.gpu,
                s.renderer,
                &mut encoder,
                view,
                (s.wp, s.hp),
                #[cfg(not(target_arch = "wasm32"))]
                s.gpu_timer.as_ref(),
            );
            #[cfg(not(target_arch = "wasm32"))]
            { recorded_gpu_timestamps = did_ts; }
            #[cfg(target_arch = "wasm32")]
            let _ = did_ts;
        }
        let draw_ms = sanitize_ms(draw_start.elapsed().as_secs_f64() * 1000.0);
        let (alpha_ms, capture_batch, copied_to_target) = post_draw_encode_core(
            ops.core_mut(),
            s.gpu,
            &mut encoder,
            s.alpha.as_ref(),
            s.target,
            out_texture,
            out_view,
            *s.target_format,
            (s.wp, s.hp),
            s.config.scale,
            acquired.is_some(),
            hdr_encode,
            want_cpu_sink,
        );
        (draw_ms, alpha_ms, capture_batch, copied_to_target)
    };

    let submit_out = match submit_and_deliver_core(
        ops.core_mut(),
        s.gpu,
        s.renderer,
        s.target,
        s.alpha.as_ref(),
        #[cfg(not(target_arch = "wasm32"))]
        s.gpu_timer.as_mut(),
        #[cfg(not(target_arch = "wasm32"))]
        recorded_gpu_timestamps,
        s.gpu_sink,
        s.frame_sink,
        s.frame_sink_used,
        s.sink_failed,
        s.sink_frame_index,
        s.reports,
        #[cfg(not(target_arch = "wasm32"))]
        s.target_has_readback_frame,
        #[cfg(not(target_arch = "wasm32"))]
        s.cached_raw_readback,
        SubmitArgs {
            encoder,
            acquired,
            capture_batch,
            copied_to_target,
            deliver_sinks,
            want_cpu_sink,
            #[cfg(not(target_arch = "wasm32"))]
            target_format: *s.target_format,
            #[cfg(not(target_arch = "wasm32"))]
            wp: s.wp,
            #[cfg(not(target_arch = "wasm32"))]
            hp: s.hp,
            #[cfg(not(target_arch = "wasm32"))]
            scale: s.config.scale,
            #[cfg(not(target_arch = "wasm32"))]
            sink_index,
            #[cfg(not(target_arch = "wasm32"))]
            time_s,
            encode_start,
            upload_ms,
            merge_sampled_surfaces: !record,
        },
    ) {
        Ok(out) => out,
        Err(err) => {
            if err.fail_captures {
                ops.fail_pending_captures(err.batch, &err.message);
            }
            end_frame_attempt(s.reports, &mut frame_scope, saved_attempt);
            return Err(err.message);
        }
    };

    if let Some(scope) = frame_scope.as_mut() {
        scope.end();
    }
    Ok(finish_timings_core(
        ops.core(),
        s.renderer,
        s.stage_acc,
        s.reports,
        s.prev_layer_allocations,
        s.frame_index,
        s.time_s,
        s.virtual_clock_s,
        s.rendered_any,
        s.last_timings,
        s.timings_history,
        s.record_history,
        FinishTimingsArgs {
            saved_attempt,
            encoded_stamp: submit_out.encoded_stamp,
            frame_start,
            frame_index,
            time_s,
            dt,
            update_ms,
            upload_ms,
            draw_ms,
            alpha_ms,
            submit_ms: submit_out.submit_ms,
            encode_ms: submit_out.encode_ms,
            gpu_ms: submit_out.gpu_ms,
            has_comp,
            settle_passes,
            settled,
            record,
        },
    ))
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
pub(super) fn deliver_shuttered_sinks_dyn(
    s: &mut StepperRefs<'_>,
    rt_srgb_blend: bool,
    time_s: f64,
) -> Result<(), String> {
    deliver_shuttered_sinks_core(
        rt_srgb_blend,
        s.gpu,
        s.renderer,
        s.target,
        s.alpha.is_none(),
        *s.target_format,
        (s.wp, s.hp),
        s.config,
        s.shutter_accum,
        s.frame_sink,
        s.frame_sink_used,
        s.gpu_sink,
        s.sink_failed,
        s.sink_frame_index,
        time_s,
    )
}

impl<S: 'static> HeadlessStepper<S> {
    #[inline(never)]
    pub(super) fn split_stepper_parts(&mut self) -> (StepperRefs<'_>, StepperRuntimeAdapter<'_, S>) {
        let inner = &mut *self.inner;
        (
            StepperRefs {
                wake: &inner.wake,
                window_key: &inner.window_key,
                on_ready: &mut inner.on_ready,
                reports: &mut inner.reports,
                observability: &inner.observability,
                stage_acc: &inner.stage_acc,
                renderer: &mut inner.renderer,
                gpu: &inner.gpu,
                target: &mut inner.target,
                alpha: &mut inner.alpha,
                #[cfg(not(target_arch = "wasm32"))]
                gpu_timer: &mut inner.gpu_timer,
                frame_sink: &mut inner.frame_sink,
                frame_sink_used: &mut inner.frame_sink_used,
                gpu_sink: &mut inner.gpu_sink,
                sink_failed: &mut inner.sink_failed,
                sink_frame_index: &mut inner.sink_frame_index,
                config: &inner.config,
                target_format: &mut inner.target_format,
                wp: inner.wp,
                hp: inner.hp,
                frame_index: &mut inner.frame_index,
                time_s: &mut inner.time_s,
                virtual_clock_s: &mut inner.virtual_clock_s,
                shutter_accum: &mut inner.shutter_accum,
                rendered_any: &mut inner.rendered_any,
                #[cfg(not(target_arch = "wasm32"))]
                target_has_readback_frame: &mut inner.target_has_readback_frame,
                #[cfg(not(target_arch = "wasm32"))]
                cached_raw_readback: &mut inner.cached_raw_readback,
                last_timings: &mut inner.last_timings,
                prev_layer_allocations: &mut inner.prev_layer_allocations,
                timings_history: &mut inner.timings_history,
                record_history: inner.record_history,
            },
            StepperRuntimeAdapter {
                rt: &mut inner.rt,
                shared: &inner.shared,
                comp: &mut inner.comp,
                settle_ready: &mut inner.settle_ready,
            },
        )
    }

    #[inline]
    #[doc(hidden)] pub fn ensure_sinks_healthy(&self) -> Result<(), String> {
        ensure_sinks_healthy_core(self.inner.sink_failed)
    }

    #[inline]
    #[doc(hidden)] pub fn step_intermediate(
        &mut self,
        dt: f64,
        frame_index: u64,
        time_s: f64,
        is_first_frame: bool,
    ) -> Result<(), String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        step_intermediate_dyn(&mut s, &mut ops, StepperStepParams { dt, frame_index, time_s, is_first_frame })
    }

    #[inline]
    #[doc(hidden)] pub fn execute_rendered_frame(
        &mut self,
        dt: f64,
        frame_index: u64,
        time_s: f64,
        is_first_frame: bool,
    ) -> Result<PassTimings, String> {
        self.inner.shutter_accum.clear();
        self.execute_rendered_frame_inner(dt, frame_index, time_s, is_first_frame, true, true)
    }

    #[inline]
    #[doc(hidden)] pub fn execute_rendered_frame_inner(
        &mut self,
        dt: f64,
        frame_index: u64,
        time_s: f64,
        is_first_frame: bool,
        record: bool,
        deliver_sinks: bool,
    ) -> Result<PassTimings, String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        execute_rendered_frame_dyn(
            &mut s,
            &mut ops,
            StepperFrameParams {
                step: StepperStepParams { dt, frame_index, time_s, is_first_frame },
                record,
                deliver_sinks,
            },
        )
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn deliver_shuttered_sinks(&mut self, time_s: f64) -> Result<(), String> {
        let (mut s, ops) = self.split_stepper_parts();
        deliver_shuttered_sinks_dyn(&mut s, ops.core().srgb_blend(), time_s)
    }
}

fn end_frame_attempt(
    reports: &mut FrameReports,
    frame_scope: &mut Option<FrameStageScope>,
    saved_attempt: Option<rune_present::timing::encoded::SavedAttempt>,
) {
    if let Some(scope) = frame_scope.as_mut() {
        scope.end();
    }
    if let Some(saved) = saved_attempt {
        reports.end_attempt(saved);
    }
}
