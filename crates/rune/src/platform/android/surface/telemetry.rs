//! Lazily allocated per-page GPU workload, async timestamp correlation, and adapter/swapchain
//! metadata state for Android frame observability.
//!
//! Zero heap allocations when perf observation is disabled: [`AndroidGpuTelemetry`] lives behind
//! `Option<Box<_>>` on each Android page and is instantiated only while a gated
//! `FrameObservation` consumer is active.

#[cfg(target_os = "android")]
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::time::Instant;

static NEXT_ANDROID_DAMAGE_PRODUCER_ID: AtomicU64 = AtomicU64::new(1);

const PENDING_GPU_TIMES_CAP: usize = 8;
const ARMED_OBS_CAP: usize = 8;

/// Deduplication key for `FrameObservation::GpuMeta` on an Android page.
pub(crate) type GpuMetaKey = (u64, wgpu::TextureFormat, wgpu::PresentMode, u32, bool);

/// Returns whether Android should arm asynchronous GPU timestamp queries for this frame:
/// enabled whenever API 35+ ADPF `reportActualWorkDuration2` OR a gated `FrameObservation`
/// consumer is active.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub(crate) const fn should_arm_gpu_timing(adpf_v2: bool, obs_enabled: bool) -> bool {
    adpf_v2 || obs_enabled
}

/// Shifts `t0` forward by any post-step `Acquire` wait (`acquire_dur`) so
/// `encode_ms = (encoded - report_started) - update_ms` reflects CPU upload/encode/submit work
/// without counting swapchain acquisition or `PresentWorker` wait backpressure.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub(crate) fn compute_report_started(
    t0: Instant,
    acquire_dur: Duration,
    encoded: Option<Instant>,
) -> Instant {
    let shifted = t0.checked_add(acquire_dur).unwrap_or(t0);
    match encoded {
        Some(enc) if shifted > enc => enc,
        _ => shifted,
    }
}

/// Maps `wgpu::Backend` to a stable lowercase static identifier for `meta.gpu.backend`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub(crate) const fn backend_str(backend: wgpu::Backend) -> &'static str {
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
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub(crate) const fn present_mode_str(mode: wgpu::PresentMode) -> &'static str {
    match mode {
        wgpu::PresentMode::Fifo => "Fifo",
        wgpu::PresentMode::FifoRelaxed => "FifoRelaxed",
        wgpu::PresentMode::Immediate => "Immediate",
        wgpu::PresentMode::Mailbox => "Mailbox",
        wgpu::PresentMode::AutoVsync => "AutoVsync",
        wgpu::PresentMode::AutoNoVsync => "AutoNoVsync",
    }
}

/// Snapshots hardware adapter, driver, and swapchain metadata for `FrameObservation::GpuMeta`.
#[cfg(target_os = "android")]
pub(crate) fn build_gpu_meta(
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

/// Per-page GPU telemetry state correlating Android's surface-global GPU timer sequence numbers
/// with each page's `FrameEncoded::seq` while deduplicating `GpuMeta` across frames.
pub(crate) struct AndroidGpuTelemetry {
    damage: crate::DamageFastPathSnapshot,
    last_gpu_meta_key: Option<GpuMetaKey>,
    last_gate_epoch: Option<u64>,
    pending_gpu_meta: Option<crate::GpuMeta>,
    pending_frame_stats: Option<crate::FrameGpuStats>,
    armed_obs_seqs: [Option<(u64, u64)>; ARMED_OBS_CAP],
    armed_obs_next: usize,
    pending_gpu_times: [Option<crate::CompletedGpuTime>; PENDING_GPU_TIMES_CAP],
    pending_gpu_times_len: usize,
}

impl AndroidGpuTelemetry {
    pub(crate) fn new() -> Self {
        let producer_id = NEXT_ANDROID_DAMAGE_PRODUCER_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            damage: crate::DamageFastPathSnapshot::new().with_producer(producer_id),
            last_gpu_meta_key: None,
            last_gate_epoch: None,
            pending_gpu_meta: None,
            pending_frame_stats: None,
            armed_obs_seqs: [None; ARMED_OBS_CAP],
            armed_obs_next: 0,
            pending_gpu_times: [None; PENDING_GPU_TIMES_CAP],
            pending_gpu_times_len: 0,
        }
    }

    #[inline]
    pub(crate) fn damage_snapshot(&self) -> crate::DamageFastPathSnapshot {
        self.damage
    }

    /// Forces the next observed frame to re-emit `FrameObservation::GpuMeta` (e.g. after
    /// swapchain detach/reattach or renderer recreation).
    #[inline]
    pub(crate) fn invalidate_gpu_meta(&mut self) {
        self.last_gpu_meta_key = None;
        self.pending_gpu_meta = None;
    }

    /// Drops staged per-frame telemetry and in-flight timer correlations when observation turns
    /// off or the renderer is torn down.
    pub(crate) fn clear_pending(&mut self) {
        self.pending_gpu_meta = None;
        self.pending_frame_stats = None;
        self.armed_obs_seqs = [None; ARMED_OBS_CAP];
        self.armed_obs_next = 0;
        self.pending_gpu_times = [None; PENDING_GPU_TIMES_CAP];
        self.pending_gpu_times_len = 0;
    }

    /// Records that surface GPU timer slot `timer_seq` belongs to this page's `obs_frame_seq`.
    pub(crate) fn record_armed(&mut self, timer_seq: u64, obs_frame_seq: u64) {
        self.armed_obs_seqs[self.armed_obs_next] = Some((timer_seq, obs_frame_seq));
        self.armed_obs_next = (self.armed_obs_next + 1) % ARMED_OBS_CAP;
    }

    /// Matches a completed GPU timer sample `(timer_seq, gpu_us)` against previously armed
    /// observed frames on this page and stashes it for post-frame delivery.
    pub(crate) fn on_completed_timer_sample(&mut self, timer_seq: u64, gpu_us: u32) {
        let Some(obs_seq) = self.armed_obs_seqs.iter_mut().find_map(|slot| {
            let (t_seq, frame_seq) = (*slot)?;
            if t_seq == timer_seq {
                *slot = None;
                Some(frame_seq)
            } else {
                None
            }
        }) else {
            return;
        };
        let sample = crate::CompletedGpuTime {
            seq: obs_seq,
            gpu_us,
        };
        if self.pending_gpu_times_len < PENDING_GPU_TIMES_CAP {
            self.pending_gpu_times[self.pending_gpu_times_len] = Some(sample);
            self.pending_gpu_times_len += 1;
        } else {
            self.pending_gpu_times.rotate_left(1);
            self.pending_gpu_times[PENDING_GPU_TIMES_CAP - 1] = Some(sample);
        }
    }

    /// Stages `FrameObservation::GpuMeta` only when the gate epoch or adapter/swapchain key
    /// changed since the last observed frame.
    pub(crate) fn stage_gpu_meta_if_changed(
        &mut self,
        gate_epoch: u64,
        key: GpuMetaKey,
        build: impl FnOnce() -> crate::GpuMeta,
    ) {
        if self.last_gate_epoch != Some(gate_epoch) || self.last_gpu_meta_key != Some(key) {
            self.last_gate_epoch = Some(gate_epoch);
            self.last_gpu_meta_key = Some(key);
            self.pending_gpu_meta = Some(build());
        }
    }

    /// Records per-frame GPU draw-call, render-pass, and damage counts for the current frame.
    pub(crate) fn record_frame_stats(
        &mut self,
        draw_calls: u16,
        render_passes: u8,
        damage_pct: u8,
        whole_why: Option<&'static str>,
    ) {
        self.damage.record_frame(damage_pct, whole_why);
        self.pending_frame_stats = Some(crate::FrameGpuStats::new(
            None,
            draw_calls,
            render_passes,
            damage_pct,
            whole_why,
        ));
    }

    /// Stages per-frame draw stats and deduplicated `GpuMeta` right after presentation.
    #[cfg(target_os = "android")]
    pub(crate) fn stage_presented_frame(
        slot: &mut Option<Box<Self>>,
        gate_epoch: u64,
        renderer: &crate::render::Renderer,
        gpu: &crate::render::Gpu,
        config: Option<&wgpu::SurfaceConfiguration>,
        has_compositor: bool,
        has_alpha: bool,
    ) {
        let draw_stats = renderer.take_frame_draw_stats();
        let whole_why = if has_compositor {
            Some("compositor")
        } else if has_alpha {
            Some("alpha")
        } else {
            Some("whole")
        };
        let telemetry = slot.get_or_insert_with(|| Box::new(Self::new()));
        telemetry.record_frame_stats(draw_stats.draw_calls, draw_stats.render_passes, 100, whole_why);
        if let Some(config) = config {
            let key: GpuMetaKey = (
                gpu.device_key().as_u64(),
                config.format,
                config.present_mode,
                config.desired_maximum_frame_latency,
                gpu.forces_whole_frames(),
            );
            telemetry.stage_gpu_meta_if_changed(gate_epoch, key, || build_gpu_meta(gpu, config));
        }
    }

    /// Delivers staged `GpuMeta`, `CompletedGpuTime` backfills, `FrameGpuStats`, and
    /// `FrameFastPaths` for an observed drawn frame after `FrameStageScope::end()`.
    #[cfg(target_os = "android")]
    pub(crate) fn deliver_observed_frame(
        slot: &mut Option<Box<Self>>,
        reports: &mut crate::frame::encoded::FrameReports,
        gate_epoch: u64,
        current_seq: u64,
        rt: &crate::runtime::RuntimeCore,
        renderer: &crate::render::Renderer,
    ) {
        if let Some(telemetry) = slot.as_deref_mut() {
            telemetry.deliver_post_frame(reports, current_seq, true);
        }
        let fast_paths = crate::FrameFastPaths::new(
            gate_epoch,
            current_seq,
            rt.fast_path_remount_snapshot(),
            Some(renderer.fast_path_upload_snapshot()),
        )
        .with_damage(slot.as_deref().map(Self::damage_snapshot));
        reports.deliver_fast_paths(&fast_paths);
    }

    /// Delivers staged `GpuMeta`, `CompletedGpuTime` backfills, and `FrameGpuStats` right after
    /// `FrameStageScope::end()` and before `FrameReports::drawn_with_present`.
    pub(crate) fn deliver_post_frame(
        &mut self,
        reports: &mut crate::frame::encoded::FrameReports,
        current_seq: u64,
        drew: bool,
    ) {
        let pending_meta = self.pending_gpu_meta.take();
        let mut frame_stats = if drew {
            self.pending_frame_stats.take()
        } else {
            self.pending_frame_stats = None;
            None
        };
        let items = self.pending_gpu_times;
        let len = self.pending_gpu_times_len;
        self.pending_gpu_times = [None; PENDING_GPU_TIMES_CAP];
        self.pending_gpu_times_len = 0;

        if let Some(meta) = pending_meta {
            reports.deliver_gpu_meta(&meta);
        }
        for sample in items[..len].iter().copied().flatten() {
            if sample.seq == current_seq
                && let Some(stats) = frame_stats.as_mut()
            {
                stats.gpu_us = Some(sample.gpu_us);
            } else {
                reports.deliver_gpu_time(sample);
            }
        }
        if let Some(stats) = frame_stats {
            reports.set_gpu_stats(stats);
        }
    }
}