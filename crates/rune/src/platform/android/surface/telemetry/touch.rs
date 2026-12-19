//! Thin Android touch-latency coordination helpers shared across GPU `PageDraw`, `CpuSurface`,
//! and headless Android page tests.

use crate::frame::encoded::FrameReports;
use crate::frame::stage::{DrawnTouchTiming, ResolvedTouchPresent, TouchLatencyTracker};
use crate::time::Instant;

#[cfg(target_os = "android")]
use super::AndroidGpuTelemetry;
#[cfg(target_os = "android")]
use super::display_timing::SharedDisplayTiming;
use super::display_timing::SharedDisplayTimingHandle;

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
/// synchronous epoch-tagged `TouchPresented(Unavailable)` to emit after `FrameObservation::Encoded`.
#[cfg_attr(not(any(feature = "cpu-boot", test)), allow(dead_code))]
pub(crate) fn deliver_touch_drawn_unavailable(
    slot: &mut Option<Box<TouchLatencyTracker>>,
    reports: &FrameReports,
    encoded: Option<Instant>,
) -> Option<ResolvedTouchPresent> {
    let Some((gate_epoch, seq)) = reports.obs_fast_path_target() else {
        clear_touch_latency(slot);
        return None;
    };
    let drawn = finish_touch_drawn(slot, gate_epoch, seq, encoded)?;
    reports.deliver_touch_encoded(&drawn.encoded);
    Some(ResolvedTouchPresent {
        gate_epoch: drawn.pending.gate_epoch,
        timing: drawn.pending.into_unavailable(),
    })
}

/// Settles a `Drawn` frame on the GPU path prior to harvesting display timings, attaching touch
/// metadata to the armed `(owner_id, present_id)` on `shared` (or returning a synchronous
/// epoch-tagged `Unavailable` record when no display timing tag is armed/pending).
#[allow(clippy::too_many_arguments)]
pub(crate) fn stage_touch_drawn(
    slot: &mut Option<Box<TouchLatencyTracker>>,
    shared: Option<&SharedDisplayTimingHandle>,
    owner_id: u64,
    gate_epoch: u64,
    current_seq: u64,
    encoded: Option<Instant>,
    armed_present_id: Option<u32>,
) -> (
    Option<crate::TouchEncodedTiming>,
    Option<ResolvedTouchPresent>,
) {
    let Some(drawn) = finish_touch_drawn(slot, gate_epoch, current_seq, encoded) else {
        return (None, None);
    };
    let attached = armed_present_id.is_some_and(|id| {
        shared.is_some_and(|handle| {
            handle
                .borrow_mut()
                .attach_touch(owner_id, id, drawn.pending)
        })
    });
    let sync_present = (!attached).then(|| ResolvedTouchPresent {
        gate_epoch: drawn.pending.gate_epoch,
        timing: drawn.pending.into_unavailable(),
    });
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

/// Delivers a deferred synchronous `TouchPresented` record immediately after `Encoded(seq)` only
/// if the live `FrameGate` is still enabled at the originating `gate_epoch`.
#[inline]
pub(crate) fn deliver_sync_touch_present(
    reports: &FrameReports,
    sync_present: Option<ResolvedTouchPresent>,
) {
    if let Some(resolved) = sync_present {
        reports.deliver_touch_presented_for_epoch(resolved.gate_epoch, &resolved.timing);
    }
}

/// Returns `true` when a shared swapchain coordinator holds unresolved pending entries and the
/// caller may safely harvest `vkGetPastPresentationTimingGOOGLE` (no active offloaded present).
#[inline]
pub(crate) fn should_harvest_display_timings(
    shared_slot: &Option<SharedDisplayTimingHandle>,
    can_harvest: bool,
) -> bool {
    can_harvest
        && shared_slot
            .as_ref()
            .is_some_and(|shared| shared.borrow().has_tracker_pending())
}

/// Harvests unresolved `VK_GOOGLE_display_timing` entries from `surface` without invoking
/// callbacks. Called on unobserved frames after `wait_present()` completes (before
/// `submit_and_present` can launch the next offloaded present) so continuously offloading
/// unobserved pages never starve pending sibling-page timings.
#[cfg(target_os = "android")]
pub(crate) fn harvest_pending_display_timings(
    shared_slot: &Option<SharedDisplayTimingHandle>,
    can_harvest: bool,
    surface: Option<&rune_gpu::Surface<'_>>,
) {
    if !should_harvest_display_timings(shared_slot, can_harvest) {
        return;
    }
    if let (Some(shared), Some(surface)) = (shared_slot.as_ref(), surface) {
        let swap_gen = crate::window::surface_generation(surface);
        shared.borrow_mut().harvest(surface, swap_gen);
    }
}

/// Resets per-frame draw stats and arms `VK_GOOGLE_display_timing` on the shared swapchain when an
/// observer session is active on a live Vulkan swapchain advertising the extension.
///
/// When the active page is unobserved, still harvests any pending sibling-page timings now that
/// `wait_present()` has finished in `acquire()`, so `settle()` can deliver them even when this
/// frame offloads presentation.
#[cfg(target_os = "android")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn begin_observed_draw(
    renderer: &mut crate::render::Renderer,
    is_vulkan: bool,
    gpu_lost: bool,
    surface: Option<&rune_gpu::Surface<'_>>,
    reports: &FrameReports,
    obs_target: Option<Instant>,
    gpu_telemetry: &mut Option<Box<AndroidGpuTelemetry>>,
    shared_slot: &mut Option<SharedDisplayTimingHandle>,
) -> Option<u32> {
    let Some((session, frame_seq)) = reports.obs_session() else {
        harvest_pending_display_timings(shared_slot, is_vulkan && !gpu_lost, surface);
        return None;
    };
    renderer.reset_frame_draw_stats();
    if is_vulkan
        && !gpu_lost
        && let Some(surface) = surface
        && surface.supports_display_timing()
    {
        let shared = shared_slot.get_or_insert_with(SharedDisplayTiming::new_handle);
        gpu_telemetry
            .get_or_insert_with(|| Box::new(AndroidGpuTelemetry::new()))
            .bind_display_timing(session.observer_id, shared);
        let swap_gen = crate::window::surface_generation(surface);
        return shared.borrow_mut().arm(
            surface,
            swap_gen,
            session.observer_id,
            session.epoch,
            || reports.observation_slot(),
            frame_seq,
            obs_target,
        );
    }
    None
}

/// Harvests unresolved timings (when `can_harvest` is true) and delivers all ready display timings
/// for all owners on the shared swapchain (zero work when nothing is pending or buffered).
#[cfg(target_os = "android")]
pub(crate) fn harvest_and_deliver_display_timings(
    shared_slot: &Option<SharedDisplayTimingHandle>,
    can_harvest: bool,
    surface: Option<&rune_gpu::Surface<'_>>,
    defer: Option<(u64, u64, u64)>,
) -> Option<ResolvedTouchPresent> {
    let shared = shared_slot.as_ref()?;
    if !shared.borrow().has_pending() {
        return None;
    }
    harvest_pending_display_timings(shared_slot, can_harvest, surface);
    SharedDisplayTiming::deliver_all(shared, defer)
}
