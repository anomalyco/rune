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
        let mut updated_sample: Option<FrameSample> = None;
        let mut newly_breached = false;
        let mut now_breached = false;
        let mut new_work: Option<std::time::Duration> = None;

        if let Some(sample) = self.frames.last_mut()
            && target_seq.is_none_or(|s| sample.seq == s)
        {
            matched_seq = Some(sample.seq);
            sample
                .stages
                .get_or_insert_with(StageTimes::default)
                .add_stage(rune::FrameStage::A11y, dur);
            if let Some(prev_work) = sample.work {
                let was_breached = prev_work >= self.config.work_budget;
                let total_work = prev_work.saturating_add(dur);
                now_breached = total_work >= self.config.work_budget;
                newly_breached = !was_breached && now_breached;
                sample.work = Some(total_work);
                new_work = Some(total_work);
                self.latency.replace_latest(total_work);
                sample.rolling_p995 = self.latency.quantile(rune_perf::live::Quantile::P995);
                self.stats_window
                    .add_latest_stage(rune::FrameStage::A11y, dur, now_breached);
            }
            updated_sample = Some(*sample);
        }

        let trigger_hit = newly_breached && self.capture == super::CaptureState::ArmedTrigger;

        let backfilled_export = self.export_ring.active_mut().and_then(|ring| {
            ring.backfill_stage(
                matched_seq,
                rune::FrameStage::A11y,
                dur,
                new_work,
                now_breached,
                trigger_hit,
            )
        });

        if let Some(seq) = matched_seq {
            if let Some(br) = self.recent_breaches.last_mut()
                && br.seq == seq
            {
                br.stages
                    .get_or_insert_with(StageTimes::default)
                    .add_stage(rune::FrameStage::A11y, dur);
                if let Some(w) = new_work {
                    br.work = Some(w);
                    if let Some(s) = updated_sample {
                        br.rolling_p995 = s.rolling_p995;
                    }
                }
            } else if newly_breached
                && let Some(sample) = updated_sample
            {
                self.recent_breaches.push(sample);
            }

            if let Some(peak) = self.held_peak.as_mut()
                && peak.sample.seq == seq
            {
                peak.sample
                    .stages
                    .get_or_insert_with(StageTimes::default)
                    .add_stage(rune::FrameStage::A11y, dur);
                if let Some(w) = new_work {
                    peak.sample.work = Some(w);
                    if let Some(s) = updated_sample {
                        peak.sample.rolling_p995 = s.rolling_p995;
                    }
                }
                if let Some((frame, _)) = peak.export_frame.as_mut() {
                    if let Some(idx) = crate::stages::stage_index(rune::FrameStage::A11y) {
                        let us = crate::spans::nanos_to_us_round(dur.as_nanos());
                        frame.add_stage_us(idx, us);
                    }
                    if let Some(w) = new_work {
                        frame.set_work_and_breach(w, now_breached, trigger_hit);
                    }
                }
            } else if let Some(sample) = updated_sample
                && let Some(w) = new_work
                && self.held_peak.as_ref().is_none_or(|p| {
                    sample.at >= p.expires_at || p.sample.work.is_none_or(|prev| w >= prev)
                })
            {
                let host_spans = self.host_spans_for_seq(seq);
                self.held_peak = Some(super::HeldPeak {
                    sample,
                    host_spans,
                    export_frame: backfilled_export,
                    expires_at: sample.at + self.config.peak_hold,
                });
            }

            if trigger_hit && let Some(sample) = updated_sample {
                self.enter_frozen(sample.at);
                self.sync_gate();
            }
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
