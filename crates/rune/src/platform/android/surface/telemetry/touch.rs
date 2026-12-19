//! Thin Android touch-latency coordination helpers shared across GPU `PageDraw`, `CpuSurface`,
//! and headless Android page tests.

use crate::frame::encoded::FrameReports;
use crate::frame::stage::{DrawnTouchTiming, TouchLatencyTracker};
use crate::time::Instant;

use super::AndroidGpuTelemetry;

/// Reads the host monotonic clock in nanoseconds (`0` on `wasm32` test targets where no host
/// monotonic nanosecond clock is exposed).
#[inline]
pub(crate) fn monotonic_now_ns() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::frame::host_clock::now_ns()
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

/// Clears any allocated [`TouchLatencyTracker`] without allocating when `slot` is `None`.
#[inline]
pub(crate) fn clear_touch_latency(slot: &mut Option<Box<TouchLatencyTracker>>) {
    if let Some(tracker) = slot.as_deref_mut() {
        tracker.clear();
    }
}

/// Latches pending touch samples at the start of a frame's runtime step when a gated observation
/// consumer is active; otherwise clears any previously allocated tracker.
#[inline]
pub(crate) fn latch_touch_latency(
    slot: &mut Option<Box<TouchLatencyTracker>>,
    reports: &FrameReports,
) {
    if let Some((gate_epoch, _)) = reports.obs_fast_path_target() {
        slot.get_or_insert_with(|| Box::new(TouchLatencyTracker::new()))
            .on_runtime_latch(gate_epoch);
    } else {
        clear_touch_latency(slot);
    }
}

/// Settles a `Drawn` frame on `slot`, reading `(now, host_clock::now_ns())` only when a touch
/// batch is actually attributed to the frame.
pub(crate) fn finish_touch_drawn(
    slot: &mut Option<Box<TouchLatencyTracker>>,
    gate_epoch: u64,
    seq: u64,
    encoded: Option<Instant>,
) -> Option<DrawnTouchTiming> {
    let tracker = slot.as_deref_mut()?;
    let Some(encode_at) = encoded else {
        tracker.clear();
        return None;
    };
    if tracker.would_emit_drawn(gate_epoch) {
        tracker.on_drawn(
            gate_epoch,
            seq,
            encode_at,
            crate::time::now(),
            monotonic_now_ns(),
        )
    } else {
        tracker.on_drawn(gate_epoch, seq, encode_at, encode_at, 0)
    }
}

/// Settles a touch-attributed `Drawn` frame on a backend without `VK_GOOGLE_display_timing`
/// (CPU fallback or headless tests), delivering `TouchEncoded` immediately and returning a
/// synchronous `TouchPresented(Unavailable)` to emit right after `FrameObservation::Encoded`.
#[cfg_attr(not(any(feature = "cpu-boot", test)), allow(dead_code))]
pub(crate) fn deliver_touch_drawn_unavailable(
    slot: &mut Option<Box<TouchLatencyTracker>>,
    reports: &FrameReports,
    encoded: Option<Instant>,
) -> Option<crate::TouchPresentTiming> {
    let Some((gate_epoch, seq)) = reports.obs_fast_path_target() else {
        clear_touch_latency(slot);
        return None;
    };
    let drawn = finish_touch_drawn(slot, gate_epoch, seq, encoded)?;
    reports.deliver_touch_encoded(&drawn.encoded);
    Some(drawn.pending.into_unavailable())
}

/// Settles a `Drawn` frame on the GPU path prior to `harvest_display_timings`, attaching touch
/// metadata to the armed `present_id` (or returning a synchronous `Unavailable` record when no
/// display timing tag is armed/pending).
pub(crate) fn stage_touch_drawn(
    slot: &mut Option<Box<TouchLatencyTracker>>,
    gpu_telemetry: &mut Option<Box<AndroidGpuTelemetry>>,
    gate_epoch: u64,
    current_seq: u64,
    encoded: Option<Instant>,
    armed_present_id: Option<u32>,
) -> (
    Option<crate::TouchEncodedTiming>,
    Option<crate::TouchPresentTiming>,
) {
    let Some(drawn) = finish_touch_drawn(slot, gate_epoch, current_seq, encoded) else {
        return (None, None);
    };
    let attached = armed_present_id.is_some_and(|id| {
        gpu_telemetry
            .as_deref_mut()
            .is_some_and(|tel| tel.attach_touch(id, drawn.pending))
    });
    let sync_present = (!attached).then(|| drawn.pending.into_unavailable());
    (Some(drawn.encoded), sync_present)
}

/// Delivers a touch-attributed `Unchanged` frame's `TouchEncoded` record immediately before
/// `FrameReports::unchanged`, or clears `slot` when observation is disabled.
pub(crate) fn deliver_touch_unchanged(
    slot: &mut Option<Box<TouchLatencyTracker>>,
    reports: &FrameReports,
) {
    if let Some((gate_epoch, seq)) = reports.obs_fast_path_target() {
        if let Some(tracker) = slot.as_deref_mut()
            && let Some(ev) = tracker.on_unchanged(gate_epoch, seq)
        {
            reports.deliver_touch_encoded(&ev);
        }
    } else {
        clear_touch_latency(slot);
    }
}

/// Retires all tracked touch state on a `Skipped(reason)` frame, delivering `TouchEncoded`
/// immediately before `FrameReports::skipped` when observation is active.
pub(crate) fn deliver_touch_skipped(
    slot: &mut Option<Box<TouchLatencyTracker>>,
    reports: &FrameReports,
    reason: crate::FrameSkip,
) {
    if let Some((gate_epoch, seq)) = reports.obs_fast_path_target() {
        if let Some(tracker) = slot.as_deref_mut()
            && let Some(ev) = tracker.on_skipped(gate_epoch, seq, reason)
        {
            reports.deliver_touch_encoded(&ev);
        }
    } else {
        clear_touch_latency(slot);
    }
}

/// Delivers a deferred synchronous `TouchPresented` record immediately after `Encoded(seq)` on
/// the same latched frame attempt.
#[inline]
pub(crate) fn deliver_sync_touch_present(
    reports: &FrameReports,
    sync_present: Option<crate::TouchPresentTiming>,
) {
    if let Some(pt) = sync_present {
        reports.deliver_touch_presented_for_attempt(&pt);
    }
}

/// Resets per-frame draw stats and arms `VK_GOOGLE_display_timing` when `obs_seq` is active on a
/// live Vulkan swapchain that advertises the extension, returning the armed `presentID`.
#[cfg(target_os = "android")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn begin_observed_draw(
    renderer: &mut crate::render::Renderer,
    is_vulkan: bool,
    gpu_lost: bool,
    surface: Option<&rune_gpu::Surface<'_>>,
    obs_seq: Option<u64>,
    obs_target: Option<Instant>,
    gpu_telemetry: &mut Option<Box<AndroidGpuTelemetry>>,
) -> Option<u32> {
    let frame_seq = obs_seq?;
    renderer.reset_frame_draw_stats();
    if is_vulkan
        && !gpu_lost
        && let Some(surface) = surface
        && surface.supports_display_timing()
    {
        let swap_gen = crate::window::surface_generation(surface);
        return gpu_telemetry
            .get_or_insert_with(|| Box::new(AndroidGpuTelemetry::new()))
            .arm_display_timing(surface, swap_gen, frame_seq, obs_target);
    }
    None
}
