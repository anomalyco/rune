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

mod touch;

#[cfg(target_os = "android")]
pub(crate) use self::touch::begin_observed_draw;
#[cfg_attr(not(any(feature = "cpu-boot", test)), allow(unused_imports))]
pub(crate) use self::touch::deliver_touch_drawn_unavailable;
#[allow(unused_imports)]
pub(crate) use self::touch::{
    clear_touch_latency, deliver_sync_touch_present, deliver_touch_skipped,
    deliver_touch_unchanged, latch_touch_latency, monotonic_now_ns, stage_touch_drawn,
};

use crate::frame::present_time::DisplayTimingTracker;
use crate::frame::present_time::display_timing::MAX_PENDING_PRESENTS;
use crate::frame::stage::{CompletedPresentTime, PendingTouchPresent, ResolvedTouchPresent};
use crate::time::Instant;

static NEXT_ANDROID_DAMAGE_PRODUCER_ID: AtomicU64 = AtomicU64::new(1);

const PENDING_GPU_TIMES_CAP: usize = 8;
const PENDING_PRESENT_TIMES_CAP: usize = 64;
const ARMED_OBS_CAP: usize = 8;

/// Deduplication key for `FrameObservation::GpuMeta` on an Android page.
pub(crate) type GpuMetaKey = (u64, rune_gpu::TextureFormat, rune_gpu::PresentMode, u32, bool);

/// Identifies the originating observed frame currently in flight on [`super::AndroidSurface`]'s
/// shared off-thread `PresentWorker`.
///
/// Pairing [`crate::frame::stage::ObserverSession`] with per-page `seq` prevents a frame on a
/// different page (or after a `FrameGate` disable/re-enable cycle) from attributing a wait to an
/// unrelated sequence number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PresentWorkerOrigin {
    pub(crate) session: crate::frame::stage::ObserverSession,
    pub(crate) seq: u64,
}

/// Raw UI-thread measurement of one `wait_present()` call while an off-thread job was in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PresentWaitRecord {
    pub(crate) span: crate::ObservationSpan,
    pub(crate) origin: Option<PresentWorkerOrigin>,
}

/// Result of one `AndroidSurface::acquire` call paired with its optional measured wait spans.
#[cfg(target_os = "android")]
pub(crate) type AcquireSample = (
    crate::frame::host_step::Acquire<rune_gpu::SurfaceTexture>,
    Option<PresentWaitRecord>,
    Option<crate::ObservationSpan>,
);

/// Resolves `waited_on_seq` for a frame in `current_session` waiting on `origin`, returning `None`
/// when the prior job was unobserved or belonged to another observer session or gate epoch.
#[inline]
pub(crate) fn resolve_waited_on_seq(
    origin: Option<PresentWorkerOrigin>,
    current_session: crate::frame::stage::ObserverSession,
) -> Option<u64> {
    origin
        .filter(|o| o.session == current_session)
        .map(|o| o.seq)
}

/// Builds a [`crate::FrameAcquireTiming`] for `(current_session, seq)` when at least one wait ran;
/// returns `None` when neither wait executed or was measured.
#[inline]
pub(crate) fn build_frame_acquire_timing(
    current_session: crate::frame::stage::ObserverSession,
    seq: u64,
    worker_wait: Option<PresentWaitRecord>,
    image_wait: Option<crate::ObservationSpan>,
) -> Option<crate::FrameAcquireTiming> {
    let (waited_on_seq, prev_worker_wait) = match worker_wait {
        Some(rec) => (
            resolve_waited_on_seq(rec.origin, current_session),
            Some(rec.span),
        ),
        None => (None, None),
    };
    if prev_worker_wait.is_none() && image_wait.is_none() {
        return None;
    }
    Some(crate::FrameAcquireTiming {
        seq,
        waited_on_seq,
        prev_worker_wait,
        image_wait,
    })
}

/// Delivers a [`crate::FrameAcquireTiming`] to `reports` when an observer session is active and at
/// least one wait was measured.
#[inline]
pub(crate) fn deliver_acquire_timing(
    reports: &crate::frame::encoded::FrameReports,
    worker_wait: Option<PresentWaitRecord>,
    image_wait: Option<crate::ObservationSpan>,
) {
    if let Some((session, seq)) = reports.obs_session()
        && let Some(ev) = build_frame_acquire_timing(session, seq, worker_wait, image_wait)
    {
        reports.deliver_frame_acquire(&ev);
    }
}

/// Tracks swapchain image-acquisition wait time strictly when `get_current_texture` actually runs.
///
/// Leaves the resulting span as `None` when `measure` is `false` or when `acquire_guarded`'s
/// inner GPU-loss / missing-surface guard returns early without invoking `get_texture`.
pub(crate) struct ImageAcquireTimer {
    measure: bool,
    reuse_start: Option<Instant>,
    first_start: Option<Instant>,
    span: Option<crate::ObservationSpan>,
}

impl ImageAcquireTimer {
    #[inline]
    pub(crate) fn new(measure: bool, worker_wait: Option<PresentWaitRecord>) -> Self {
        Self {
            measure,
            reuse_start: worker_wait.map(|w| w.span.completed_at),
            first_start: None,
            span: None,
        }
    }

    #[inline]
    pub(crate) fn record<T>(&mut self, f: impl FnOnce() -> T) -> T {
        if !self.measure {
            return f();
        }
        let start = *self
            .first_start
            .get_or_insert_with(|| self.reuse_start.take().unwrap_or_else(crate::time::now));
        let out = f();
        self.span = Some(span_between(start, crate::time::now()));
        out
    }

    #[inline]
    pub(crate) fn finish(self) -> Option<crate::ObservationSpan> {
        self.span
    }
}

/// Stores the clamped `[t0, t1]` worker submit duration (nanoseconds) for ADPF reporting.
#[cfg(target_os = "android")]
#[inline]
pub(crate) fn store_submit_nanos(slot: &AtomicU64, t0: Instant, t1: Instant) {
    let ns = t1
        .saturating_duration_since(t0)
        .as_nanos()
        .min(u64::MAX as u128) as u64;
    slot.store(ns, Ordering::Release);
}

/// Constructs an [`crate::ObservationSpan`] from `start` to `end`.
#[inline]
pub(crate) fn span_between(start: Instant, end: Instant) -> crate::ObservationSpan {
    crate::ObservationSpan {
        completed_at: end,
        duration: end.saturating_duration_since(start),
    }
}

/// Captures the active observer session, frame sequence, and UI thread ID before offloading a
/// frame to `PresentWorker`. Returns `None` when `is_inline` or observation is inactive.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn capture_worker_origin(
    is_inline: bool,
    reports: &crate::frame::encoded::FrameReports,
) -> Option<(PresentWorkerOrigin, std::thread::ThreadId)> {
    if is_inline {
        return None;
    }
    let (session, seq) = reports.obs_session()?;
    Some((
        PresentWorkerOrigin { session, seq },
        std::thread::current().id(),
    ))
}

/// Queues a session-tagged [`crate::PresentWorkerTiming`] for submit (`[t0, t1]`) and present
/// (`[t1, t2]`) only when `origin` is `Some` and execution occurred off `ui_thread`.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn record_offloaded_present_timing(
    origin: Option<(PresentWorkerOrigin, std::thread::ThreadId)>,
    t0: Instant,
    t1: Instant,
) {
    if let Some((origin, ui_thread)) = origin
        && std::thread::current().id() != ui_thread
    {
        let t2 = crate::time::now();
        crate::frame::stage::push_background_present_worker(
            origin.session,
            crate::PresentWorkerTiming {
                seq: origin.seq,
                submit: Some(span_between(t0, t1)),
                present: Some(span_between(t1, t2)),
            },
        );
    }
}

/// Returns whether Android should arm asynchronous GPU timestamp queries for this frame:
/// enabled whenever API 35+ ADPF `reportActualWorkDuration2` OR a gated `FrameObservation`
/// consumer is active.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub(crate) const fn should_arm_gpu_timing(adpf_v2: bool, obs_enabled: bool) -> bool {
    adpf_v2 || obs_enabled
}

/// Returns whether an attached custom compositor blocks Android's pre-acquire unchanged-frame
/// skip because it draws its own content, is animating, requested a follow-up redraw, or the UI
/// stream carries compositor markers (`El::effect` or non-zero `El::mark`).
#[cfg(any(target_os = "android", test))]
#[inline]
pub(crate) fn compositor_state_blocks_unchanged_skip(
    has_compositor: bool,
    draws_own: bool,
    animating: bool,
    rt: &crate::runtime::RuntimeCore,
) -> bool {
    has_compositor
        && (draws_own
            || animating
            || rt.frame.compositor_redraw_requested()
            || rt.paint.has_compositor_markers())
}

#[cfg(test)]
#[inline]
pub(crate) fn compositor_blocks_unchanged_skip<S: 'static>(
    compositor: Option<&dyn crate::compose::Compositor<S>>,
    rt: &crate::runtime::RuntimeCore,
) -> bool {
    compositor_state_blocks_unchanged_skip(
        compositor.is_some(),
        compositor.is_some_and(|c| c.draws_own()),
        compositor.is_some_and(|c| c.animating()),
        rt,
    )
}

/// Returns whether Android may snapshot the just-presented surface as an unchanged-frame skip
/// baseline for subsequent turns.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(crate) const fn can_record_android_presented(
    surface_presented: bool,
    gpu_lost: bool,
    compositor_active: bool,
    revs_advanced: bool,
) -> bool {
    surface_presented && !gpu_lost && !compositor_active && !revs_advanced
}

/// Returns whether Android may arm asynchronous GPU timestamp queries for the current frame.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(crate) const fn can_time_android_gpu(
    wants_gpu_timing: bool,
    gpu_lost: bool,
    features: rune_gpu::Features,
) -> bool {
    wants_gpu_timing && !gpu_lost && features.contains(rune_gpu::Features::TIMESTAMP_QUERY)
}

/// Returns whether Android should bracket the frame command encoder with encoder-level timestamps
/// instead of relying on `Renderer`'s internal render-pass timestamp writes.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(crate) const fn use_encoder_gpu_timer(
    has_compositor: bool,
    features: rune_gpu::Features,
) -> bool {
    has_compositor
        && features.contains(rune_gpu::Features::TIMESTAMP_QUERY)
        && features.contains(rune_gpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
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
pub(crate) const fn backend_str(backend: rune_gpu::Backend) -> &'static str {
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
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub(crate) const fn present_mode_str(mode: rune_gpu::PresentMode) -> &'static str {
    match mode {
        rune_gpu::PresentMode::Fifo => "Fifo",
        rune_gpu::PresentMode::FifoRelaxed => "FifoRelaxed",
        rune_gpu::PresentMode::Immediate => "Immediate",
        rune_gpu::PresentMode::Mailbox => "Mailbox",
        rune_gpu::PresentMode::AutoVsync => "AutoVsync",
        rune_gpu::PresentMode::AutoNoVsync => "AutoNoVsync",
    }
}

/// Snapshots hardware adapter, driver, and swapchain metadata for `FrameObservation::GpuMeta`.
#[cfg(target_os = "android")]
pub(crate) fn build_gpu_meta(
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
    last_swap_gen: Option<u64>,
    display_timing: DisplayTimingTracker,
    pending_present_times: [Option<CompletedPresentTime>; PENDING_PRESENT_TIMES_CAP],
    pending_present_times_len: usize,
    pending_touch_presents: [Option<ResolvedTouchPresent>; PENDING_PRESENT_TIMES_CAP],
    pending_touch_presents_len: usize,
    #[cfg(target_os = "android")]
    timing_scratch: Vec<rune_gpu::PastPresentationTiming>,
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
            last_swap_gen: None,
            display_timing: DisplayTimingTracker::new(),
            pending_present_times: [None; PENDING_PRESENT_TIMES_CAP],
            pending_present_times_len: 0,
            pending_touch_presents: [None; PENDING_PRESENT_TIMES_CAP],
            pending_touch_presents_len: 0,
            #[cfg(target_os = "android")]
            timing_scratch: Vec::new(),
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
        self.discard_display_timing();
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
        self.clear_display_timing();
    }

    fn clear_display_timing(&mut self) {
        self.last_swap_gen = None;
        self.display_timing.clear();
        self.pending_present_times = [None; PENDING_PRESENT_TIMES_CAP];
        self.pending_present_times_len = 0;
        self.pending_touch_presents = [None; PENDING_PRESENT_TIMES_CAP];
        self.pending_touch_presents_len = 0;
    }

    fn discard_display_timing(&mut self) {
        self.last_swap_gen = None;
        let mut buf: [Option<ResolvedTouchPresent>; MAX_PENDING_PRESENTS] = [None; MAX_PENDING_PRESENTS];
        let mut len = 0usize;
        self.display_timing.drain_discarded_and_clear(|item| {
            if len < MAX_PENDING_PRESENTS { buf[len] = Some(item); len += 1; }
        });
        self.pending_present_times = [None; PENDING_PRESENT_TIMES_CAP];
        self.pending_present_times_len = 0;
        for item in buf[..len].iter().copied().flatten() { self.push_touch_present(item); }
    }

    fn sync_swapchain_gen(&mut self, swap_gen: u64) {
        if self.last_swap_gen != Some(swap_gen) {
            self.discard_display_timing();
            self.last_swap_gen = Some(swap_gen);
        }
    }

    fn push_touch_present(&mut self, sample: ResolvedTouchPresent) {
        if self.pending_touch_presents_len < PENDING_PRESENT_TIMES_CAP {
            self.pending_touch_presents[self.pending_touch_presents_len] = Some(sample);
            self.pending_touch_presents_len += 1;
        } else {
            self.pending_touch_presents.rotate_left(1);
            self.pending_touch_presents[PENDING_PRESENT_TIMES_CAP - 1] = Some(sample);
        }
    }

    fn push_present_time(&mut self, sample: CompletedPresentTime) {
        if self.pending_present_times_len < PENDING_PRESENT_TIMES_CAP {
            self.pending_present_times[self.pending_present_times_len] = Some(sample);
            self.pending_present_times_len += 1;
        } else {
            self.pending_present_times.rotate_left(1);
            self.pending_present_times[PENDING_PRESENT_TIMES_CAP - 1] = Some(sample);
        }
    }

    #[cfg(target_os = "android")]
    pub(crate) fn harvest_display_timings(&mut self, surface: &rune_gpu::Surface<'_>, swap_gen: u64) {
        if !surface.supports_display_timing() {
            return;
        }
        self.sync_swapchain_gen(swap_gen);
        if self.display_timing.refresh_duration_ns().is_none() {
            self.display_timing.set_refresh_duration_ns(surface.refresh_cycle_duration_ns());
        }
        let mut scratch = std::mem::take(&mut self.timing_scratch);
        scratch.clear();
        surface.take_past_presentation_timings(&mut scratch);
        if !scratch.is_empty() {
            let now_ns = crate::frame::host_clock::now_ns();
            self.ingest_display_timings(&scratch, now_ns);
        }
        self.timing_scratch = scratch;
    }

    #[cfg(target_os = "android")]
    pub(crate) fn arm_display_timing(
        &mut self,
        surface: &rune_gpu::Surface<'_>,
        swap_gen: u64,
        frame_seq: u64,
        target: Option<Instant>,
    ) -> Option<u32> {
        if !surface.supports_display_timing() {
            return None;
        }
        self.harvest_display_timings(surface, swap_gen);
        let id = self.record_present_submitted(swap_gen, frame_seq, target, crate::time::now(), crate::frame::host_clock::now_ns());
        surface.set_next_present_id(id);
        Some(id)
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn record_present_submitted(
        &mut self,
        swap_gen: u64,
        frame_seq: u64,
        target: Option<Instant>,
        now: Instant,
        now_ns: u64,
    ) -> u32 {
        self.sync_swapchain_gen(swap_gen);
        let (id, evicted) = self.display_timing.alloc_and_record(frame_seq, target, now, now_ns);
        if let Some(evicted) = evicted {
            self.push_touch_present(evicted);
        }
        id
    }

    pub(crate) fn attach_touch(&mut self, present_id: u32, touch: PendingTouchPresent) -> bool {
        self.display_timing.attach_touch(present_id, touch)
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn ingest_display_timings(&mut self, samples: &[rune_gpu::PastPresentationTiming], now_ns: u64) {
        let mut buf = [CompletedPresentTime::default(); PENDING_PRESENT_TIMES_CAP];
        let mut len = 0usize;
        let mut touch_buf: [Option<ResolvedTouchPresent>; MAX_PENDING_PRESENTS] = [None; MAX_PENDING_PRESENTS];
        let mut touch_len = 0usize;
        self.display_timing.ingest(samples, now_ns, |sample| {
            if len < PENDING_PRESENT_TIMES_CAP { buf[len] = sample; len += 1; } else { buf.rotate_left(1); buf[PENDING_PRESENT_TIMES_CAP - 1] = sample; }
        }, |touch| {
            if touch_len < MAX_PENDING_PRESENTS { touch_buf[touch_len] = Some(touch); touch_len += 1; }
        });
        for sample in buf[..len].iter().copied() { self.push_present_time(sample); }
        for touch in touch_buf[..touch_len].iter().copied().flatten() { self.push_touch_present(touch); }
    }

    fn take_pending_touch_presents(&mut self) -> ([Option<ResolvedTouchPresent>; PENDING_PRESENT_TIMES_CAP], usize) {
        let items = self.pending_touch_presents;
        let len = self.pending_touch_presents_len;
        self.pending_touch_presents = [None; PENDING_PRESENT_TIMES_CAP];
        self.pending_touch_presents_len = 0;
        (items, len)
    }

    /// Marks all unresolved pending touch-tracked frames as `Discarded` and delivers buffered
    /// touch-present records whose `FrameGate` epoch is still active.
    pub(crate) fn flush_discarded_touch_presents(&mut self, reports: &crate::frame::encoded::FrameReports) {
        self.discard_display_timing();
        let (items, len) = self.take_pending_touch_presents();
        for item in items[..len].iter().copied().flatten() {
            reports.deliver_touch_presented_for_epoch(item.gate_epoch, &item.timing);
        }
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn deliver_pending_present_times(&mut self, reports: &crate::frame::encoded::FrameReports) {
        let _ = self.deliver_pending_present_times_inner(reports, None);
    }

    fn deliver_pending_present_times_inner(&mut self, reports: &crate::frame::encoded::FrameReports, defer_seq: Option<u64>) -> Option<crate::TouchPresentTiming> {
        let items = self.pending_present_times;
        let len = self.pending_present_times_len;
        self.pending_present_times = [None; PENDING_PRESENT_TIMES_CAP];
        self.pending_present_times_len = 0;
        for sample in items[..len].iter().copied().flatten() { reports.deliver_presented_time(sample); }
        let (touch_items, touch_len) = self.take_pending_touch_presents();
        let mut deferred = None;
        for item in touch_items[..touch_len].iter().copied().flatten() {
            if defer_seq == Some(item.timing.seq) && reports.obs_fast_path_target().is_some_and(|(e, _)| e == item.gate_epoch) {
                deferred = Some(item.timing);
            } else {
                reports.deliver_touch_presented_for_epoch(item.gate_epoch, &item.timing);
            }
        }
        deferred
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
        config: Option<&rune_gpu::SurfaceConfiguration>,
        damage: crate::platform::embed_frame::EmbedDamageReport,
    ) {
        let draw_stats = renderer.take_frame_draw_stats();
        let telemetry = slot.get_or_insert_with(|| Box::new(Self::new()));
        telemetry.record_frame_stats(
            draw_stats.draw_calls,
            draw_stats.render_passes,
            damage.damage_pct,
            damage.whole_why,
        );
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
    ) -> Option<crate::TouchPresentTiming> {
        let deferred = slot.as_deref_mut().and_then(|t| t.deliver_post_frame(reports, current_seq, true));
        let fast_paths = crate::FrameFastPaths::new(
            gate_epoch,
            current_seq,
            rt.fast_path_remount_snapshot(),
            Some(renderer.fast_path_upload_snapshot()),
        )
        .with_damage(slot.as_deref().map(Self::damage_snapshot));
        reports.deliver_fast_paths(&fast_paths);
        deferred
    }

    /// Delivers staged `GpuMeta`, `CompletedGpuTime` backfills, and `FrameGpuStats` right after
    /// `FrameStageScope::end()` and before `FrameReports::drawn_with_present`, returning any
    /// inline `TouchPresentTiming` resolved for `current_seq` so it emits after `Encoded`.
    pub(crate) fn deliver_post_frame(
        &mut self,
        reports: &mut crate::frame::encoded::FrameReports,
        current_seq: u64,
        drew: bool,
    ) -> Option<crate::TouchPresentTiming> {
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
        let deferred = self.deliver_pending_present_times_inner(reports, drew.then_some(current_seq));
        if let Some(stats) = frame_stats {
            reports.set_gpu_stats(stats);
        }
        deferred
    }
}