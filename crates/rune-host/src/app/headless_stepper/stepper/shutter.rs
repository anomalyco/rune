//! Multi-subframe shutter execution for [`HeadlessStepper`].

#[cfg(not(target_arch = "wasm32"))]
use crate::time::Instant;

use crate::app::args::Shutter;
use crate::app::headless_stepper::rgba::{LinearRgbaFrame, RgbaFrame};
use crate::app::headless_stepper::timings::PassTimings;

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

impl<S: 'static> HeadlessStepper<S> {
    #[inline]
    #[doc(hidden)] pub fn active_shutter(&self) -> Option<Shutter> {
        self.inner.config.shutter.filter(|s| s.is_active())
    }

    #[doc(hidden)] pub fn read_shutter_rgba(&self) -> Option<RgbaFrame> {
        (self.inner.shutter_accum.sample_count() > 0).then(|| RgbaFrame {
            width: self.inner.wp,
            height: self.inner.hp,
            bytes: self.inner.shutter_accum.resolve_srgb_rgba8(),
        })
    }

    #[doc(hidden)] pub fn read_shutter_linear(&self) -> Option<LinearRgbaFrame> {
        (self.inner.shutter_accum.sample_count() > 0).then(|| {
            let premul = self.inner.alpha.is_none();
            LinearRgbaFrame {
                width: self.inner.wp,
                height: self.inner.hp,
                rgba: self.inner.shutter_accum.resolve_linear_f32(premul),
                raw_bytes: self.inner.shutter_accum.resolve_target_bytes(
                    self.inner.target_format,
                    premul,
                    self.inner.renderer.srgb_blend(),
                ),
                format: self.inner.target_format,
            }
        })
    }

    #[doc(hidden)] pub fn step_frame_shuttered(&mut self, shutter: Shutter) -> Result<PassTimings, String> {
        let is_first = !self.inner.rendered_any;
        let (next_index, next_time) = if is_first {
            (0, 0.0)
        } else {
            let idx = self.inner.frame_index.saturating_add(1);
            (idx, idx as f64 / self.inner.config.fps)
        };
        self.execute_shuttered_frame(shutter, next_index, next_time, is_first)
    }

    #[doc(hidden)] pub fn step_by_shuttered(
        &mut self,
        shutter: Shutter,
        dt: f64,
    ) -> Result<PassTimings, String> {
        if !self.inner.rendered_any {
            if dt <= 1e-12 {
                return self.execute_shuttered_frame(shutter, 0, 0.0, true);
            }
            self.step_intermediate(0.0, 0, 0.0, true)?;
            return self.execute_shuttered_frame(shutter, 1, dt, false);
        }
        let next_index = self.inner.frame_index.saturating_add(1);
        let next_time = self.inner.time_s + dt;
        self.execute_shuttered_frame(shutter, next_index, next_time, false)
    }

    #[doc(hidden)] pub fn seek_to_frame_shuttered(&mut self, shutter: Shutter, target_frame: u64) -> Result<PassTimings, String> {
        let dt = 1.0 / self.inner.config.fps;
        if !self.inner.rendered_any {
            if target_frame == 0 {
                return self.execute_shuttered_frame(shutter, 0, 0.0, true);
            }
            self.step_intermediate(0.0, 0, 0.0, true)?;
        } else if target_frame == self.inner.frame_index {
            return self.execute_shuttered_frame(shutter, self.inner.frame_index, self.inner.time_s, false);
        }
        while self.inner.frame_index + 1 < target_frame {
            let next_idx = self.inner.frame_index + 1;
            let next_t = next_idx as f64 * dt;
            let step_dt = (next_t - self.inner.virtual_clock_s).max(0.0);
            self.step_intermediate(step_dt, next_idx, next_t, false)?;
        }
        self.execute_shuttered_frame(shutter, target_frame, target_frame as f64 * dt, false)
    }

    #[doc(hidden)] pub fn seek_to_time_shuttered(&mut self, shutter: Shutter, target_time_s: f64) -> Result<PassTimings, String> {
        if !self.inner.rendered_any && target_time_s <= 1e-12 {
            return self.execute_shuttered_frame(shutter, 0, 0.0, true);
        }
        if self.inner.rendered_any && (target_time_s - self.inner.time_s).abs() <= 1e-12 {
            return self.execute_shuttered_frame(shutter, self.inner.frame_index, self.inner.time_s, false);
        }
        let dt = 1.0 / self.inner.config.fps;
        let from_s = if self.inner.rendered_any { self.inner.time_s } else { 0.0 };
        let (_, full_steps, _, has_remainder) = checked_seek_steps(from_s, target_time_s, dt)?;
        if !self.inner.rendered_any {
            self.step_intermediate(0.0, 0, 0.0, true)?;
        }
        if full_steps == 0 {
            let next_idx = self.inner.frame_index.saturating_add(1);
            return self.execute_shuttered_frame(shutter, next_idx, target_time_s, false);
        }
        let intermediate_steps = if has_remainder { full_steps } else { full_steps.saturating_sub(1) };
        for _ in 0..intermediate_steps {
            let next_idx = self.inner.frame_index.saturating_add(1);
            let next_t = self.inner.time_s + dt;
            let step_dt = (next_t - self.inner.virtual_clock_s).max(0.0);
            self.step_intermediate(step_dt, next_idx, next_t, false)?;
        }
        let final_idx = self.inner.frame_index.saturating_add(1);
        self.execute_shuttered_frame(shutter, final_idx, target_time_s, false)
    }

    fn execute_shuttered_frame(
        &mut self,
        shutter: Shutter,
        frame_index: u64,
        nominal_time_s: f64,
        is_first_frame: bool,
    ) -> Result<PassTimings, String> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (shutter, frame_index, nominal_time_s, is_first_frame);
            Err("blocking GPU readback is unsupported on web".into())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.ensure_sinks_healthy()?;
            self.inner.shutter_accum.begin(self.inner.wp, self.inner.hp);
            let frame_start = crate::time::now();
            let mut frame_scope = self.inner.observability.enter_frame(&mut self.inner.reports);
            let saved_attempt = frame_scope.saved_attempt();
            let result = (|| -> Result<(Option<PassTimings>, Option<Instant>), String> {
                let mut combined: Option<PassTimings> = None;
                let mut encoded_stamp = None;
                for sub in 0..shutter.samples {
                    let sub_t = shutter.sample_time_from(nominal_time_s, sub, self.inner.config.fps);
                    let sub_dt = (sub_t - self.inner.virtual_clock_s).max(0.0);
                    let sub_timings = self.execute_rendered_frame_inner(
                        sub_dt,
                        frame_index,
                        sub_t,
                        is_first_frame && sub == 0,
                        false,
                        false,
                    )?;
                    encoded_stamp = self.inner.reports.stamp();
                    self.inner.virtual_clock_s += sub_dt;
                    let raw = self.inner.target.read(&self.inner.gpu.device);
                    self.inner.shutter_accum.accumulate_raw(
                        &raw,
                        self.inner.target_format,
                        self.inner.alpha.is_none(),
                        self.inner.renderer.srgb_blend(),
                    );
                    merge_shutter_timings(&mut combined, sub_timings, frame_index, nominal_time_s);
                }
                self.deliver_shuttered_sinks(nominal_time_s)?;
                Ok((combined, encoded_stamp))
            })();
            frame_scope.end();
            let (combined, encoded_stamp) = match result {
                Ok(out) => out,
                Err(err) => {
                    self.inner.reports.end_attempt(saved_attempt);
                    return Err(err);
                }
            };
            let timings = combined.unwrap_or(PassTimings { frame_index, time_s: nominal_time_s, ..PassTimings::default() });
            self.inner.reports.set_cache_counts(timings.cache_counts);
            let _ = self.inner.reports.drawn(encoded_stamp, None, frame_start, timings.update_ms);
            self.inner.reports.end_attempt(saved_attempt);
            self.inner.frame_index = frame_index;
            self.inner.time_s = nominal_time_s;
            self.inner.rendered_any = true;
            self.inner.cached_raw_readback = None;
            self.inner.last_timings = Some(timings.clone());
            if self.inner.record_history {
                self.inner.timings_history.push(timings.clone());
            }
            Ok(timings)
        }
    }
}
