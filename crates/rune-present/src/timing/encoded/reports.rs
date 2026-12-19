//! Per-window frame reporting: hook and gated observation delivery behind [`FrameReports`].

use std::rc::Rc;
use std::time::Duration;

use rune_core::time::Instant;
use rune_motion::Vec2;

#[cfg(not(target_arch = "wasm32"))]
use super::FrameSkip;
use super::input::InputLatency;
use super::{
    CompletedPresentTime, FrameCacheCounts, FrameEncoded, FrameExecPath, FrameOutcome,
    FramePacingCode, OnFrameEncoded, SampledSurfaceFrame,
};
use crate::timing::build::{FrameAcquireTiming, ObserverSession, PresentWorkerTiming};
use crate::timing::fast_paths::FrameFastPaths;
use crate::timing::gpu::{CompletedGpuTime, FrameGpuStats, GpuMeta};
use crate::timing::stage::ObservationSlot;
use crate::types::FrameId;

/// Internal outcome payload guaranteeing `outcome == Skipped` iff `skipped.is_some()`.
#[derive(Clone, Copy)]
enum ReportOutcome {
    Drawn,
    #[cfg(not(target_arch = "wasm32"))]
    Unchanged,
    #[cfg(not(target_arch = "wasm32"))]
    Skipped(FrameSkip),
}

/// Explicit per-attempt demand state for a gated observation consumer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AttemptDemand {
    #[default]
    Unlatched,
    Latched {
        enabled: bool,
        epoch: u64,
    },
}

/// Saved outer attempt state returned by [`FrameReports::begin_attempt`] and restored by
/// [`FrameReports::end_attempt`] so nested same-window redraws never clobber an outer frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct SavedAttempt {
    obs_attempt: AttemptDemand,
    pending_cache: Option<FrameCacheCounts>,
    pending_gpu_stats: Option<FrameGpuStats>,
    pending_exec_path: FrameExecPath,
    pending_pacing_code: FramePacingCode,
    pending_paint_passes: Option<u8>,
    pending_present_frame_id: Option<FrameId>,
    pending_drawable_seq: Option<u64>,
    pending_presented_translation: Option<Vec2>,
    saved_sampled: bool,
}

/// A window's hook(s) and the count it numbers reports with.
#[derive(Default)]
pub struct FrameReports(Option<Box<Reporter>>);

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<FrameReports>() == 8);

struct Reporter {
    hook: Option<OnFrameEncoded>,
    obs: Option<ObservationSlot>,
    obs_attempt: AttemptDemand,
    last_obs_epoch: Option<u64>,
    window: Option<Rc<str>>,
    seq: u64,
    refresh_hz: Option<f64>,
    input: InputLatency,
    pending_cache: Option<FrameCacheCounts>,
    pending_gpu_stats: Option<FrameGpuStats>,
    pending_exec_path: FrameExecPath,
    pending_pacing_code: FramePacingCode,
    pending_paint_passes: Option<u8>,
    pending_present_frame_id: Option<FrameId>,
    pending_drawable_seq: Option<u64>,
    pending_presented_translation: Option<Vec2>,
    pending_sampled_surfaces: Vec<SampledSurfaceFrame>,
    saved_sampled_surfaces: Vec<Vec<SampledSurfaceFrame>>,
}

impl Reporter {
    #[inline]
    fn obs_active_epoch(&self) -> Option<u64> {
        let obs = self.obs.as_ref()?;
        match self.obs_attempt {
            AttemptDemand::Latched { enabled, epoch } => enabled.then_some(epoch),
            AttemptDemand::Unlatched => {
                let (enabled, epoch) = obs.gate().state();
                enabled.then_some(epoch)
            }
        }
    }

    #[inline]
    fn obs_wanted(&self) -> bool {
        self.obs_active_epoch().is_some()
    }

    #[inline]
    fn wanted(&self) -> bool {
        self.hook.is_some() || self.obs_wanted()
    }
}

impl FrameReports {
    #[doc(hidden)]
    pub fn new(hook: Option<OnFrameEncoded>, window: Option<&str>) -> Self {
        Self::with_observability(hook, false, None, window)
    }

    #[doc(hidden)]
    pub fn with_presented_seq(
        hook: Option<OnFrameEncoded>,
        track_seq: bool,
        window: Option<&str>,
    ) -> Self {
        Self::with_observability(hook, track_seq, None, window)
    }

    pub fn with_observability(
        hook: Option<OnFrameEncoded>,
        track_seq: bool,
        obs: Option<ObservationSlot>,
        window: Option<&str>,
    ) -> Self {
        let active = hook.is_some() || track_seq || obs.is_some();
        let last_obs_epoch = obs.as_ref().map(|o| o.gate().state().1);
        Self(active.then(|| {
            Box::new(Reporter {
                hook,
                obs,
                obs_attempt: AttemptDemand::Unlatched,
                last_obs_epoch,
                window: window.map(Rc::from),
                seq: 0,
                refresh_hz: None,
                input: InputLatency::default(),
                pending_cache: None,
                pending_gpu_stats: None,
                pending_exec_path: FrameExecPath::Unknown,
                pending_pacing_code: FramePacingCode::Unknown,
                pending_paint_passes: None,
                pending_present_frame_id: None,
                pending_drawable_seq: None,
                pending_presented_translation: None,
                pending_sampled_surfaces: Vec::new(),
                saved_sampled_surfaces: Vec::new(),
            })
        }))
    }

    pub fn begin_attempt(&mut self, obs_state: Option<(bool, u64)>) -> SavedAttempt {
        let Some(r) = self.0.as_mut() else {
            return SavedAttempt::default();
        };
        let saved_sampled = if r.pending_sampled_surfaces.is_empty() {
            false
        } else {
            r.saved_sampled_surfaces
                .push(std::mem::take(&mut r.pending_sampled_surfaces));
            true
        };
        let saved = SavedAttempt {
            obs_attempt: r.obs_attempt,
            pending_cache: r.pending_cache.take(),
            pending_gpu_stats: r.pending_gpu_stats.take(),
            pending_exec_path: std::mem::take(&mut r.pending_exec_path),
            pending_pacing_code: std::mem::take(&mut r.pending_pacing_code),
            pending_paint_passes: r.pending_paint_passes.take(),
            pending_present_frame_id: r.pending_present_frame_id.take(),
            pending_drawable_seq: r.pending_drawable_seq.take(),
            pending_presented_translation: r.pending_presented_translation.take(),
            saved_sampled,
        };
        let (enabled, epoch) = obs_state.unwrap_or((false, 0));
        r.obs_attempt = AttemptDemand::Latched { enabled, epoch };
        if let Some((on, epoch)) = obs_state {
            let epoch_changed = r.last_obs_epoch != Some(epoch);
            r.last_obs_epoch = Some(epoch);
            if r.hook.is_none() && (!on || epoch_changed) {
                r.input.clear();
            }
        }
        saved
    }

    pub fn end_attempt(&mut self, saved: SavedAttempt) {
        if let Some(r) = self.0.as_mut() {
            r.obs_attempt = saved.obs_attempt;
            r.pending_cache = saved.pending_cache;
            r.pending_gpu_stats = saved.pending_gpu_stats;
            r.pending_exec_path = saved.pending_exec_path;
            r.pending_pacing_code = saved.pending_pacing_code;
            r.pending_paint_passes = saved.pending_paint_passes;
            r.pending_present_frame_id = saved.pending_present_frame_id;
            r.pending_drawable_seq = saved.pending_drawable_seq;
            r.pending_presented_translation = saved.pending_presented_translation;
            if saved.saved_sampled {
                r.pending_sampled_surfaces = r.saved_sampled_surfaces.pop().unwrap_or_default();
            } else {
                r.pending_sampled_surfaces.clear();
            }
        }
    }

    /// Retires latched input on web `Unchanged` frames without emitting a legacy `Unchanged` report.
    #[doc(hidden)]
    pub fn record_unchanged_no_report(&mut self, saved: SavedAttempt) {
        if let Some(r) = self.0.as_mut() {
            r.input.on_unchanged();
        }
        self.end_attempt(saved);
    }

    /// Attaches per-frame cache hit/miss counts for the immediately following `Drawn` report.
    #[inline]
    pub fn set_cache_counts(&mut self, counts: FrameCacheCounts) {
        if let Some(r) = self.0.as_mut()
            && r.wanted()
        {
            r.pending_cache = Some(counts);
        }
    }

    /// Attaches per-frame GPU workload and damage counters for the immediately following `Drawn`
    /// report.
    #[inline]
    pub fn set_gpu_stats(&mut self, stats: FrameGpuStats) {
        if let Some(r) = self.0.as_mut()
            && r.wanted()
        {
            r.pending_gpu_stats = Some(stats);
        }
    }

    /// Attaches the canonical execution path for the immediately following frame report.
    #[inline]
    pub fn set_exec_path(&mut self, path: FrameExecPath) {
        if let Some(r) = self.0.as_mut()
            && r.wanted()
        {
            r.pending_exec_path = path;
        }
    }

    /// Attaches the canonical pacing admission/skip code for the immediately following frame report.
    #[inline]
    pub fn set_pacing_code(&mut self, code: FramePacingCode) {
        if let Some(r) = self.0.as_mut()
            && r.wanted()
        {
            r.pending_pacing_code = code;
        }
    }

    /// Attaches the number of paint passes executed for the immediately following frame report.
    #[inline]
    pub fn set_paint_passes(&mut self, passes: u8) {
        if let Some(r) = self.0.as_mut()
            && r.wanted()
        {
            r.pending_paint_passes = Some(passes);
        }
    }

    /// Attaches retained-layer presentation correlation metadata for the immediately following
    /// `Drawn` report (`FrameEncoded::{present_frame_id, drawable_seq, presented_translation}`).
    #[inline]
    pub fn set_present_meta(
        &mut self,
        present_frame_id: Option<FrameId>,
        drawable_seq: Option<u64>,
        presented_translation: Option<Vec2>,
    ) {
        if let Some(r) = self.0.as_mut()
            && r.wanted()
        {
            r.pending_present_frame_id = present_frame_id;
            r.pending_drawable_seq = drawable_seq;
            r.pending_presented_translation = presented_translation;
        }
    }

    /// Invokes `collect` only when an encoded-frame hook or active gated observation consumer is
    /// subscribed, latching deduplicated sampled native-surface frames for the immediately
    /// following `Drawn` report.
    #[inline]
    pub fn collect_sampled_surfaces(
        &mut self,
        collect: impl FnOnce(&mut Vec<SampledSurfaceFrame>),
    ) {
        if let Some(r) = self.0.as_mut()
            && r.wanted()
        {
            r.pending_sampled_surfaces.clear();
            collect(&mut r.pending_sampled_surfaces);
        }
    }

    /// Appends deduplicated sampled native-surface frames in first-seen order onto any already
    /// latched for the current `Drawn` frame when an encoded-frame hook or active gated
    /// observation consumer is subscribed.
    #[inline]
    pub fn merge_sampled_surfaces(&mut self, collect: impl FnOnce(&mut Vec<SampledSurfaceFrame>)) {
        if let Some(r) = self.0.as_mut()
            && r.wanted()
        {
            let mut batch = Vec::new();
            collect(&mut batch);
            for sample in batch {
                if !r.pending_sampled_surfaces.contains(&sample) {
                    r.pending_sampled_surfaces.push(sample);
                }
            }
        }
    }

    /// Returns `Some((gate_epoch, next_seq))` strictly when a gated `FrameObservation` consumer is
    /// registered and active for the current frame attempt. Returns `None` when disabled or when
    /// only `on_frame_encoded` is registered, avoiding per-frame counter snapshots.
    #[inline]
    pub fn obs_fast_path_target(&self) -> Option<(u64, u64)> {
        let r = self.0.as_ref()?;
        let epoch = r.obs_active_epoch()?;
        Some((epoch, r.seq))
    }

    /// Returns `Some((session, next_seq))` strictly when a gated `FrameObservation` consumer is
    /// registered and active for the current frame attempt.
    #[inline]
    pub fn obs_session(&self) -> Option<(ObserverSession, u64)> {
        let r = self.0.as_ref()?;
        let obs = r.obs.as_ref()?;
        let epoch = r.obs_active_epoch()?;
        Some((
            ObserverSession {
                observer_id: obs.observer_id(),
                epoch,
            },
            r.seq,
        ))
    }

    /// Delivers `FrameObservation::FastPaths(snapshot)` to the active gated observation consumer
    /// immediately before the corresponding `FrameObservation::Encoded` report.
    #[inline]
    pub fn deliver_fast_paths(&self, snapshot: &FrameFastPaths) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_fast_paths(snapshot);
        }
    }

    /// Delivers an asynchronously resolved GPU timestamp sample to the active gated observation
    /// consumer so it can backfill `gpu_us` on the matching `seq`.
    #[inline]
    pub fn deliver_gpu_time(&self, completed: CompletedGpuTime) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_gpu_time(completed);
        }
    }

    /// Delivers hardware GPU adapter, driver, and swapchain metadata to the active gated
    /// observation consumer.
    #[inline]
    pub fn deliver_gpu_meta(&self, meta: &GpuMeta) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_gpu_meta(meta);
        }
    }

    /// Delivers an asynchronously resolved scanout/present timing sample to the active gated
    /// observation consumer so it can backfill `present_dt_us` and `target_lag_us` on `seq`.
    #[inline]
    pub fn deliver_presented_time(&self, completed: CompletedPresentTime) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_presented_time(completed);
        }
    }

    /// Delivers a pacing gate-skip classification to the active gated observation consumer.
    #[inline]
    pub fn deliver_gate_skip(&self, code: FramePacingCode) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_gate_skip(code);
        }
    }

    /// Delivers a UI-thread surface-acquisition wait breakdown to the active gated observation
    /// consumer.
    #[inline]
    pub fn deliver_frame_acquire(&self, timing: &FrameAcquireTiming) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_frame_acquire(timing);
        }
    }

    /// Delivers an asynchronously completed off-thread present-worker timing sample to the active
    /// gated observation consumer.
    #[inline]
    pub fn deliver_present_worker(&self, timing: &PresentWorkerTiming) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_present_worker(timing);
        }
    }

    #[inline]
    pub fn wants_input_clock(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|r| r.hook.is_some() || r.obs.as_ref().is_some_and(|o| o.gate().enabled()))
    }

    #[inline]
    pub fn note_input_dispatch(&mut self, at: Instant) {
        let Some(r) = self.0.as_mut() else { return };
        if r.hook.is_none() {
            let Some(obs) = &r.obs else { return };
            let (enabled, epoch) = obs.gate().state();
            if r.last_obs_epoch != Some(epoch) {
                r.last_obs_epoch = Some(epoch);
                r.input.clear();
            }
            if !enabled {
                r.input.clear();
                return;
            }
        }
        r.input.on_input(at);
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub fn note_input_now(&mut self) {
        if !self.wants_input_clock() {
            if let Some(r) = self.0.as_mut() {
                r.input.clear();
            }
            return;
        }
        self.note_input_dispatch(rune_core::time::now());
    }

    #[inline]
    pub fn latch_input(&mut self) {
        if let Some(r) = self.0.as_mut() {
            r.input.on_runtime_latch();
        }
    }

    #[inline]
    pub fn clear_input(&mut self) {
        if let Some(r) = self.0.as_mut() {
            r.input.clear();
        }
    }

    pub fn stamp(&self) -> Option<Instant> {
        self.0
            .as_ref()
            .filter(|r| r.wanted())
            .map(|_| rune_core::time::now())
    }

    #[inline]
    pub fn wanted(&self) -> bool {
        self.0.as_deref().is_some_and(Reporter::wanted)
    }

    #[doc(hidden)]
    #[inline]
    pub fn is_inactive(&self) -> bool {
        self.0.is_none()
    }

    pub fn next_seq(&self) -> Option<u64> {
        self.0.as_ref().map(|r| r.seq)
    }

    /// Sequence number of the most recently reported frame attempt, or `None` before frame 0.
    pub fn last_seq(&self) -> Option<u64> {
        self.0.as_ref().and_then(|r| r.seq.checked_sub(1))
    }

    pub fn set_refresh(&mut self, hz: Option<f64>) {
        if let Some(r) = &mut self.0 {
            r.refresh_hz = hz.filter(|hz| hz.is_finite() && *hz > 0.0);
        }
    }

    pub fn drawn(
        &mut self,
        at: Option<Instant>,
        presents_at: Option<Instant>,
        started: Instant,
        update_ms: f64,
    ) -> Option<u64> {
        self.drawn_with_present(at, None, presents_at, started, update_ms, false)
    }

    pub fn drawn_with_present(
        &mut self,
        at: Option<Instant>,
        present_returned: Option<Instant>,
        presents_at: Option<Instant>,
        started: Instant,
        update_ms: f64,
        urgent_admitted: bool,
    ) -> Option<u64> {
        let r = self.0.as_mut()?;
        let seq = r.seq;
        let deliver_legacy = r.hook.is_some();
        let deliver_obs = r.obs_wanted();
        let cache_counts = r.pending_cache.take();
        let gpu_stats = r.pending_gpu_stats.take();
        let exec_path = std::mem::take(&mut r.pending_exec_path);
        let pacing_code = std::mem::take(&mut r.pending_pacing_code);
        let paint_passes = r.pending_paint_passes.take().unwrap_or(1);
        let present_meta = (
            r.pending_present_frame_id.take(),
            r.pending_drawable_seq.take(),
            r.pending_presented_translation.take(),
        );
        let mut sampled_surfaces = std::mem::take(&mut r.pending_sampled_surfaces);
        r.obs_attempt = AttemptDemand::Unlatched;
        if (deliver_legacy || deliver_obs)
            && let Some(at) = at
        {
            let encode_ms =
                (at.saturating_duration_since(started).as_secs_f64() * 1000.0 - update_ms).max(0.0);
            let input_to_frame = r.input.on_drawn(at);
            self.report(
                deliver_legacy,
                deliver_obs,
                ReportOutcome::Drawn,
                at,
                present_returned,
                presents_at,
                Some((started, update_ms, encode_ms)),
                input_to_frame,
                false,
                cache_counts,
                gpu_stats,
                urgent_admitted,
                exec_path,
                pacing_code,
                paint_passes,
                present_meta,
                sampled_surfaces,
            );
        } else {
            sampled_surfaces.clear();
            if sampled_surfaces.capacity() > 0 {
                r.pending_sampled_surfaces = sampled_surfaces;
            }
            r.input.clear();
            r.seq += 1;
        }
        Some(seq)
    }

    /// Reports a buffered `Drawn` frame encoded off the UI thread (for example a drained Metal
    /// pose-lease record), advancing `seq` without reading or mutating the live UI attempt's
    /// input-latency state, pending per-frame metadata, or observation latch.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn drawn_buffered(
        &mut self,
        started: Instant,
        at: Instant,
        present_returned: Instant,
        exec_path: FrameExecPath,
        paint_passes: u8,
        present_meta: (Option<FrameId>, Option<u64>, Option<Vec2>),
    ) -> Option<u64> {
        let encode_ms = at.saturating_duration_since(started).as_secs_f64() * 1000.0;
        self.report_buffered(
            ReportOutcome::Drawn,
            at,
            Some(present_returned),
            Some((started, 0.0, encode_ms)),
            exec_path,
            paint_passes,
            present_meta,
        )
    }

    /// Reports a buffered `Skipped` frame recorded off the UI thread (for example a drained Metal
    /// pose-lease timeout), advancing `seq` without reading or mutating the live UI attempt's
    /// input-latency state, pending per-frame metadata, or observation latch.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn skipped_buffered(&mut self, reason: FrameSkip, at: Instant, exec_path: FrameExecPath) {
        self.report_buffered(
            ReportOutcome::Skipped(reason),
            at,
            None,
            None,
            exec_path,
            1,
            (None, None, None),
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    fn report_buffered(
        &mut self,
        outcome: ReportOutcome,
        at: Instant,
        present_returned: Option<Instant>,
        work: Option<(Instant, f64, f64)>,
        exec_path: FrameExecPath,
        paint_passes: u8,
        present_meta: (Option<FrameId>, Option<u64>, Option<Vec2>),
    ) -> Option<u64> {
        let r = self.0.as_mut()?;
        let seq = r.seq;
        let deliver_legacy = r.hook.is_some();
        let deliver_obs = r.obs.as_ref().is_some_and(|o| o.gate().enabled());
        if deliver_legacy || deliver_obs {
            self.report(
                deliver_legacy,
                deliver_obs,
                outcome,
                at,
                present_returned,
                None,
                work,
                None,
                false,
                None,
                None,
                false,
                exec_path,
                FramePacingCode::Unknown,
                paint_passes,
                present_meta,
                Vec::new(),
            );
        } else {
            r.seq += 1;
        }
        Some(seq)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn unchanged(&mut self, presents_at: Option<Instant>) {
        self.undrawn(ReportOutcome::Unchanged, presents_at);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn skipped(&mut self, reason: FrameSkip) {
        self.undrawn(ReportOutcome::Skipped(reason), None);
    }

    /// Reports an `Unchanged` or `Skipped` frame, which carries no work, input or cache counts.
    #[cfg(not(target_arch = "wasm32"))]
    fn undrawn(&mut self, outcome: ReportOutcome, presents_at: Option<Instant>) {
        let Some(r) = self.0.as_mut() else { return };
        let deliver_legacy = r.hook.is_some();
        let deliver_obs = r.obs_wanted();
        r.obs_attempt = AttemptDemand::Unlatched;
        r.pending_cache = None;
        r.pending_gpu_stats = None;
        r.pending_present_frame_id = None;
        r.pending_drawable_seq = None;
        r.pending_presented_translation = None;
        r.pending_sampled_surfaces.clear();
        let exec_path = std::mem::take(&mut r.pending_exec_path);
        let pacing_code = std::mem::take(&mut r.pending_pacing_code);
        let paint_passes = r.pending_paint_passes.take().unwrap_or(1);
        let retired_input = match outcome {
            ReportOutcome::Skipped(_) => r.input.on_skipped(),
            _ => { r.input.on_unchanged(); false }
        };
        if deliver_legacy || deliver_obs {
            self.report(
                deliver_legacy,
                deliver_obs,
                outcome,
                rune_core::time::now(),
                None,
                presents_at,
                None,
                None,
                retired_input,
                None,
                None,
                false,
                exec_path,
                pacing_code,
                paint_passes,
                (None, None, None),
                Vec::new(),
            );
        } else {
            r.seq += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn report(
        &mut self,
        deliver_legacy: bool,
        deliver_obs: bool,
        outcome: ReportOutcome,
        at: Instant,
        present_returned: Option<Instant>,
        presents_at: Option<Instant>,
        work: Option<(Instant, f64, f64)>,
        input_to_frame: Option<Duration>,
        retired_input: bool,
        cache_counts: Option<FrameCacheCounts>,
        gpu_stats: Option<FrameGpuStats>,
        urgent_admitted: bool,
        exec_path: FrameExecPath,
        pacing_code: FramePacingCode,
        paint_passes: u8,
        present_meta: (Option<FrameId>, Option<u64>, Option<Vec2>),
        sampled_surfaces: Vec<SampledSurfaceFrame>,
    ) {
        let Some(r) = &mut self.0 else { return };
        let (outcome, skipped) = match outcome {
            ReportOutcome::Drawn => (FrameOutcome::Drawn, None),
            #[cfg(not(target_arch = "wasm32"))]
            ReportOutcome::Unchanged => (FrameOutcome::Unchanged, None),
            #[cfg(not(target_arch = "wasm32"))]
            ReportOutcome::Skipped(reason) => (FrameOutcome::Skipped, Some(reason)),
        };
        let (started, update_ms, encode_ms) =
            (work.map(|w| w.0), work.map(|w| w.1), work.map(|w| w.2));
        let frame = FrameEncoded {
            at,
            present_returned,
            outcome,
            skipped,
            window: r.window.clone(),
            seq: r.seq,
            presents_at,
            started,
            refresh_hz: r.refresh_hz,
            update_ms,
            encode_ms,
            input_to_frame,
            retired_input,
            cache_counts,
            gpu_stats,
            urgent_admitted,
            exec_path,
            pacing_code,
            paint_passes,
            present_frame_id: present_meta.0,
            drawable_seq: present_meta.1,
            presented_translation: present_meta.2,
            sampled_surfaces,
        };
        r.seq += 1;
        if deliver_legacy && let Some(hook) = r.hook.as_mut() {
            hook(&frame);
        }
        if deliver_obs && let Some(obs) = r.obs.as_ref() {
            obs.deliver_encoded(&frame);
        }
        let mut buf = frame.sampled_surfaces;
        buf.clear();
        if buf.capacity() > 0 && r.pending_sampled_surfaces.is_empty() {
            r.pending_sampled_surfaces = buf;
        }
    }
}
