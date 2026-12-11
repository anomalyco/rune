//! Per-window interval aggregation and freeze pinning for cumulative remount and GPU upload
//! fast-path counters.
//!
//! Retains baseline, latest, and frozen snapshots strictly inside lazily allocated observer state
//! (`Option<Box<FastPathObserver>>` on [`crate::WindowMonitor`]), emitting a typed fixed-numeric
//! [`FastPathsReport`] with zero free-form labels, paths, URLs, or runtime/window/device IDs.

use rune::{
    DamageFastPathSnapshot, DamageWholeReasons, FrameFastPaths, RemountBlockerCounts,
    RemountFastPathSnapshot, UploadFastPathSnapshot, UploadRejectCounts,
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

/// Observed interval aggregate for GPU partial-damage vs whole-frame fallback counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DamageFastPathsReport {
    /// Number of observed GPU frame samples covered by this unbroken damage interval (`>= 1`).
    pub observed_samples: u64,
    /// Number of mid-capture damage interval restarts (gate gap, window switch, or counter reset).
    pub interval_resets: u64,
    /// GPU frames drawn with partial damage over the interval.
    pub partial_frames: u64,
    /// GPU frames drawn whole over the interval.
    pub whole_frames: u64,
    /// Sum of per-frame `damage_pct` (`0..=100`) across all classified GPU frames in the interval.
    pub damage_pct_sum: u64,
    /// Breakdown of `whole_frames` by fallback reason.
    pub whole_reasons: DamageWholeReasons,
}

impl DamageFastPathsReport {
    /// Total classified GPU frames (`partial_frames + whole_frames`).
    #[inline]
    pub const fn total_frames(&self) -> u64 {
        self.partial_frames.saturating_add(self.whole_frames)
    }

    /// Share of classified GPU frames drawn partially (`partial_frames / total_frames`),
    /// or `None` when `total_frames() == 0`.
    #[inline]
    pub fn partial_rate(&self) -> Option<f64> {
        let denom = self.total_frames();
        (denom > 0).then(|| (self.partial_frames as f64) / (denom as f64))
    }

    /// Mean surface damage percentage (`0.0..=100.0`) over classified GPU frames,
    /// or `None` when `total_frames() == 0`.
    #[inline]
    pub fn mean_damage_pct(&self) -> Option<f64> {
        let denom = self.total_frames();
        (denom > 0).then(|| (self.damage_pct_sum as f64) / (denom as f64))
    }
}

/// Optional per-window cumulative fast-path and blocker interval aggregate exported under
/// `"fastPaths"` in `rune.perf.v1` and displayed in `PerfPanel`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FastPathsReport {
    pub remount: RemountFastPathsReport,
    /// Present only when a live GPU renderer was observed during the active interval; `None` on
    /// CPU-only or unavailable-renderer windows.
    pub upload: Option<UploadFastPathsReport>,
    /// Present only when live GPU surface damage telemetry was observed during the active interval;
    /// `None` on CPU-only or synthetic windows without damage counters.
    pub damage: Option<DamageFastPathsReport>,
}

/// Baseline and latest cumulative snapshots of one unbroken counter interval.
#[derive(Clone, Copy, Debug)]
struct Interval<T> {
    baseline: T,
    latest: T,
    samples: u64,
}

type RemountInterval = Interval<RemountFastPathSnapshot>;
type UploadInterval = Interval<UploadFastPathSnapshot>;
type DamageInterval = Interval<DamageFastPathSnapshot>;

impl<T: Copy> Interval<T> {
    #[inline]
    const fn baseline(snap: T) -> Self {
        Self {
            baseline: snap,
            latest: snap,
            samples: 1,
        }
    }

    /// Extends `slot` with `snap` while `continues(snap, latest)` holds; otherwise restarts it
    /// at `snap` (or clears it when `snap` is `None`), counting a dropped interval in `resets`.
    fn track(
        slot: &mut Option<Self>,
        snap: Option<T>,
        resets: &mut u64,
        continues: impl FnOnce(&T, &T) -> bool,
    ) {
        if let (Some(cur), Some(snap)) = (slot.as_mut(), snap)
            && continues(&snap, &cur.latest)
        {
            cur.latest = snap;
            cur.samples = cur.samples.saturating_add(1);
            return;
        }
        if slot.is_some() {
            *resets = resets.saturating_add(1);
        }
        *slot = snap.map(Self::baseline);
    }
}

impl RemountInterval {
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

impl UploadInterval {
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

impl DamageInterval {
    fn project(&self, interval_resets: u64) -> DamageFastPathsReport {
        let d = self
            .latest
            .checked_delta_since(&self.baseline)
            .unwrap_or_default();
        DamageFastPathsReport {
            observed_samples: self.samples,
            interval_resets,
            partial_frames: d.partial_frames,
            whole_frames: d.whole_frames,
            damage_pct_sum: d.damage_pct_sum,
            whole_reasons: d.whole_reasons,
        }
    }
}

/// Live intervals plus the restart counts that survive each interval reset.
#[derive(Clone, Debug, Default)]
struct LiveState {
    gate_epoch: Option<u64>,
    remount: Option<RemountInterval>,
    upload: Option<UploadInterval>,
    damage: Option<DamageInterval>,
    remount_resets: u64,
    upload_resets: u64,
    damage_resets: u64,
}

#[derive(Clone, Debug)]
enum ObserverState {
    Live(LiveState),
    Frozen(Option<FastPathsReport>),
}

impl Default for ObserverState {
    fn default() -> Self {
        Self::Live(LiveState::default())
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
            ObserverState::Live(live) => live.remount.as_ref().map(|rem| FastPathsReport {
                remount: rem.project(live.remount_resets),
                upload: live.upload.as_ref().map(|u| u.project(live.upload_resets)),
                damage: live.damage.as_ref().map(|d| d.project(live.damage_resets)),
            }),
            ObserverState::Frozen(_) => None,
        }
    }

    pub(crate) fn frozen_report(&self) -> Option<FastPathsReport> {
        match &self.state {
            ObserverState::Frozen(report) => *report,
            ObserverState::Live(_) => None,
        }
    }

    fn step(&mut self, event: ObserverEvent<'_>) {
        match event {
            ObserverEvent::ResetLive => self.state = ObserverState::default(),
            ObserverEvent::Freeze => {
                if matches!(self.state, ObserverState::Live(_)) {
                    self.state = ObserverState::Frozen(self.live_report());
                }
            }
            ObserverEvent::Observe(sample) => {
                let ObserverState::Live(live) = &mut self.state else {
                    return;
                };
                let epoch = sample.gate_epoch();
                let gate_gap = live.gate_epoch.replace(epoch).is_some_and(|p| p != epoch);
                let producer = sample.remount().producer_id();
                let prev_producer = live.remount.as_ref().map(|r| r.latest.producer_id());
                // A gate gap or window switch restarts both intervals from this sample.
                let restart = gate_gap || prev_producer.is_some_and(|p| p != producer);
                let (rem, up, dmg) = (
                    Some(*sample.remount()),
                    sample.upload().copied(),
                    sample.damage().copied(),
                );
                Interval::track(&mut live.remount, rem, &mut live.remount_resets, |s, l| {
                    !restart && s.is_monotonic_from(l)
                });
                Interval::track(&mut live.upload, up, &mut live.upload_resets, |s, l| {
                    !restart && s.is_monotonic_from(l)
                });
                Interval::track(&mut live.damage, dmg, &mut live.damage_resets, |s, l| {
                    !restart && s.is_monotonic_from(l)
                });
            }
        }
    }
}
