//! Borrowed, allocation-free read-only snapshot over a [`WindowMonitor`].

use rune::FrameStage;
use rune::time::Instant;
use rune_perf::live::{BudgetVerdict, CacheCounts, LatencyHistogram};

use super::{Capture, FrameCacheSummary, FrameSample, Readiness, WindowMonitor};
use crate::activity::Activity;
use crate::fast_paths::FastPathsReport;
use crate::spans::{HostAttribution, HostSpanSummary};
use crate::stages::StageTimes;

/// Borrowed, zero-clone snapshot of a [`WindowMonitor`].
pub struct WindowSnapshot<'a> {
    pub(super) monitor: &'a WindowMonitor,
    pub(super) eval_at: Instant,
}

impl<'a> WindowSnapshot<'a> {
    pub fn capture(&self) -> Capture {
        self.monitor.capture.public()
    }

    pub fn readiness(&self) -> Readiness {
        let seen = self.monitor.latency.len().min(usize::from(u16::MAX)) as u16;
        let needed = self.monitor.config.minimum_samples;
        if seen >= needed {
            Readiness::Ready
        } else {
            Readiness::Warming { seen, needed }
        }
    }

    /// Exact P99.5 budget compliance verdict against `MonitorConfig::minimum_samples`.
    pub fn verdict(&self) -> BudgetVerdict {
        self.monitor
            .latency
            .verdict(usize::from(self.monitor.config.minimum_samples))
    }

    pub fn activity(&self) -> Activity {
        self.monitor
            .activity
            .classify(self.eval_at, &self.monitor.config)
    }

    pub fn latency(&self) -> &'a LatencyHistogram {
        &self.monitor.latency
    }

    pub fn frames(&self) -> impl Iterator<Item = &'a FrameSample> + 'a {
        self.monitor.frames.iter()
    }

    pub fn recent_breaches(&self) -> impl Iterator<Item = &'a FrameSample> + 'a {
        self.monitor.recent_breaches.iter()
    }

    pub fn held_peak(&self) -> Option<&'a FrameSample> {
        self.monitor
            .held_peak
            .as_ref()
            .filter(|p| self.eval_at < p.expires_at)
            .map(|p| &p.sample)
    }

    pub fn worst(&self) -> Option<&'a FrameSample> {
        self.monitor.worst_sample()
    }

    /// Returns the most recently drained `Drawn` frame's [`HostAttribution`].
    pub fn last_drawn_host_attribution(&self) -> Option<HostAttribution> {
        self.monitor.last_drawn_host_attribution()
    }

    /// Returns the host sub-span summary pinned alongside the active held peak.
    pub fn held_peak_host_spans(&self) -> Option<HostSpanSummary> {
        self.monitor.held_peak_host_spans(self.eval_at)
    }

    /// Returns the host sub-span summary matching [`Self::worst`], if retained.
    pub fn worst_host_spans(&self) -> Option<HostSpanSummary> {
        self.monitor.worst_host_spans()
    }

    /// Most recently reported display refresh rate (Hz) from `FrameEncoded::refresh_hz`.
    pub fn display_hz(&self) -> Option<f64> {
        self.monitor.display_hz()
    }

    pub fn mean_stages(&self) -> Option<StageTimes> {
        self.monitor.stats_window.mean_stages()
    }

    pub fn dominant_breach_stage(&self) -> Option<FrameStage> {
        self.monitor.stats_window.dominant_breach_stage()
    }

    pub fn eligible_stage_frames(&self) -> usize {
        self.monitor.stats_window.eligible_count
    }

    /// Rolling memo and paint-keep cache hit/miss totals across the 1,000-frame stats window.
    pub fn cache_summary(&self) -> FrameCacheSummary {
        self.monitor.stats_window.cache_summary
    }

    /// Accumulated app-defined cache hit/miss counts for `slot` (`0..APP_CACHE_SLOTS`).
    pub fn app_cache(&self, slot: usize) -> CacheCounts {
        self.monitor
            .app_caches
            .get(slot)
            .copied()
            .unwrap_or_default()
    }

    /// Observed interval aggregate for cumulative remount and GPU upload fast-path counters,
    /// pinned strictly to the freeze instant while [`Capture::Frozen`].
    pub fn fast_paths(&self) -> Option<FastPathsReport> {
        self.monitor.fast_paths_report()
    }
}

impl WindowMonitor {
    #[inline]
    pub(crate) fn gpu_meta(&self) -> Option<&rune::GpuMeta> {
        self.gpu_meta.as_deref()
    }

    pub(crate) fn observe_gpu_meta(&mut self, meta: &rune::GpuMeta) {
        if self.capture.is_frozen() {
            return;
        }
        self.gpu_meta = Some(Box::new(meta.clone()));
        self.sync_gauge();
    }

    pub(crate) fn observe_gpu_time(&mut self, completed: rune::CompletedGpuTime) {
        if self.capture.is_frozen() {
            return;
        }
        if let Some(ring) = self.export_ring.active_mut() {
            let _ = ring.backfill_gpu_us(completed.seq, completed.gpu_us);
        }
        if let Some(peak) = self.held_peak.as_mut()
            && peak.sample.seq == completed.seq
            && let Some((frame, _)) = peak.export_frame.as_mut()
        {
            frame.set_gpu_us(completed.gpu_us);
        }
    }

    pub(crate) fn record_post_frame_a11y(
        &mut self,
        target_seq: Option<u64>,
        dur: std::time::Duration,
    ) {
        if self.capture.is_frozen() {
            return;
        }
        let mut matched_seq = target_seq;
        if let Some(sample) = self.frames.last_mut()
            && target_seq.is_none_or(|s| sample.seq == s)
        {
            matched_seq = Some(sample.seq);
            sample
                .stages
                .get_or_insert_with(StageTimes::default)
                .add_stage(rune::FrameStage::A11y, dur);
            if sample.work.is_some() {
                self.stats_window
                    .add_latest_stage(rune::FrameStage::A11y, dur);
            }
        }
        if let Some(seq) = matched_seq {
            if let Some(br) = self.recent_breaches.last_mut()
                && br.seq == seq
            {
                br.stages
                    .get_or_insert_with(StageTimes::default)
                    .add_stage(rune::FrameStage::A11y, dur);
            }
            if let Some(peak) = self.held_peak.as_mut()
                && peak.sample.seq == seq
            {
                peak.sample
                    .stages
                    .get_or_insert_with(StageTimes::default)
                    .add_stage(rune::FrameStage::A11y, dur);
                if let Some((frame, _)) = peak.export_frame.as_mut()
                    && let Some(idx) = crate::stages::stage_index(rune::FrameStage::A11y)
                {
                    let us = crate::spans::nanos_to_us_round(dur.as_nanos());
                    frame.add_stage_us(idx, us);
                }
            }
        }
        if let Some(ring) = self.export_ring.active_mut() {
            let _ = ring.backfill_stage(matched_seq, rune::FrameStage::A11y, dur);
        }
    }
}

pub(super) fn frame_work_parts(
    update_ms: Option<f64>,
    encode_ms: Option<f64>,
) -> Option<std::time::Duration> {
    let (u, e) = update_ms.zip(encode_ms)?;
    let total_ms = u + e;
    if !u.is_finite() || !e.is_finite() || u < 0.0 || e < 0.0 || !total_ms.is_finite() {
        return None;
    }
    std::time::Duration::try_from_secs_f64(total_ms / 1000.0).ok()
}
