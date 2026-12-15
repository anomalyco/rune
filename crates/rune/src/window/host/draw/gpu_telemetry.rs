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

type GpuMetaKey = (u64, rune_gpu::TextureFormat, rune_gpu::PresentMode, u32, bool);

/// Surface-acquisition miss category recorded into per-window pacing telemetry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window::host) enum AcquireMissKind {
    Timeout,
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    SlotBusy,
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    DrawableNil,
    Surface,
}

/// Lazily allocated per-window GPU damage, pacing/acquire-miss, pending timestamp, and
/// adapter-metadata tracking state.
pub(in crate::window) struct WindowGpuTelemetry {
    producer_id: u64,
    damage: crate::DamageFastPathSnapshot,
    acquire_misses_timeout: u64,
    acquire_misses_slot_busy: u64,
    acquire_misses_drawable_nil: u64,
    acquire_misses_surface: u64,
    #[cfg(target_os = "macos")]
    dl_base: crate::platform::display_link::DisplayLinkStats,
    #[cfg(target_os = "macos")]
    dl_last: crate::platform::display_link::DisplayLinkStats,
    #[cfg(target_os = "macos")]
    dl_last_id: Option<u64>,
    #[cfg(target_os = "macos")]
    scanout_base: crate::frame::present_time::metal_log::ScanoutSnapshot,
    #[cfg(target_os = "macos")]
    scanout_last: crate::frame::present_time::metal_log::ScanoutSnapshot,
    #[cfg(target_os = "macos")]
    scanout_last_ptr: Option<usize>,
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
            producer_id,
            damage: crate::DamageFastPathSnapshot::new().with_producer(producer_id),
            acquire_misses_timeout: 0,
            acquire_misses_slot_busy: 0,
            acquire_misses_drawable_nil: 0,
            acquire_misses_surface: 0,
            #[cfg(target_os = "macos")]
            dl_base: crate::platform::display_link::DisplayLinkStats::default(),
            #[cfg(target_os = "macos")]
            dl_last: crate::platform::display_link::DisplayLinkStats::default(),
            #[cfg(target_os = "macos")]
            dl_last_id: None,
            #[cfg(target_os = "macos")]
            scanout_base: crate::frame::present_time::metal_log::ScanoutSnapshot::default(),
            #[cfg(target_os = "macos")]
            scanout_last: crate::frame::present_time::metal_log::ScanoutSnapshot::default(),
            #[cfg(target_os = "macos")]
            scanout_last_ptr: None,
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

    #[cfg(target_os = "windows")]
    #[inline]
    pub(in crate::window) fn damage_mut(&mut self) -> &mut crate::DamageFastPathSnapshot {
        &mut self.damage
    }

    #[inline]
    fn record_acquire_miss(&mut self, kind: AcquireMissKind) {
        match kind {
            AcquireMissKind::Timeout => {
                self.acquire_misses_timeout = self.acquire_misses_timeout.saturating_add(1);
            }
            AcquireMissKind::SlotBusy => {
                self.acquire_misses_slot_busy = self.acquire_misses_slot_busy.saturating_add(1);
            }
            AcquireMissKind::DrawableNil => {
                self.acquire_misses_drawable_nil =
                    self.acquire_misses_drawable_nil.saturating_add(1);
            }
            AcquireMissKind::Surface => {
                self.acquire_misses_surface = self.acquire_misses_surface.saturating_add(1);
            }
        }
    }

    fn build_pacing_snapshot(
        &self,
        hw_period_us: u32,
        effective_period_us: u32,
    ) -> crate::frame::stage::PacingFastPathSnapshot {
        let mut snap = crate::frame::stage::PacingFastPathSnapshot::new()
            .with_producer(self.producer_id);
        snap.hw_period_us = hw_period_us;
        snap.effective_period_us = effective_period_us;
        snap.acquire_misses_timeout = self.acquire_misses_timeout;
        snap.acquire_misses_slot_busy = self.acquire_misses_slot_busy;
        snap.acquire_misses_drawable_nil = self.acquire_misses_drawable_nil;
        snap.acquire_misses_surface = self.acquire_misses_surface;
        #[cfg(target_os = "macos")]
        {
            let dl = self.dl_base.saturating_add(self.dl_last);
            snap.admitted_tick = dl.admitted_tick;
            snap.admitted_rested = dl.admitted_rested;
            snap.admitted_urgent = dl.admitted_urgent;
            snap.admitted_slot_retry = dl.admitted_slot_retry;
            snap.quiet_unclaimed = dl.quiet_unclaimed;
            snap.display_link_skips_stale = dl.display_link_skips_stale;
            snap.display_link_skips_submit_gap = dl.display_link_skips_submit_gap;
            snap.display_link_skips_target_gap = dl.display_link_skips_target_gap;
            snap.display_link_skips_drain = dl.display_link_skips_drain;
            snap.transactional_presents = dl.transactional_presents;
            snap.watchdog_rebuilds = dl.watchdog_rebuilds;
            snap.ca_target_phase_shifts = dl.ca_target_phase_shifts;
            snap.last_tick_age_us = dl.last_tick_age_us;
            snap.last_raw_lead_us = dl.last_raw_lead_us;
            snap.last_tick_interval_us = dl.last_tick_interval_us;
            snap.drain_floor_us = dl.drain.drain_floor_us;
            snap.drain_plateau_us = dl.drain.drain_plateau_us;
            snap.drain_last_pre_skip_lag_us = dl.drain.drain_last_pre_skip_lag_us;
            snap.drain_last_post_skip_lag_us = dl.drain.drain_last_post_skip_lag_us;
            snap.drain_probes_improved = dl.drain.drain_probes_improved;
            snap.drain_probes_unchanged = dl.drain.drain_probes_unchanged;
            snap.drain_probes_inconclusive = dl.drain.drain_probes_inconclusive;
            snap.drain_floor_latches = dl.drain.drain_floor_latches;
            let sc = self.scanout_base.saturating_add(self.scanout_last);
            let late = sc.missed_over_1p5x.saturating_add(sc.bunched_under_2ms);
            snap.scanout_dropped = sc.metal_skipped_drawables;
            snap.scanout_late = late;
            snap.scanout_on_time = sc.presented.saturating_sub(late);
        }
        snap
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
pub(in crate::window::host) const fn backend_str(backend: rune_gpu::Backend) -> &'static str {
    match backend {
        rune_gpu::Backend::Vulkan => "vulkan",
        rune_gpu::Backend::Metal => "metal",
        rune_gpu::Backend::Dx12 => "dx12",
        rune_gpu::Backend::Gl => "gl",
        rune_gpu::Backend::BrowserWebGpu => "webgpu",
        rune_gpu::Backend::Noop => "noop",
    }
}

/// Maps `wgpu::PresentMode` to a stable PascalCase static identifier for `meta.gpu.presentMode`.
#[inline]
pub(in crate::window::host) const fn present_mode_str(mode: rune_gpu::PresentMode) -> &'static str {
    match mode {
        rune_gpu::PresentMode::Fifo => "Fifo",
        rune_gpu::PresentMode::FifoRelaxed => "FifoRelaxed",
        rune_gpu::PresentMode::Immediate => "Immediate",
        rune_gpu::PresentMode::Mailbox => "Mailbox",
        rune_gpu::PresentMode::AutoVsync => "AutoVsync",
        rune_gpu::PresentMode::AutoNoVsync => "AutoNoVsync",
    }
}

/// Snapshots hardware adapter, driver, and swapchain metadata for `meta.gpu`.
/// Called only when the observation gate toggles on, the window reopens, or the device/surface
/// configuration changes.
pub(in crate::window::host) fn build_gpu_meta(
    gpu: &crate::render::Gpu,
    config: &rune_gpu::SurfaceConfiguration,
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
const fn post_frame_timer_poll_mode(backend: rune_gpu::Backend, has_idle_slot: bool) -> TimerPollMode {
    match backend {
        rune_gpu::Backend::Dx12 if has_idle_slot => TimerPollMode::HarvestSignalsOnly,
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

/// Syncs macOS `present_log` observation state and drains any completed `PresentedTime`
/// samples on idle, quiet, or skipped turns so the last frame before rest is never stranded.
#[inline]
pub(in crate::window::host) fn drain_macos_present_time_if_observed(host: &mut Host) {
    #[cfg(target_os = "macos")]
    {
        let observed = host.frame_reports.obs_fast_path_target().is_some();
        if let Some(l) = host.win.as_ref()
            && let Some(log) = l.native.present_log.as_ref()
        {
            if observed {
                if let Some(p) = l.native.pacing.as_ref() {
                    log.set_expected_period(p.hw_period());
                }
                log.set_obs_active(true);
                log.drain_obs_presented(|pt| host.frame_reports.deliver_presented_time(pt));
            } else {
                log.set_obs_active(false);
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = host;
}

pub(in crate::window::host) fn release_gpu_timer_if_unobserved(host: &mut Host) {
    drain_macos_present_time_if_observed(host);
    let unobserved = host.frame_reports.obs_fast_path_target().is_none();
    let has_timer = host
        .gpu
        .as_ref()
        .is_some_and(|(_, renderer)| renderer.has_gpu_timer());
    if !has_timer {
        return;
    }
    if unobserved {
        if let Some((_, renderer)) = host.gpu.as_mut() {
            renderer.release_gpu_timer();
        }
        if let Some(t) = host.gpu_telemetry.as_deref_mut() {
            t.clear_pending();
        }
    }
}

#[cfg(target_os = "windows")]
impl Host {
    /// Lazily allocates per-window GPU telemetry only when gated perf observation is active so
    /// Win32 synchronized drag-resize frames can record `"drag resize sync"` damage totals.
    #[inline]
    pub(in crate::window) fn ensure_observed_gpu_telemetry(&mut self) {
        if self.frame_reports.obs_fast_path_target().is_some() {
            let _ = self
                .gpu_telemetry
                .get_or_insert_with(|| Box::new(WindowGpuTelemetry::new()));
        }
    }
}

/// Records an acquire/surface miss into per-window pacing telemetry when observation is active
/// (or when telemetry is already allocated for this window).
#[inline]
pub(in crate::window::host) fn record_acquire_miss(host: &mut Host, kind: AcquireMissKind) {
    if host.frame_reports.obs_fast_path_target().is_some() {
        host.gpu_telemetry
            .get_or_insert_with(|| Box::new(WindowGpuTelemetry::new()))
            .record_acquire_miss(kind);
    } else if let Some(t) = host.gpu_telemetry.as_deref_mut() {
        t.record_acquire_miss(kind);
    }
}

/// Drains pending macOS `DisplayLink` pacing skips as `FrameObservation::GateSkip` when gated
/// observation is active (and discards accumulated skips when inactive so disabled intervals
/// never leak into a later capture).
#[inline]
pub(in crate::window::host) fn drain_display_link_gate_skips(host: &mut Host) {
    #[cfg(target_os = "macos")]
    {
        let active = host.frame_reports.obs_fast_path_target().is_some();
        if let Some(l) = host.win.as_mut()
            && let Some(pacing) = l.native.pacing.as_mut()
        {
            if active {
                pacing.drain_gate_skips(|code| host.frame_reports.deliver_gate_skip(code));
            } else {
                pacing.drain_gate_skips(|_| {});
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = host;
}

/// Returns the staged whole-frame reason for the just-presented GPU frame, if any.
#[inline]
pub(in crate::window::host) fn pending_whole_why(host: &Host) -> Option<&'static str> {
    host.gpu_telemetry
        .as_deref()
        .and_then(|t| t.pending_frame_stats)
        .and_then(|s| s.whole_why)
}

/// Syncs macOS `DisplayLink` and Metal scanout counters (preserving monotonic continuity across
/// link/log recreation) and returns a per-window `PacingFastPathSnapshot` strictly when gated
/// observation is active.
#[inline]
pub(in crate::window::host) fn sync_and_snapshot_pacing(
    host: &mut Host,
    now: Instant,
) -> Option<crate::frame::stage::PacingFastPathSnapshot> {
    host.frame_reports.obs_fast_path_target()?;
    let fallback_period_us = host
        .win
        .as_ref()
        .and_then(super::display_hz)
        .filter(|hz| hz.is_finite() && *hz > 0.0)
        .map_or(0, |hz| (1_000_000.0 / hz).round().clamp(0.0, f64::from(u32::MAX)) as u32);
    #[cfg(target_os = "macos")]
    let (hw_period_us, effective_period_us, dl_sample, scanout_sample) = {
        let dl_sample = host
            .win
            .as_ref()
            .and_then(|l| l.native.pacing.as_ref())
            .map(|p| {
                let hw_us = p.hw_period().as_micros().min(u128::from(u32::MAX)) as u32;
                let eff_us = p
                    .effective_period_at(now)
                    .as_micros()
                    .min(u128::from(u32::MAX)) as u32;
                (p.id(), p.stats(), hw_us, eff_us)
            });
        let scanout_sample = host
            .win
            .as_ref()
            .and_then(|l| l.native.present_log.as_ref())
            .map(|log| (Arc::as_ptr(log).addr(), log.scanout_snapshot()));
        let hw_us = dl_sample.map_or(fallback_period_us, |(_, _, hw, _)| hw);
        let eff_us = dl_sample.map_or(fallback_period_us, |(_, _, _, eff)| eff);
        (hw_us, eff_us, dl_sample, scanout_sample)
    };
    #[cfg(not(target_os = "macos"))]
    let (hw_period_us, effective_period_us) = {
        let _ = now;
        (fallback_period_us, fallback_period_us)
    };
    let telemetry = host
        .gpu_telemetry
        .get_or_insert_with(|| Box::new(WindowGpuTelemetry::new()));
    #[cfg(target_os = "macos")]
    {
        if let Some((id, stats, _, _)) = dl_sample {
            if telemetry.dl_last_id.is_some_and(|prev| prev != id) {
                telemetry.dl_base = telemetry.dl_base.saturating_add(telemetry.dl_last);
            }
            telemetry.dl_last_id = Some(id);
            telemetry.dl_last = stats;
        }
        if let Some((ptr, sc)) = scanout_sample {
            if telemetry.scanout_last_ptr.is_some_and(|prev| prev != ptr) {
                telemetry.scanout_base = telemetry.scanout_base.saturating_add(telemetry.scanout_last);
            }
            telemetry.scanout_last_ptr = Some(ptr);
            telemetry.scanout_last = sc;
        }
    }
    Some(telemetry.build_pacing_snapshot(hw_period_us, effective_period_us))
}

/// Registers a submitted macOS drawable with `present_log` for gated `PresentedTime` delivery,
/// arming `obs_active` first so frame 0 and synchronous completions are always correlated.
#[cfg(target_os = "macos")]
#[inline]
pub(in crate::window::host) fn record_macos_submitted_present(
    host: &Host,
    drawable_seq: u64,
    frame_seq: u64,
    target: Option<Instant>,
) {
    if host.frame_reports.obs_fast_path_target().is_none() {
        return;
    }
    if let Some(l) = host.win.as_ref()
        && let Some(log) = l.native.present_log.as_ref()
    {
        if let Some(p) = l.native.pacing.as_ref() {
            log.set_expected_period(p.hw_period());
        }
        log.set_obs_active(true);
        log.record_obs_submitted(drawable_seq, frame_seq, target);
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
    encoder: &mut rune_gpu::CommandEncoder,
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
        #[cfg(target_os = "macos")]
        if let Some(l) = host.win.as_ref()
            && let Some(log) = l.native.present_log.as_ref()
        {
            log.set_obs_active(false);
        }
        if let Some((_, renderer)) = host.gpu.as_mut() {
            renderer.release_gpu_timer();
        }
        if let Some(t) = host.gpu_telemetry.as_deref_mut() {
            t.clear_pending();
        }
        return;
    };
    #[cfg(target_os = "macos")]
    if let Some(l) = host.win.as_ref()
        && let Some(log) = l.native.present_log.as_ref()
    {
        if let Some(p) = l.native.pacing.as_ref() {
            log.set_expected_period(p.hw_period());
        }
        log.set_obs_active(true);
        log.drain_obs_presented(|pt| host.frame_reports.deliver_presented_time(pt));
    }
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

    use super::{AcquireMissKind, WindowGpuTelemetry, post_frame_timer_poll_mode};

    #[test]
    fn post_frame_timer_poll_mode_skips_dx12_device_poll_until_ring_saturates() {
        assert_eq!(
            post_frame_timer_poll_mode(rune_gpu::Backend::Dx12, true),
            TimerPollMode::HarvestSignalsOnly
        );
        assert_eq!(
            post_frame_timer_poll_mode(rune_gpu::Backend::Dx12, false),
            TimerPollMode::PollDevice
        );
        for backend in [
            rune_gpu::Backend::Metal,
            rune_gpu::Backend::Vulkan,
            rune_gpu::Backend::Gl,
            rune_gpu::Backend::BrowserWebGpu,
            rune_gpu::Backend::Noop,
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

    #[test]
    fn telemetry_tracks_acquire_misses_in_pacing_snapshot() {
        let mut t = WindowGpuTelemetry::new();
        t.record_acquire_miss(AcquireMissKind::Timeout);
        t.record_acquire_miss(AcquireMissKind::SlotBusy);
        t.record_acquire_miss(AcquireMissKind::DrawableNil);
        t.record_acquire_miss(AcquireMissKind::Surface);
        let snap = t.build_pacing_snapshot(8_333, 8_333);
        assert_eq!(snap.hw_period_us, 8_333);
        assert_eq!(snap.effective_period_us, 8_333);
        assert_eq!(snap.acquire_misses_timeout, 1);
        assert_eq!(snap.acquire_misses_slot_busy, 1);
        assert_eq!(snap.acquire_misses_drawable_nil, 1);
        assert_eq!(snap.acquire_misses_surface, 1);
    }
}
