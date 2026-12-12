//! Multi-subframe execution drivers for `--shutter` headless CLI capture and
//! [`super::super::HeadlessStepper`].

use crate::time::Instant;

use super::Shutter;
use super::super::capture::OutputSink;
use super::super::frame::{HeadlessLoop, SETTLE_PASSES, SettleReadyOutcome};
use super::super::rgba::{LinearRgbaFrame, RgbaFrame};
use super::super::stepper::HeadlessStepper;
use super::super::timings::PassTimings;
use super::super::windows::HostedWindow;

#[path = "driver/capture.rs"]
mod capture;

/// Maximum sleep interval between `App::settle_ready` polls during a shuttered frame.
const SETTLE_POLL_STEP: std::time::Duration = std::time::Duration::from_millis(2);

impl HeadlessLoop<'_> {
    #[inline]
    pub(in crate::tooling::headless) fn active_shutter(&self) -> Option<Shutter> {
        self.args.shutter.filter(|s| s.is_active())
    }

    #[inline]
    pub(in crate::tooling::headless) fn step_delta_for(&mut self, first_frame: bool, real_t: f64) -> f64 {
        self.shutter_accum.clear();
        if first_frame {
            if self.active_shutter().is_some() { self.virtual_clock_s = real_t; }
            0.0
        } else if self.active_shutter().is_some() {
            let delta = (real_t - self.virtual_clock_s).max(0.0);
            self.virtual_clock_s += delta;
            delta
        } else {
            self.dt
        }
    }
}

/// Runs a shutter-averaged captured frame when `--shutter` is active and frame `k` produces pixel
/// or GPU-sink output. Returns `true` if handled, or `false` to run the single-sample path.
#[allow(clippy::too_many_arguments)]
pub(in crate::tooling::headless) fn try_run_shuttered_frame(
    state: &mut HeadlessLoop<'_>,
    win: &mut HostedWindow,
    sink: &mut OutputSink<'_>,
    k: usize,
    real_t: f64,
    fps: f64,
    frame_start: Instant,
    script_had_events: bool,
    requested_place: &mut Option<crate::windows::PlaceRequest>,
    #[cfg(feature = "frame-profile")]
    fp: (u64, u64, Option<crate::frame::profile::ThreadCpuMark>, usize),
) -> bool {
    let Some(shutter) = state.active_shutter() else { return false };
    let shot = state.frame_shot(k);
    let first_pixels = state.args.first_pixels && k == 0;
    let want_pixels = shot.dump || shot.video || shot.sink || shot.snap || first_pixels;
    let in_gpu_range = state.has_gpu_sink()
        && k >= state.start_frame
        && k < state.start_frame.saturating_add(state.frames);
    if !want_pixels && !in_gpu_range {
        return false;
    }
    capture::run_shuttered_frame(
        state,
        win,
        sink,
        ShutteredFrameCtx {
            k,
            real_t,
            fps,
            shutter,
            frame_start,
            script_had_events,
            requested_place: requested_place.take(),
            want_pixels,
            first_pixels,
            in_gpu_range,
            #[cfg(feature = "frame-profile")]
            fp_alloc0: fp.0,
            #[cfg(feature = "frame-profile")]
            fp_commits0: fp.1,
            #[cfg(feature = "frame-profile")]
            fp_cpu0: fp.2,
            #[cfg(feature = "frame-profile")]
            fp_events: fp.3,
        },
    );
    true
}

/// Per-frame parameters for driving a shutter-averaged captured frame in `run_headless_pool`.
struct ShutteredFrameCtx {
    k: usize,
    real_t: f64,
    fps: f64,
    shutter: Shutter,
    frame_start: Instant,
    script_had_events: bool,
    requested_place: Option<crate::windows::PlaceRequest>,
    want_pixels: bool,
    first_pixels: bool,
    in_gpu_range: bool,
    #[cfg(feature = "frame-profile")]
    fp_alloc0: u64,
    #[cfg(feature = "frame-profile")]
    fp_commits0: u64,
    #[cfg(feature = "frame-profile")]
    fp_cpu0: Option<crate::frame::profile::ThreadCpuMark>,
    #[cfg(feature = "frame-profile")]
    fp_events: usize,
}

fn wait_settle_ready_app(
    state: &mut HeadlessLoop<'_>,
    win: &mut HostedWindow,
    k: usize,
    real_t: f64,
    timeout: std::time::Duration,
    animating: &mut bool,
) -> SettleReadyOutcome {
    let start = crate::time::now();
    if win.app.is_settle_ready() {
        return SettleReadyOutcome { ready: true, timed_out: false, wait_ms: 0.0 };
    }
    let deadline = start.checked_add(timeout);
    loop {
        let remaining = deadline.map(|d| d.saturating_duration_since(crate::time::now()));
        match remaining {
            Some(r) if r.is_zero() => {}
            Some(r) => { state.wake.wait_timeout(r.min(SETTLE_POLL_STEP)); }
            None => { state.wake.wait_timeout(SETTLE_POLL_STEP); }
        }
        win.shortcuts.drain();
        win.menus.drain();
        win.app.drain_updates(&mut win.menus);
        let ready_before = win.app.is_settle_ready();
        *animating = win.app.frame(0.0);
        if let (_, Some(settled)) = win.app.settle_layout_passes(SETTLE_PASSES) {
            *animating = settled;
        }
        if ready_before {
            return SettleReadyOutcome {
                ready: true,
                timed_out: false,
                wait_ms: start.elapsed().as_secs_f64() * 1000.0,
            };
        }
        if win.app.is_settle_ready() {
            win.shortcuts.drain();
            win.menus.drain();
            win.app.drain_updates(&mut win.menus);
            *animating = win.app.frame(0.0);
            if let (_, Some(settled)) = win.app.settle_layout_passes(SETTLE_PASSES) {
                *animating = settled;
            }
            return SettleReadyOutcome {
                ready: true,
                timed_out: false,
                wait_ms: start.elapsed().as_secs_f64() * 1000.0,
            };
        }
        if deadline.is_some_and(|d| crate::time::now() >= d) {
            let wait_ms = start.elapsed().as_secs_f64() * 1000.0;
            eprintln!(
                "rune: --settle timed out on frame {k} (t={real_t:.3}s) after {wait_ms:.1} ms waiting for settle_ready (capture may be incomplete)"
            );
            return SettleReadyOutcome { ready: false, timed_out: true, wait_ms };
        }
    }
}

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
    pub(in crate::tooling::headless) fn active_shutter(&self) -> Option<Shutter> {
        self.config.shutter.filter(|s| s.is_active())
    }

    pub(in crate::tooling::headless) fn read_shutter_rgba(&self) -> Option<RgbaFrame> {
        (self.shutter_accum.sample_count() > 0).then(|| RgbaFrame {
            width: self.wp,
            height: self.hp,
            bytes: self.shutter_accum.resolve_srgb_rgba8(),
        })
    }

    pub(in crate::tooling::headless) fn read_shutter_linear(&self) -> Option<LinearRgbaFrame> {
        (self.shutter_accum.sample_count() > 0).then(|| {
            let premul = self.alpha.is_none();
            LinearRgbaFrame {
                width: self.wp,
                height: self.hp,
                rgba: self.shutter_accum.resolve_linear_f32(premul),
                raw_bytes: self.shutter_accum.resolve_target_bytes(
                    self.target_format,
                    premul,
                    self.renderer.srgb_blend(),
                ),
                format: self.target_format,
            }
        })
    }

    pub(in crate::tooling::headless) fn step_frame_shuttered(&mut self, shutter: Shutter) -> Result<PassTimings, String> {
        let is_first = !self.rendered_any;
        let (next_index, next_time) = if is_first {
            (0, 0.0)
        } else {
            let idx = self.frame_index.saturating_add(1);
            (idx, idx as f64 / self.config.fps)
        };
        self.execute_shuttered_frame(shutter, next_index, next_time, is_first)
    }

    pub(in crate::tooling::headless) fn step_by_shuttered(
        &mut self,
        shutter: Shutter,
        dt: f64,
    ) -> Result<PassTimings, String> {
        if !self.rendered_any {
            if dt <= 1e-12 {
                return self.execute_shuttered_frame(shutter, 0, 0.0, true);
            }
            self.step_intermediate(0.0, 0, 0.0, true)?;
            return self.execute_shuttered_frame(shutter, 1, dt, false);
        }
        let next_index = self.frame_index.saturating_add(1);
        let next_time = self.time_s + dt;
        self.execute_shuttered_frame(shutter, next_index, next_time, false)
    }

    pub(in crate::tooling::headless) fn seek_to_frame_shuttered(&mut self, shutter: Shutter, target_frame: u64) -> Result<PassTimings, String> {
        let dt = 1.0 / self.config.fps;
        if !self.rendered_any {
            if target_frame == 0 {
                return self.execute_shuttered_frame(shutter, 0, 0.0, true);
            }
            self.step_intermediate(0.0, 0, 0.0, true)?;
        } else if target_frame == self.frame_index {
            return self.execute_shuttered_frame(shutter, self.frame_index, self.time_s, false);
        }
        while self.frame_index + 1 < target_frame {
            let next_idx = self.frame_index + 1;
            let next_t = next_idx as f64 * dt;
            let step_dt = (next_t - self.virtual_clock_s).max(0.0);
            self.step_intermediate(step_dt, next_idx, next_t, false)?;
        }
        self.execute_shuttered_frame(shutter, target_frame, target_frame as f64 * dt, false)
    }

    pub(in crate::tooling::headless) fn seek_to_time_shuttered(&mut self, shutter: Shutter, target_time_s: f64) -> Result<PassTimings, String> {
        if !self.rendered_any && target_time_s <= 1e-12 {
            return self.execute_shuttered_frame(shutter, 0, 0.0, true);
        }
        if self.rendered_any && (target_time_s - self.time_s).abs() <= 1e-12 {
            return self.execute_shuttered_frame(shutter, self.frame_index, self.time_s, false);
        }
        if !self.rendered_any {
            self.step_intermediate(0.0, 0, 0.0, true)?;
        }
        let dt = 1.0 / self.config.fps;
        let delta = (target_time_s - self.time_s).max(0.0);
        let full_steps = ((delta / dt) + 1e-9).floor() as u64;
        let remainder = target_time_s - (self.time_s + full_steps as f64 * dt);
        let has_remainder = remainder > 1e-9;
        if full_steps == 0 {
            let next_idx = self.frame_index.saturating_add(1);
            return self.execute_shuttered_frame(shutter, next_idx, target_time_s, false);
        }
        let intermediate_steps = if has_remainder { full_steps } else { full_steps.saturating_sub(1) };
        for _ in 0..intermediate_steps {
            let next_idx = self.frame_index.saturating_add(1);
            let next_t = self.time_s + dt;
            let step_dt = (next_t - self.virtual_clock_s).max(0.0);
            self.step_intermediate(step_dt, next_idx, next_t, false)?;
        }
        let final_idx = self.frame_index.saturating_add(1);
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
            self.shutter_accum.begin(self.wp, self.hp);
            let mut combined: Option<PassTimings> = None;
            for sub in 0..shutter.samples {
                let sub_t = shutter.sample_time_from(nominal_time_s, sub, self.config.fps);
                let sub_dt = (sub_t - self.virtual_clock_s).max(0.0);
                let sub_timings = self.execute_rendered_frame_inner(
                    sub_dt,
                    frame_index,
                    sub_t,
                    is_first_frame && sub == 0,
                    false,
                    false,
                )?;
                self.virtual_clock_s += sub_dt;
                let raw = self.target.read(&self.gpu.device);
                self.shutter_accum.accumulate_raw(
                    &raw,
                    self.target_format,
                    self.alpha.is_none(),
                    self.renderer.srgb_blend(),
                );
                merge_shutter_timings(&mut combined, sub_timings, frame_index, nominal_time_s);
            }
            self.deliver_shuttered_sinks(nominal_time_s)?;
            let timings = combined.unwrap_or(PassTimings { frame_index, time_s: nominal_time_s, ..PassTimings::default() });
            self.frame_index = frame_index;
            self.time_s = nominal_time_s;
            self.rendered_any = true;
            self.cached_raw_readback = None;
            self.last_timings = Some(timings.clone());
            if self.record_history {
                self.timings_history.push(timings.clone());
            }
            Ok(timings)
        }
    }
}
