//! Frame encoding ingestion, post-frame accessibility backfill, and asynchronous GPU/present
//! correlation for [`WindowMonitor`].

use std::time::Duration;

use rune::time::Instant;
use rune::{FrameCacheCounts, FrameGpuStats, FrameOutcome, FrameSkip};
use rune_perf::live::Quantile;
use rune_present::{CompletedPresentTime, FrameExecPath, FramePacingCode};

use super::{CaptureState, FrameSample, HeldPeak, WindowMonitor};
use crate::export_ring::AttemptRecord;
use crate::spans::HostAttribution;
use crate::stages::StageTimes;

pub(super) struct EncodedInput {
    pub(super) at: Instant,
    pub(super) present_returned: Option<Instant>,
    pub(super) presents_at: Option<Instant>,
    pub(super) seq: u64,
    pub(super) outcome: FrameOutcome,
    pub(super) skipped: Option<FrameSkip>,
    pub(super) update_ms: Option<f64>,
    pub(super) encode_ms: Option<f64>,
    pub(super) input_to_frame: Option<Duration>,
    pub(super) cache: Option<FrameCacheCounts>,
    pub(super) gpu_stats: Option<FrameGpuStats>,
    pub(super) exec_path: FrameExecPath,
    pub(super) pacing_code: FramePacingCode,
    pub(super) paint_passes: u8,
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
            && let Some(held) = peak.export_frame.as_mut()
        {
            held.frame.set_gpu_us(completed.gpu_us);
        }
    }

    pub(crate) fn observe_presented_time(&mut self, completed: CompletedPresentTime) {
        if self.capture.is_frozen() {
            return;
        }
        if let Some(ring) = self.export_ring.active_mut() {
            let _ = ring.backfill_presented_time(
                completed.seq,
                completed.present_dt_us,
                completed.target_lag_us,
            );
        }
        if let Some(peak) = self.held_peak.as_mut()
            && peak.sample.seq == completed.seq
            && let Some(held) = peak.export_frame.as_mut()
        {
            held.frame
                .set_presented_time(completed.present_dt_us, completed.target_lag_us);
        }
    }

    pub(crate) fn observe_gate_skip(&mut self, code: FramePacingCode) {
        if self.capture.is_frozen() {
            return;
        }
        self.export_ring.record_gate_skip(code);
    }

    pub(super) fn observe_encoded_full(&mut self, input: EncodedInput) {
        if self.capture.is_frozen() {
            return;
        }
        let EncodedInput {
            at,
            present_returned,
            presents_at,
            seq,
            outcome,
            skipped,
            update_ms,
            encode_ms,
            input_to_frame,
            cache,
            gpu_stats,
            exec_path,
            pacing_code,
            paint_passes,
        } = input;

        let epoch = *self.epoch.get_or_insert(at);
        self.activity.on_outcome(at, outcome);
        let (stages, ui_alloc) = self.attempt.take_for_encoded(seq);
        let host_attr = self.spans.take_for_encoded(seq);
        self.last_host_attribution = Some(host_attr);

        let is_drawn = outcome == FrameOutcome::Drawn;
        self.last_attempt = if is_drawn {
            super::LastAttempt::Drawn(seq)
        } else {
            super::LastAttempt::Undrawn(seq)
        };

        let exec_path = if exec_path != FrameExecPath::Unknown {
            exec_path
        } else if let Some(skip) = skipped {
            match skip {
                FrameSkip::Timeout => FrameExecPath::SkippedTimeout,
                FrameSkip::Covered => FrameExecPath::SkippedCovered,
                FrameSkip::Surface => FrameExecPath::SkippedSurface,
                _ => FrameExecPath::Unknown,
            }
        } else {
            FrameExecPath::Unknown
        };
        let pacing_code = if pacing_code != FramePacingCode::Unknown {
            pacing_code
        } else if presents_at.is_some() {
            FramePacingCode::Tick
        } else {
            FramePacingCode::Unknown
        };
        let present_wait = present_returned.map(|p| p.saturating_duration_since(at));

        let work = is_drawn
            .then(|| frame_work_parts(update_ms, encode_ms))
            .flatten();
        let breached = is_drawn && work.is_some_and(|w| w >= self.config.work_budget);
        let trigger_hit = self.capture == CaptureState::ArmedTrigger && breached;

        let mut grew = false;
        let (ring_opt, materialized) = self.export_ring.active_or_materialize_mut();
        grew |= materialized;
        let recorded_export = ring_opt.and_then(|ring| {
            let (held, ring_grew) = ring.record_attempt(AttemptRecord {
                seq,
                epoch,
                at,
                outcome,
                work,
                stages,
                host_attr,
                input_to_frame,
                ui_alloc,
                cache,
                gpu_stats,
                exec_path,
                pacing_code,
                paint_passes,
                present_wait,
                breached,
                trigger_hit,
                quiet_threshold_us: self.config.quiet_attempt_threshold_us,
            });
            grew |= ring_grew;
            held
        });

        if !is_drawn {
            if grew {
                self.sync_gauge();
            }
            return;
        }

        let rolling_p995 = work.and_then(|w| {
            self.latency.push(w);
            grew |= self.stats_window.push(
                stages,
                cache,
                input_to_frame,
                ui_alloc.map(|a| a.bytes),
                breached,
            );
            self.latency.quantile(Quantile::P995)
        });

        let sample = FrameSample {
            seq,
            at,
            work,
            stages,
            input_to_frame,
            ui_alloc,
            cache,
            rolling_p995,
        };

        self.last_drawn_host_attribution = Some(host_attr);
        let drawn_spans = match host_attr {
            HostAttribution::Available(sum) => Some(sum),
            HostAttribution::Unavailable(_) => None,
        };

        grew |= self.frames.push(sample);
        if !self.spans.table().is_empty() || drawn_spans.is_some() {
            grew |= self.frame_host_spans.push((seq, drawn_spans));
        }

        if breached {
            grew |= self.recent_breaches.push(sample);
        }

        if let Some(w) = work
            && self
                .held_peak
                .as_ref()
                .is_none_or(|p| at >= p.expires_at || p.sample.work.is_none_or(|prev| w >= prev))
        {
            self.held_peak = Some(HeldPeak {
                sample,
                host_spans: drawn_spans,
                export_frame: recorded_export,
                expires_at: at + self.config.peak_hold,
            });
        }

        if trigger_hit {
            self.enter_frozen(at);
            self.sync_gate();
        } else if grew {
            self.sync_gauge();
        }
    }

    pub(crate) fn record_post_frame_a11y(&mut self, target_seq: Option<u64>, dur: Duration) {
        if self.capture.is_frozen() {
            return;
        }
        // When `target_seq` is `None`, never mutate a stale previous `Drawn` frame if the most
        // recent attempt was `Unchanged` or `Skipped` (or if no attempt has been recorded yet).
        let (effective_seq, allow_drawn_mutation) = match target_seq {
            Some(seq) => (Some(seq), true),
            None => match self.last_attempt {
                super::LastAttempt::None => return,
                super::LastAttempt::Drawn(seq) => (Some(seq), true),
                super::LastAttempt::Undrawn(seq) => (Some(seq), false),
            },
        };

        let mut matched_seq = effective_seq;
        let mut updated_sample: Option<FrameSample> = None;
        let mut newly_breached = false;
        let mut now_breached = false;
        let mut new_work: Option<Duration> = None;

        if allow_drawn_mutation
            && let Some(sample) = self.frames.last_mut()
            && effective_seq.is_some_and(|s| sample.seq == s)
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
                sample.rolling_p995 = self.latency.quantile(Quantile::P995);
                self.stats_window
                    .add_latest_stage(rune::FrameStage::A11y, dur, now_breached);
            }
            updated_sample = Some(*sample);
        }

        let trigger_hit = newly_breached && self.capture == CaptureState::ArmedTrigger;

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

        if allow_drawn_mutation && let Some(seq) = matched_seq {
            let mut grew = false;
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
                grew |= self.recent_breaches.push(sample);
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
                if let Some(held) = peak.export_frame.as_mut() {
                    if let Some(idx) = crate::stages::stage_index(rune::FrameStage::A11y) {
                        let us = crate::spans::nanos_to_us_round(dur.as_nanos());
                        held.frame.add_stage_us(idx, us);
                    }
                    if let Some(w) = new_work {
                        held.frame.set_work_and_breach(w, now_breached, trigger_hit);
                    }
                }
            } else if let Some(sample) = updated_sample
                && let Some(w) = new_work
                && self.held_peak.as_ref().is_none_or(|p| {
                    sample.at >= p.expires_at || p.sample.work.is_none_or(|prev| w >= prev)
                })
            {
                let host_spans = self.host_spans_for_seq(seq);
                self.held_peak = Some(HeldPeak {
                    sample,
                    host_spans,
                    export_frame: backfilled_export,
                    expires_at: sample.at + self.config.peak_hold,
                });
            }

            if trigger_hit && let Some(sample) = updated_sample {
                self.enter_frozen(sample.at);
                self.sync_gate();
            } else if grew {
                self.sync_gauge();
            }
        }
    }

    pub(crate) fn record_post_frame_a11y_spans(
        &mut self,
        target_seq: Option<u64>,
        extra: crate::spans::HostSpanSummary,
    ) {
        if self.capture.is_frozen() {
            return;
        }
        if extra.len == 0
            && extra.omitted_us == 0
            && extra.poll_count == 0
            && extra.top_system.is_none()
        {
            return;
        }
        let seq = match target_seq {
            Some(s) => match self.last_attempt {
                super::LastAttempt::Drawn(last) if last == s => s,
                _ if self.frames.last().is_some_and(|f| f.seq == s) => s,
                _ => return,
            },
            None => match self.last_attempt {
                super::LastAttempt::Drawn(last) => last,
                super::LastAttempt::None | super::LastAttempt::Undrawn(_) => return,
            },
        };

        if let Some(HostAttribution::Available(base)) = self.last_host_attribution {
            self.last_host_attribution = Some(HostAttribution::Available(
                crate::spans::merge_summaries(base, extra),
            ));
        }
        if let Some(HostAttribution::Available(base)) = self.last_drawn_host_attribution {
            self.last_drawn_host_attribution = Some(HostAttribution::Available(
                crate::spans::merge_summaries(base, extra),
            ));
        }
        if let Some((s, sum_slot)) = self.frame_host_spans.last_mut()
            && *s == seq
        {
            *sum_slot = Some(sum_slot.map_or(extra, |base| {
                crate::spans::merge_summaries(base, extra)
            }));
        }

        let mut grew = false;
        let updated_export = self.export_ring.active_mut().and_then(|ring| {
            let (held, ring_grew) = ring.backfill_host_spans(seq, extra);
            grew |= ring_grew;
            held
        });

        if let Some(peak) = self.held_peak.as_mut()
            && peak.sample.seq == seq
        {
            peak.host_spans = Some(peak.host_spans.map_or(extra, |base| {
                crate::spans::merge_summaries(base, extra)
            }));
            if let Some(held) = updated_export {
                peak.export_frame = Some(held);
            } else if let Some(held) = peak.export_frame.as_mut() {
                let mut local_sys = Vec::new();
                if let Some(prev) = held.top_system {
                    local_sys.push(prev);
                    held.frame.set_top_system_idx(1, false);
                }
                held.frame.merge_host_spans(extra, &mut local_sys);
                held.top_system = held.frame.top_system_from(&local_sys);
            }
        }

        if grew {
            self.sync_gauge();
        }
    }
}

pub(super) fn frame_work_parts(
    update_ms: Option<f64>,
    encode_ms: Option<f64>,
) -> Option<Duration> {
    let (u, e) = update_ms.zip(encode_ms)?;
    let total_ms = u + e;
    if !u.is_finite() || !e.is_finite() || u < 0.0 || e < 0.0 || !total_ms.is_finite() {
        return None;
    }
    Duration::try_from_secs_f64(total_ms / 1000.0).ok()
}