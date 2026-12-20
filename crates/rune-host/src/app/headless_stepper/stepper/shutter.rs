//! Multi-subframe shutter execution for [`HeadlessStepper`].

#[cfg(not(target_arch = "wasm32"))]
use crate::time::Instant;

use crate::app::args::Shutter;
use crate::app::headless_stepper::rgba::{LinearRgbaFrame, RgbaFrame};
use crate::app::headless_stepper::shutter::ShutterAccumulator;
use crate::app::headless_stepper::timings::PassTimings;

use super::frame::{StepperRefs, StepperRuntimeOps, StepperStepParams, step_intermediate_dyn};
#[cfg(not(target_arch = "wasm32"))]
use super::frame::{StepperFrameParams, deliver_shuttered_sinks_dyn, execute_rendered_frame_dyn};
#[cfg(not(target_arch = "wasm32"))]
use super::render::ensure_sinks_healthy_core;
use super::{HeadlessStepper, checked_seek_steps};

#[cfg(not(target_arch = "wasm32"))]
fn merge_shutter_timings(acc: &mut Option<PassTimings>, sub: PassTimings, frame_index: u64, time_s: f64) {
    match acc {
        None => {
            let mut first = sub;
            first.frame_index = frame_index;
            first.time_s = time_s;
            *acc = Some(first);
        }
        Some(total) => {
            total.update_ms += sub.update_ms;
            total.layout_ms += sub.layout_ms;
            total.paint_ms += sub.paint_ms;
            total.encode_ms += sub.encode_ms;
            total.gpu_ms = match (total.gpu_ms, sub.gpu_ms) {
                (Some(a), Some(b)) => Some(a + b),
                (Some(a), None) | (None, Some(a)) => Some(a),
                (None, None) => None,
            };
            total.instance_count = sub.instance_count;
            total.extra_passes = total.extra_passes.saturating_add(sub.extra_passes);
            total.layer_targets = sub.layer_targets;
            total.layer_bytes = sub.layer_bytes;
            total.layer_allocations = total.layer_allocations.saturating_add(sub.layer_allocations);
            total.cache_hits = total.cache_hits.saturating_add(sub.cache_hits);
            total.cache_misses = total.cache_misses.saturating_add(sub.cache_misses);
            total.cache_counts = sub.cache_counts;
            total.settle_passes = total.settle_passes.saturating_add(sub.settle_passes);
            total.settled &= sub.settled;
            for pass in sub.passes {
                if let Some(existing) = total.passes.iter_mut().find(|p| p.name == pass.name) {
                    existing.cpu_ms += pass.cpu_ms;
                    existing.gpu_ms = match (existing.gpu_ms, pass.gpu_ms) {
                        (Some(a), Some(b)) => Some(a + b),
                        (Some(a), None) | (None, Some(a)) => Some(a),
                        (None, None) => None,
                    };
                    existing.pass_count = existing.pass_count.saturating_add(pass.pass_count);
                } else {
                    total.passes.push(pass);
                }
            }
        }
    }
}

#[inline(never)]
fn read_shutter_rgba_core(accum: &ShutterAccumulator, width: u32, height: u32) -> Option<RgbaFrame> {
    (accum.sample_count() > 0).then(|| RgbaFrame {
        width,
        height,
        bytes: accum.resolve_srgb_rgba8(),
    })
}

#[inline(never)]
fn read_shutter_linear_core(
    accum: &ShutterAccumulator,
    width: u32,
    height: u32,
    premul: bool,
    format: rune_gpu::TextureFormat,
    srgb_blend: bool,
) -> Option<LinearRgbaFrame> {
    (accum.sample_count() > 0).then(|| LinearRgbaFrame {
        width,
        height,
        rgba: accum.resolve_linear_f32(premul),
        raw_bytes: accum.resolve_target_bytes(format, premul, srgb_blend),
        format,
    })
}

#[inline(never)]
pub(super) fn step_frame_shuttered_dyn(
    s: &mut StepperRefs<'_>,
    ops: &mut dyn StepperRuntimeOps,
    shutter: Shutter,
) -> Result<PassTimings, String> {
    let is_first = !*s.rendered_any;
    let (next_index, next_time) = if is_first {
        (0, 0.0)
    } else {
        let idx = s.frame_index.saturating_add(1);
        (idx, idx as f64 / s.config.fps)
    };
    execute_shuttered_frame_dyn(s, ops, shutter, next_index, next_time, is_first)
}

#[inline(never)]
pub(super) fn step_by_shuttered_dyn(
    s: &mut StepperRefs<'_>,
    ops: &mut dyn StepperRuntimeOps,
    shutter: Shutter,
    dt: f64,
) -> Result<PassTimings, String> {
    if !*s.rendered_any {
        if dt <= 1e-12 {
            return execute_shuttered_frame_dyn(s, ops, shutter, 0, 0.0, true);
        }
        step_intermediate_dyn(
            s,
            ops,
            StepperStepParams { dt: 0.0, frame_index: 0, time_s: 0.0, is_first_frame: true },
        )?;
        return execute_shuttered_frame_dyn(s, ops, shutter, 1, dt, false);
    }
    let next_index = s.frame_index.saturating_add(1);
    let next_time = *s.time_s + dt;
    execute_shuttered_frame_dyn(s, ops, shutter, next_index, next_time, false)
}

#[inline(never)]
pub(super) fn seek_to_frame_shuttered_dyn(
    s: &mut StepperRefs<'_>,
    ops: &mut dyn StepperRuntimeOps,
    shutter: Shutter,
    target_frame: u64,
) -> Result<PassTimings, String> {
    let dt = 1.0 / s.config.fps;
    if !*s.rendered_any {
        if target_frame == 0 {
            return execute_shuttered_frame_dyn(s, ops, shutter, 0, 0.0, true);
        }
        step_intermediate_dyn(
            s,
            ops,
            StepperStepParams { dt: 0.0, frame_index: 0, time_s: 0.0, is_first_frame: true },
        )?;
    } else if target_frame == *s.frame_index {
        let (idx, t) = (*s.frame_index, *s.time_s);
        return execute_shuttered_frame_dyn(s, ops, shutter, idx, t, false);
    }
    while *s.frame_index + 1 < target_frame {
        let next_idx = *s.frame_index + 1;
        let next_t = next_idx as f64 * dt;
        let step_dt = (next_t - *s.virtual_clock_s).max(0.0);
        step_intermediate_dyn(
            s,
            ops,
            StepperStepParams { dt: step_dt, frame_index: next_idx, time_s: next_t, is_first_frame: false },
        )?;
    }
    execute_shuttered_frame_dyn(s, ops, shutter, target_frame, target_frame as f64 * dt, false)
}

#[inline(never)]
pub(super) fn seek_to_time_shuttered_dyn(
    s: &mut StepperRefs<'_>,
    ops: &mut dyn StepperRuntimeOps,
    shutter: Shutter,
    target_time_s: f64,
) -> Result<PassTimings, String> {
    if !*s.rendered_any && target_time_s <= 1e-12 {
        return execute_shuttered_frame_dyn(s, ops, shutter, 0, 0.0, true);
    }
    if *s.rendered_any && (target_time_s - *s.time_s).abs() <= 1e-12 {
        let (idx, t) = (*s.frame_index, *s.time_s);
        return execute_shuttered_frame_dyn(s, ops, shutter, idx, t, false);
    }
    let dt = 1.0 / s.config.fps;
    let from_s = if *s.rendered_any { *s.time_s } else { 0.0 };
    let (_, full_steps, _, has_remainder) = checked_seek_steps(from_s, target_time_s, dt)?;
    if !*s.rendered_any {
        step_intermediate_dyn(
            s,
            ops,
            StepperStepParams { dt: 0.0, frame_index: 0, time_s: 0.0, is_first_frame: true },
        )?;
    }
    if full_steps == 0 {
        let next_idx = s.frame_index.saturating_add(1);
        return execute_shuttered_frame_dyn(s, ops, shutter, next_idx, target_time_s, false);
    }
    let intermediate_steps = if has_remainder { full_steps } else { full_steps.saturating_sub(1) };
    for _ in 0..intermediate_steps {
        let next_idx = s.frame_index.saturating_add(1);
        let next_t = *s.time_s + dt;
        let step_dt = (next_t - *s.virtual_clock_s).max(0.0);
        step_intermediate_dyn(
            s,
            ops,
            StepperStepParams { dt: step_dt, frame_index: next_idx, time_s: next_t, is_first_frame: false },
        )?;
    }
    let final_idx = s.frame_index.saturating_add(1);
    execute_shuttered_frame_dyn(s, ops, shutter, final_idx, target_time_s, false)
}

#[inline(never)]
fn execute_shuttered_frame_dyn(
    s: &mut StepperRefs<'_>,
    ops: &mut dyn StepperRuntimeOps,
    shutter: Shutter,
    frame_index: u64,
    nominal_time_s: f64,
    is_first_frame: bool,
) -> Result<PassTimings, String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, ops, shutter, frame_index, nominal_time_s, is_first_frame);
        Err("blocking GPU readback is unsupported on web".into())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        ensure_sinks_healthy_core(*s.sink_failed)?;
        s.shutter_accum.begin(s.wp, s.hp);
        let frame_start = crate::time::now();
        let mut frame_scope = s.observability.enter_frame(s.reports);
        let saved_attempt = frame_scope.saved_attempt();
        let result = (|| -> Result<(Option<PassTimings>, Option<Instant>), String> {
            let mut combined: Option<PassTimings> = None;
            let mut encoded_stamp = None;
            for sub in 0..shutter.samples {
                let sub_t = shutter.sample_time_from(nominal_time_s, sub, s.config.fps);
                let sub_dt = (sub_t - *s.virtual_clock_s).max(0.0);
                let sub_timings = execute_rendered_frame_dyn(
                    s,
                    ops,
                    StepperFrameParams {
                        step: StepperStepParams {
                            dt: sub_dt,
                            frame_index,
                            time_s: sub_t,
                            is_first_frame: is_first_frame && sub == 0,
                        },
                        record: false,
                        deliver_sinks: false,
                    },
                )?;
                encoded_stamp = s.reports.stamp();
                *s.virtual_clock_s += sub_dt;
                let raw = s.target.read(&s.gpu.device);
                s.shutter_accum.accumulate_raw(
                    &raw,
                    *s.target_format,
                    s.alpha.is_none(),
                    s.renderer.srgb_blend(),
                );
                merge_shutter_timings(&mut combined, sub_timings, frame_index, nominal_time_s);
            }
            deliver_shuttered_sinks_dyn(s, ops.core().srgb_blend(), nominal_time_s)?;
            Ok((combined, encoded_stamp))
        })();
        frame_scope.end();
        let (combined, encoded_stamp) = match result {
            Ok(out) => out,
            Err(err) => {
                s.reports.end_attempt(saved_attempt);
                return Err(err);
            }
        };
        let timings = combined.unwrap_or_else(|| PassTimings {
            frame_index,
            time_s: nominal_time_s,
            ..PassTimings::default()
        });
        s.reports.set_cache_counts(timings.cache_counts);
        let _ = s.reports.drawn(encoded_stamp, None, frame_start, timings.update_ms);
        s.reports.end_attempt(saved_attempt);
        *s.frame_index = frame_index;
        *s.time_s = nominal_time_s;
        *s.rendered_any = true;
        *s.cached_raw_readback = None;
        *s.last_timings = Some(timings.clone());
        if s.record_history {
            s.timings_history.push(timings.clone());
        }
        Ok(timings)
    }
}

impl<S: 'static> HeadlessStepper<S> {
    #[inline]
    #[doc(hidden)] pub fn active_shutter(&self) -> Option<Shutter> {
        self.inner.config.shutter.filter(|s| s.is_active())
    }

    #[inline]
    #[doc(hidden)] pub fn read_shutter_rgba(&self) -> Option<RgbaFrame> {
        read_shutter_rgba_core(&self.inner.shutter_accum, self.inner.wp, self.inner.hp)
    }

    #[inline]
    #[doc(hidden)] pub fn read_shutter_linear(&self) -> Option<LinearRgbaFrame> {
        read_shutter_linear_core(
            &self.inner.shutter_accum,
            self.inner.wp,
            self.inner.hp,
            self.inner.alpha.is_none(),
            self.inner.target_format,
            self.inner.renderer.srgb_blend(),
        )
    }

    #[inline]
    #[doc(hidden)] pub fn step_frame_shuttered(&mut self, shutter: Shutter) -> Result<PassTimings, String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        step_frame_shuttered_dyn(&mut s, &mut ops, shutter)
    }

    #[inline]
    #[doc(hidden)] pub fn step_by_shuttered(
        &mut self,
        shutter: Shutter,
        dt: f64,
    ) -> Result<PassTimings, String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        step_by_shuttered_dyn(&mut s, &mut ops, shutter, dt)
    }

    #[inline]
    #[doc(hidden)] pub fn seek_to_frame_shuttered(&mut self, shutter: Shutter, target_frame: u64) -> Result<PassTimings, String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        seek_to_frame_shuttered_dyn(&mut s, &mut ops, shutter, target_frame)
    }

    #[inline]
    #[doc(hidden)] pub fn seek_to_time_shuttered(&mut self, shutter: Shutter, target_time_s: f64) -> Result<PassTimings, String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        seek_to_time_shuttered_dyn(&mut s, &mut ops, shutter, target_time_s)
    }
}
