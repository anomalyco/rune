//! Per-window interval aggregation and freeze pinning for cumulative remount and GPU upload
//! fast-path counters.
//!
//! Retains baseline, latest, and frozen snapshots strictly inside lazily allocated observer state
//! (`Option<Box<FastPathObserver>>` on [`crate::WindowMonitor`]), emitting a typed fixed-numeric
//! [`FastPathsReport`] with zero free-form labels, paths, URLs, or runtime/window/device IDs.

use rune::{
    FrameFastPaths, RemountBlockerCounts, RemountFastPathSnapshot, UploadFastPathSnapshot,
    UploadRejectCounts,
};

/// Observed interval aggregate for `LayoutBoundary` remount admission and seven blocker categories.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RemountFastPathsReport {
    /// Number of observed frame samples covered by this unbroken runtime interval (`>= 1`).
    pub observed_samples: u64,
    /// Number of mid-capture interval restarts caused by a gate gap, window switch, or counter reset.
    pub interval_resets: u64,
    /// `CommitKind::Remount` commits solved inside an eligible `LayoutBoundary` over the interval.
    pub bounded: u64,
    /// `CommitKind::Remount` commits blocked from `LayoutBoundary` over the interval, by reason.
    pub blockers: RemountBlockerCounts,
}

impl RemountFastPathsReport {
    /// Total blocked `CommitKind::Remount` commits across all seven blocker categories.
    #[inline]
    pub const fn blocked(&self) -> u64 {
        self.blockers.total()
    }

    /// Total classified `CommitKind::Remount` commits (`bounded + blocked()`).
    #[inline]
    pub const fn classified(&self) -> u64 {
        self.bounded.saturating_add(self.blockers.total())
    }

    /// Share of classified `CommitKind::Remount` commits admitted to `LayoutBoundary`
    /// (`bounded / (bounded + blocked)`), or `None` when zero classified remounts occurred.
    #[inline]
    pub fn bounded_rate(&self) -> Option<f64> {
        let denom = self.classified();
        (denom > 0).then(|| (self.bounded as f64) / (denom as f64))
    }
}

/// Observed interval aggregate for GPU instance-buffer diffing and verified prefix skipping.
///
/// Population is `Renderer::write_instances` calls (`write_calls`), partitioned into
/// `prefix_hits + prefix_fallbacks + no_candidate_calls + patched_calls`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct UploadFastPathsReport {
    /// Number of observed GPU frame samples covered by this unbroken renderer interval (`>= 1`).
    pub observed_samples: u64,
    /// Number of mid-capture upload interval restarts (renderer recreation, counter reset, gate gap, or window switch).
    pub interval_resets: u64,
    /// Total `Renderer::write_instances` calls observed over the interval.
    pub write_calls: u64,
    /// Non-empty candidate prefix proofs (`prefix_len > 0`) admitted to skip shadow diffing.
    pub prefix_hits: u64,
    /// Non-empty candidate prefix proofs (`prefix_len > 0`) rejected fail-closed to full diffing.
    pub prefix_fallbacks: u64,
    /// Non-patched `write_instances` calls with no candidate prefix proof (`None` or `prefix_len == 0`).
    pub no_candidate_calls: u64,
    /// Loop-only `write_patched_slots` calls.
    pub patched_calls: u64,
    pub skipped_prefix_instances: u64,
    pub skipped_prefix_bytes: u64,
    pub scanned_instances: u64,
    pub scanned_bytes: u64,
    pub compared_instances: u64,
    pub proof_compared_instances: u64,
    pub uploaded_spans: u64,
    pub uploaded_instances: u64,
    pub uploaded_bytes: u64,
    /// Breakdown of `prefix_fallbacks` across the eight renderer rejection reasons.
    pub reject_reasons: UploadRejectCounts,
}

impl UploadFastPathsReport {
    /// Total non-empty candidate prefix calls (`prefix_hits + prefix_fallbacks`).
    #[inline]
    pub const fn candidate_calls(&self) -> u64 {
        self.prefix_hits.saturating_add(self.prefix_fallbacks)
    }

    /// Non-candidate `write_instances` calls (`no_candidate_calls + patched_calls`).
    #[inline]
    pub const fn other_calls(&self) -> u64 {
        self.no_candidate_calls.saturating_add(self.patched_calls)
    }

    /// Hit rate among non-empty candidate prefix proofs (`prefix_hits / (prefix_hits + prefix_fallbacks)`),
    /// or `None` when `candidate_calls() == 0`.
    #[inline]
    pub fn candidate_hit_rate(&self) -> Option<f64> {
        let denom = self.candidate_calls();
        (denom > 0).then(|| (self.prefix_hits as f64) / (denom as f64))
    }

    /// Share of all `Renderer::write_instances` calls that skipped a verified non-empty prefix
    /// (`prefix_hits / write_calls`), or `None` when `write_calls == 0`.
    #[inline]
    pub fn write_call_hit_rate(&self) -> Option<f64> {
        (self.write_calls > 0).then(|| (self.prefix_hits as f64) / (self.write_calls as f64))
    }
}

/// Optional per-window cumulative fast-path and blocker interval aggregate exported under
/// `"fastPaths"` in `rune.perf.v1` and displayed in `PerfPanel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FastPathsReport {
    pub remount: RemountFastPathsReport,
    /// Present only when a live GPU renderer was observed during the active interval; `None` on
    /// CPU-only or unavailable-renderer windows.
    pub upload: Option<UploadFastPathsReport>,
}

#[derive(Clone, Copy, Debug)]
struct RemountInterval {
    baseline: RemountFastPathSnapshot,
    latest: RemountFastPathSnapshot,
    samples: u64,
}

impl RemountInterval {
    #[inline]
    const fn baseline(snap: RemountFastPathSnapshot) -> Self {
        Self {
            baseline: snap,
            latest: snap,
            samples: 1,
        }
    }

    fn project(&self, interval_resets: u64) -> RemountFastPathsReport {
        let (bounded, blockers) = self
            .latest
            .checked_delta_since(&self.baseline)
            .unwrap_or_default();
        RemountFastPathsReport {
            observed_samples: self.samples,
            interval_resets,
            bounded,
            blockers,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct UploadInterval {
    baseline: UploadFastPathSnapshot,
    latest: UploadFastPathSnapshot,
    samples: u64,
}

impl UploadInterval {
    #[inline]
    const fn baseline(snap: UploadFastPathSnapshot) -> Self {
        Self {
            baseline: snap,
            latest: snap,
            samples: 1,
        }
    }

    fn project(&self, interval_resets: u64) -> UploadFastPathsReport {
        let d = self
            .latest
            .checked_delta_since(&self.baseline)
            .unwrap_or_default();
        UploadFastPathsReport {
            observed_samples: self.samples,
            interval_resets,
            write_calls: d.write_calls,
            prefix_hits: d.prefix_hits,
            prefix_fallbacks: d.prefix_fallbacks,
            no_candidate_calls: d.no_candidate_calls(),
            patched_calls: d.patched_calls,
            skipped_prefix_instances: d.skipped_prefix_instances,
            skipped_prefix_bytes: d.skipped_prefix_bytes,
            scanned_instances: d.scanned_instances,
            scanned_bytes: d.scanned_bytes,
            compared_instances: d.compared_instances,
            proof_compared_instances: d.proof_compared_instances,
            uploaded_spans: d.uploaded_spans,
            uploaded_instances: d.uploaded_instances,
            uploaded_bytes: d.uploaded_bytes,
            reject_reasons: d.reject_reasons,
        }
    }
}

#[derive(Clone, Debug)]
enum ObserverState {
    Live {
        gate_epoch: Option<u64>,
        remount: Option<RemountInterval>,
        upload: Option<UploadInterval>,
        remount_resets: u64,
        upload_resets: u64,
    },
    Frozen(Option<FastPathsReport>),
}

impl Default for ObserverState {
    fn default() -> Self {
        Self::empty_live()
    }
}

impl ObserverState {
    const fn empty_live() -> Self {
        Self::Live {
            gate_epoch: None,
            remount: None,
            upload: None,
            remount_resets: 0,
            upload_resets: 0,
        }
    }
}

#[derive(Clone, Copy)]
enum ObserverEvent<'a> {
    Observe(&'a FrameFastPaths),
    Freeze,
    ResetLive,
}

/// Heap-allocated per-window observer state machine retaining baseline, latest, and frozen
/// fast-path snapshots without inflating inline monitor or frame-ring structs.
#[derive(Clone, Debug, Default)]
pub(crate) struct FastPathObserver {
    state: ObserverState,
}

impl FastPathObserver {
    #[inline]
    pub(crate) fn boxed() -> Box<Self> {
        Box::new(Self::default())
    }

    pub(crate) fn observe(&mut self, sample: &FrameFastPaths) {
        self.step(ObserverEvent::Observe(sample));
    }

    pub(crate) fn freeze(&mut self) {
        self.step(ObserverEvent::Freeze);
    }

    pub(crate) fn reset_live(&mut self) {
        self.step(ObserverEvent::ResetLive);
    }

    pub(crate) fn live_report(&self) -> Option<FastPathsReport> {
        match &self.state {
            ObserverState::Live {
                remount: Some(rem),
                upload,
                remount_resets,
                upload_resets,
                ..
            } => Some(FastPathsReport {
                remount: rem.project(*remount_resets),
                upload: upload.as_ref().map(|u| u.project(*upload_resets)),
            }),
            ObserverState::Live { remount: None, .. } | ObserverState::Frozen(_) => None,
        }
    }

    pub(crate) fn frozen_report(&self) -> Option<FastPathsReport> {
        match &self.state {
            ObserverState::Frozen(report) => *report,
            ObserverState::Live { .. } => None,
        }
    }

    fn step(&mut self, event: ObserverEvent<'_>) {
        match event {
            ObserverEvent::ResetLive => {
                self.state = ObserverState::empty_live();
            }
            ObserverEvent::Freeze => {
                if matches!(self.state, ObserverState::Live { .. }) {
                    let pinned = self.live_report();
                    self.state = ObserverState::Frozen(pinned);
                }
            }
            ObserverEvent::Observe(sample) => {
                let ObserverState::Live {
                    gate_epoch,
                    remount,
                    upload,
                    remount_resets,
                    upload_resets,
                } = &mut self.state
                else {
                    return;
                };

                let gate_gap = gate_epoch.is_some_and(|prev| prev != sample.gate_epoch());
                let window_switch = remount
                    .as_ref()
                    .is_some_and(|r| r.latest.producer_id() != sample.remount().producer_id());

                if gate_gap || window_switch {
                    if remount.is_some() {
                        *remount_resets = remount_resets.saturating_add(1);
                    }
                    if upload.is_some() {
                        *upload_resets = upload_resets.saturating_add(1);
                    }
                    *remount = Some(RemountInterval::baseline(*sample.remount()));
                    *upload = sample.upload().copied().map(UploadInterval::baseline);
                    *gate_epoch = Some(sample.gate_epoch());
                    return;
                }

                match remount {
                    None => *remount = Some(RemountInterval::baseline(*sample.remount())),
                    Some(cur) if sample.remount().is_monotonic_from(&cur.latest) => {
                        cur.latest = *sample.remount();
                        cur.samples = cur.samples.saturating_add(1);
                    }
                    Some(_) => {
                        *remount_resets = remount_resets.saturating_add(1);
                        *remount = Some(RemountInterval::baseline(*sample.remount()));
                    }
                }

                match sample.upload().copied() {
                    None => {
                        if upload.take().is_some() {
                            *upload_resets = upload_resets.saturating_add(1);
                        }
                    }
                    Some(u) => match upload {
                        None => *upload = Some(UploadInterval::baseline(u)),
                        Some(cur) if u.is_monotonic_from(&cur.latest) => {
                            cur.latest = u;
                            cur.samples = cur.samples.saturating_add(1);
                        }
                        Some(_) => {
                            *upload_resets = upload_resets.saturating_add(1);
                            *upload = Some(UploadInterval::baseline(u));
                        }
                    },
                }

                *gate_epoch = Some(sample.gate_epoch());
            }
        }
    }
}
