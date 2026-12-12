//! Per-window GPU workload, damage-ratio, async GPU timestamp, and hardware adapter/swapchain
//! metadata plumbing for [`super::super::Host`].
//!
//! Zero heap or GPU allocations when perf observation is disabled: [`WindowGpuTelemetry`] is
//! lazily allocated behind `Option<Box<_>>` on [`Host`] only while a gated `FrameObservation`
//! consumer is active, and `Renderer`'s async `TIMESTAMP_QUERY` ring is dropped immediately once
//! observation turns off or the window rests.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_render::gpu_timer::TimerPollMode;

use crate::time::Instant;

use super::super::Host;

static NEXT_DAMAGE_PRODUCER_ID: AtomicU64 = AtomicU64::new(1);

const PENDING_GPU_TIMES_CAP: usize = 8;

type GpuMetaKey = (u64, wgpu::TextureFormat, wgpu::PresentMode, u32, bool);

/// Lazily allocated per-window GPU damage, pending timestamp, and adapter-metadata tracking state.
pub(in crate::window) struct WindowGpuTelemetry {
    damage: crate::DamageFastPathSnapshot,
    last_gpu_meta_key: Option<GpuMetaKey>,
    last_gate_epoch: Option<u64>,
    pending_gpu_meta: Option<crate::GpuMeta>,
    pending_frame_stats: Option<crate::FrameGpuStats>,
    pending_gpu_times: [Option<crate::CompletedGpuTime>; PENDING_GPU_TIMES_CAP],
    pending_gpu_times_len: usize,
}

impl WindowGpuTelemetry {
    fn new() -> Self {
        let producer_id = NEXT_DAMAGE_PRODUCER_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            damage: crate::DamageFastPathSnapshot::new().with_producer(producer_id),
            last_gpu_meta_key: None,
            last_gate_epoch: None,
            pending_gpu_meta: None,
            pending_frame_stats: None,
            pending_gpu_times: [None; PENDING_GPU_TIMES_CAP],
            pending_gpu_times_len: 0,
        }
    }

    #[inline]
    pub(in crate::window::host) fn damage_snapshot(&self) -> crate::DamageFastPathSnapshot {
        self.damage
    }

    /// Invalidates the deduplicated GPU metadata key so the next observed frame after hide/release
    /// re-emits `FrameObservation::GpuMeta`.
    #[inline]
    pub(in crate::window::host) fn invalidate_gpu_meta(&mut self) {
        self.last_gpu_meta_key = None;
        self.pending_gpu_meta = None;
    }

    fn clear_pending(&mut self) {
        self.pending_gpu_meta = None;
        self.pending_frame_stats = None;
        self.pending_gpu_times = [None; PENDING_GPU_TIMES_CAP];
        self.pending_gpu_times_len = 0;
    }

    fn push_gpu_time(&mut self, sample: crate::CompletedGpuTime) {
        if self.pending_gpu_times_len < PENDING_GPU_TIMES_CAP {
            self.pending_gpu_times[self.pending_gpu_times_len] = Some(sample);
            self.pending_gpu_times_len += 1;
        } else {
            // Ring is tiny and drained every frame; if saturated, drop oldest and keep newest.
            self.pending_gpu_times.rotate_left(1);
            self.pending_gpu_times[PENDING_GPU_TIMES_CAP - 1] = Some(sample);
        }
    }

    fn take_pending_gpu_times(
        &mut self,
    ) -> (
        [Option<crate::CompletedGpuTime>; PENDING_GPU_TIMES_CAP],
        usize,
    ) {
        let items = self.pending_gpu_times;
        let len = self.pending_gpu_times_len;
        self.pending_gpu_times = [None; PENDING_GPU_TIMES_CAP];
        self.pending_gpu_times_len = 0;
        (items, len)
    }
}

/// Maps `wgpu::Backend` to a stable lowercase static identifier for `meta.gpu.backend`.
#[inline]
pub(in crate::window::host) const fn backend_str(backend: wgpu::Backend) -> &'static str {
    match backend {
        wgpu::Backend::Vulkan => "vulkan",
        wgpu::Backend::Metal => "metal",
        wgpu::Backend::Dx12 => "dx12",
        wgpu::Backend::Gl => "gl",
        wgpu::Backend::BrowserWebGpu => "webgpu",
        wgpu::Backend::Noop => "noop",
    }
}

/// Maps `wgpu::PresentMode` to a stable PascalCase static identifier for `meta.gpu.presentMode`.
#[inline]
pub(in crate::window::host) const fn present_mode_str(mode: wgpu::PresentMode) -> &'static str {
    match mode {
        wgpu::PresentMode::Fifo => "Fifo",
        wgpu::PresentMode::FifoRelaxed => "FifoRelaxed",
        wgpu::PresentMode::Immediate => "Immediate",
        wgpu::PresentMode::Mailbox => "Mailbox",
        wgpu::PresentMode::AutoVsync => "AutoVsync",
        wgpu::PresentMode::AutoNoVsync => "AutoNoVsync",
    }
}

/// Snapshots hardware adapter, driver, and swapchain metadata for `meta.gpu`.
/// Called only when the observation gate toggles on, the window reopens, or the device/surface
/// configuration changes.
pub(in crate::window::host) fn build_gpu_meta(
    gpu: &crate::render::Gpu,
    config: &wgpu::SurfaceConfiguration,
) -> crate::GpuMeta {
    let info = gpu.adapter.get_info();
    crate::GpuMeta {
        adapter_name: Arc::from(info.name),
        vendor_id: info.vendor,
        device_id: info.device,
        backend: backend_str(info.backend),
        driver: Arc::from(info.driver),
        driver_info: Arc::from(info.driver_info),
        surface_format: Arc::from(format!("{:?}", config.format)),
        present_mode: present_mode_str(config.present_mode),
        frame_latency: config.desired_maximum_frame_latency,
        forces_whole_frames: gpu.forces_whole_frames(),
    }
}

/// Selects the post-frame GPU timestamp poll mode after `Queue::submit` and `FrameStageScope::end`.
///
/// `Queue::submit` already runs `wgpu-core`'s `device.maintain(Poll)`, which fires completed DX12
/// `map_async` callbacks. Calling a second `device.poll(Poll)` right after triggers a `4-9 ms`
/// post-poll `Submit` penalty on Intel DX12, so DX12 harvests already-signaled callbacks whenever
/// at least one ring slot is idle and falls back to `PollDevice` only if all 4 slots are occupied.
/// Metal keeps `PollDevice` to wake `on_submitted_work_done` for `deferred_resolve`.
#[inline]
const fn post_frame_timer_poll_mode(backend: wgpu::Backend, has_idle_slot: bool) -> TimerPollMode {
    match backend {
        wgpu::Backend::Dx12 if has_idle_slot => TimerPollMode::HarvestSignalsOnly,
        _ => TimerPollMode::PollDevice,
    }
}

/// Non-blockingly harvests or polls completed GPU timestamps according to `mode` and stashes them
/// on [`WindowGpuTelemetry`] for delivery in [`deliver_post_frame_telemetry`].
fn poll_and_stash_gpu_times(host: &mut Host, mode: TimerPollMode) {
    let completed = match host.gpu.as_mut() {
        Some((gpu, renderer)) => {
            renderer.poll_gpu_timer_with_mode(&gpu.device, &gpu.queue, gpu.is_lost(), mode)
        }
        None => return,
    };
    if completed.is_empty() {
        return;
    }
    let telemetry = host
        .gpu_telemetry
        .get_or_insert_with(|| Box::new(WindowGpuTelemetry::new()));
    for sample in completed.iter() {
        telemetry.push_gpu_time(crate::CompletedGpuTime {
            seq: sample.frame_seq,
            gpu_us: sample.gpu_us,
        });
    }
}

/// Releases any lazily allocated GPU timestamp ring on idle event-loop turns as soon as perf
/// observation turns off (for example when the monitor closes or freezes without another GPU draw).
#[inline]
pub(in crate::window::host) fn release_gpu_timer_if_unobserved(host: &mut Host) {
    let has_timer = host
        .gpu
        .as_ref()
        .is_some_and(|(_, renderer)| renderer.has_gpu_timer());
    if !has_timer {
        return;
    }
    if host.frame_reports.obs_fast_path_target().is_none() {
        if let Some((_, renderer)) = host.gpu.as_mut() {
            renderer.release_gpu_timer();
        }
        if let Some(t) = host.gpu_telemetry.as_deref_mut() {
            t.clear_pending();
        }
    }
}

/// Starts per-frame GPU workload & async timestamp capture when observation is active, or drops
/// any lazily allocated timestamp ring when observation is off.
pub(in crate::window::host) fn begin_gpu_frame_telemetry(host: &mut Host, has_post_passes: bool) {
    let Some((_gate_epoch, seq)) = host.frame_reports.obs_fast_path_target() else {
        if let Some((_, renderer)) = host.gpu.as_mut() {
            renderer.release_gpu_timer();
        }
        if let Some(t) = host.gpu_telemetry.as_deref_mut() {
            t.clear_pending();
        }
        return;
    };
    if let Some(t) = host.gpu_telemetry.as_deref_mut() {
        t.pending_frame_stats = None;
    }
    // Inside `FrameStage::Encode` before `Queue::submit`: harvest pre-signaled callbacks only so
    // encoding never invokes `device.poll(Poll)` on any backend.
    poll_and_stash_gpu_times(host, TimerPollMode::HarvestSignalsOnly);
    if let Some((gpu, renderer)) = host.gpu.as_mut() {
        renderer.reset_frame_draw_stats();
        let _ = renderer.begin_gpu_timer(&gpu.device, &gpu.queue, seq, has_post_passes);
    }
}

/// Records auxiliary host passes (CSD corners, alpha conversion) and resolves the active GPU
/// timestamp query slot before submission (on non-Metal; Metal defers resolve until GPU completion).
pub(in crate::window::host) fn finish_gpu_encode_telemetry(
    host: &mut Host,
    encoder: &mut wgpu::CommandEncoder,
    has_corners: bool,
    has_alpha: bool,
) {
    if host.frame_reports.obs_fast_path_target().is_none() {
        return;
    }
    if let Some((_, renderer)) = host.gpu.as_mut() {
        if has_corners {
            renderer.note_extra_draw_pass(1, 1);
        }
        if has_alpha {
            renderer.note_extra_draw_pass(1, 1);
        }
        renderer.resolve_gpu_timer(encoder);
    }
}

/// Aborts any unsubmitted timestamp slot back to `Idle` when encoding or submission bails early.
pub(in crate::window::host) fn on_gpu_submit_aborted(host: &mut Host) {
    if let Some((_, renderer)) = host.gpu.as_mut() {
        renderer.abort_gpu_timer();
    }
}

/// Stages per-frame draw calls, render passes, damage percentage, cumulative damage counters,
/// and adapter/swapchain metadata after a successful present.
/// Timestamp mapping, non-blocking poll, and `FrameObservation` delivery happen immediately
/// after `frame_scope.end()` in [`deliver_post_frame_telemetry`].
pub(in crate::window::host) fn on_gpu_frame_presented(
    host: &mut Host,
    present_rect: Option<&[[i32; 4]]>,
    whole_why: Option<&'static str>,
    size: (u32, u32),
) {
    let Some((gate_epoch, _seq)) = host.frame_reports.obs_fast_path_target() else {
        return;
    };
    let Some((_, renderer)) = host.gpu.as_ref() else {
        return;
    };
    let draw_stats = renderer.take_frame_draw_stats();
    let (damage_pct, effective_whole_why) = match (present_rect, whole_why) {
        (Some(rects), None) => (crate::damage_area_pct(rects, size), None),
        (_, why) => (100, Some(why.unwrap_or("whole"))),
    };
    let telemetry = host
        .gpu_telemetry
        .get_or_insert_with(|| Box::new(WindowGpuTelemetry::new()));
    telemetry
        .damage
        .record_frame(damage_pct, effective_whole_why);
    telemetry.pending_frame_stats = Some(crate::FrameGpuStats::new(
        None,
        draw_stats.draw_calls,
        draw_stats.render_passes,
        damage_pct,
        effective_whole_why,
    ));
    let Some((gpu, _)) = host.gpu.as_ref() else {
        return;
    };
    let Some(win) = host.win.as_ref() else {
        return;
    };
    let key: GpuMetaKey = (
        gpu.device_key().as_u64(),
        win.config.format,
        win.config.present_mode,
        win.config.desired_maximum_frame_latency,
        gpu.forces_whole_frames(),
    );
    let gate_changed = telemetry.last_gate_epoch != Some(gate_epoch);
    if gate_changed || telemetry.last_gpu_meta_key != Some(key) {
        telemetry.last_gate_epoch = Some(gate_epoch);
        telemetry.last_gpu_meta_key = Some(key);
        telemetry.pending_gpu_meta = Some(build_gpu_meta(gpu, &win.config));
    }
}

/// Delivers staged `GpuMeta`, `GpuTime` backfills, and per-frame `FrameGpuStats` right after
/// `FrameStageScope::end()` and before `FrameReports::drawn_with_present` can trigger an armed
/// capture freeze. Any timestamp completion matching `current_seq` attaches directly onto this
/// frame's `FrameGpuStats` so same-frame completions are never lost to an armed freeze.
pub(in crate::window::host) fn deliver_post_frame_telemetry(
    host: &mut Host,
    encoded: Option<Instant>,
) {
    let Some((_gate_epoch, current_seq)) = host.frame_reports.obs_fast_path_target() else {
        if let Some((_, renderer)) = host.gpu.as_mut() {
            renderer.release_gpu_timer();
        }
        if let Some(t) = host.gpu_telemetry.as_deref_mut() {
            t.clear_pending();
        }
        return;
    };
    let poll_mode = match host.gpu.as_mut() {
        Some((gpu, renderer)) => {
            if encoded.is_some() {
                renderer.finish_gpu_timer_submit(&gpu.queue);
            } else {
                renderer.abort_gpu_timer();
            }
            post_frame_timer_poll_mode(gpu.backend(), renderer.gpu_timer_has_idle_slot())
        }
        None => TimerPollMode::HarvestSignalsOnly,
    };
    poll_and_stash_gpu_times(host, poll_mode);
    let Some(telemetry) = host.gpu_telemetry.as_deref_mut() else {
        return;
    };
    let pending_meta = telemetry.pending_gpu_meta.take();
    let mut frame_stats = if encoded.is_some() {
        telemetry.pending_frame_stats.take()
    } else {
        telemetry.pending_frame_stats = None;
        None
    };
    let (gpu_times, gpu_times_len) = telemetry.take_pending_gpu_times();

    if let Some(meta) = pending_meta {
        host.frame_reports.deliver_gpu_meta(&meta);
    }
    for sample in gpu_times[..gpu_times_len].iter().copied().flatten() {
        if sample.seq == current_seq
            && let Some(stats) = frame_stats.as_mut()
        {
            stats.gpu_us = Some(sample.gpu_us);
        } else {
            host.frame_reports.deliver_gpu_time(sample);
        }
    }
    if let Some(stats) = frame_stats {
        host.frame_reports.set_gpu_stats(stats);
    }
}

#[cfg(test)]
mod tests {
    use rune_render::gpu_timer::TimerPollMode;

    use super::{WindowGpuTelemetry, post_frame_timer_poll_mode};

    #[test]
    fn post_frame_timer_poll_mode_skips_dx12_device_poll_until_ring_saturates() {
        assert_eq!(
            post_frame_timer_poll_mode(wgpu::Backend::Dx12, true),
            TimerPollMode::HarvestSignalsOnly
        );
        assert_eq!(
            post_frame_timer_poll_mode(wgpu::Backend::Dx12, false),
            TimerPollMode::PollDevice
        );
        for backend in [
            wgpu::Backend::Metal,
            wgpu::Backend::Vulkan,
            wgpu::Backend::Gl,
            wgpu::Backend::BrowserWebGpu,
            wgpu::Backend::Noop,
        ] {
            assert_eq!(
                post_frame_timer_poll_mode(backend, true),
                TimerPollMode::PollDevice
            );
            assert_eq!(
                post_frame_timer_poll_mode(backend, false),
                TimerPollMode::PollDevice
            );
        }
    }

    #[test]
    fn telemetry_splits_layer_and_effect_whole_reasons_from_reordered() {
        let mut t = WindowGpuTelemetry::new();
        t.damage.record_frame(100, Some("reordered"));
        t.damage.record_frame(100, Some("layer"));
        t.damage.record_frame(100, Some("backdrop blur"));
        t.damage.record_frame(100, Some("effect"));
        t.damage.record_frame(100, Some("surface"));
        let wr = t.damage_snapshot().whole_reasons;
        assert_eq!(wr.reordered, 1);
        assert_eq!(wr.layer_or_effect, 4);
        assert_eq!(wr.total(), 5);
    }
}
