//! Multi-subframe execution driver for `--shutter` headless CLI capture.

use crate::time::Instant;

use super::Shutter;
use super::super::capture::OutputSink;
use super::super::frame::HeadlessLoop;
use super::super::windows::HostedWindow;

#[path = "driver/capture.rs"]
mod capture;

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
