//! Per-window interval aggregation and freeze pinning for cumulative remount, GPU upload, GPU
//! damage, paint-keep, pose-only scroll, pacing, and spatial-node fast-path counters.
//!
//! Retains baseline, latest, and frozen snapshots strictly inside lazily allocated observer state
//! (`Option<Box<FastPathObserver>>` on [`crate::WindowMonitor`]), emitting a typed fixed-numeric
//! [`FastPathsReport`] with zero free-form labels, paths, URLs, or runtime/window/device IDs.

use rune::{
    DamageFastPathSnapshot, DamageWholeReasons, FrameFastPaths, RemountBlockerCounts,
    RemountFastPathSnapshot, UploadFastPathSnapshot, UploadRejectCounts,
};
use rune_present::{
    PacingFastPathSnapshot, PaintKeepFastPathSnapshot, PaintKeepMissReason, PoseFastPathSnapshot,
    PoseTelemetry, SpatialFastPathSnapshot,
};

/// Observed interval aggregate for `LayoutBoundary` remount admission and seven blocker categories.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RemountFastPathsReport {
    pub observed_samples: u64,
    pub interval_resets: u64,
    pub bounded: u64,
    pub blockers: RemountBlockerCounts,
}

impl RemountFastPathsReport {
    #[inline]
    pub const fn blocked(&self) -> u64 {
        self.blockers.total()
    }

    #[inline]
    pub const fn classified(&self) -> u64 {
        self.bounded.saturating_add(self.blockers.total())
    }

    #[inline]
    pub fn bounded_rate(&self) -> Option<f64> {
        let denom = self.classified();
        (denom > 0).then(|| (self.bounded as f64) / (denom as f64))
    }
}

/// Observed interval aggregate for GPU instance-buffer diffing and verified prefix skipping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct UploadFastPathsReport {
    pub observed_samples: u64,
    pub interval_resets: u64,
    pub write_calls: u64,
    pub prefix_hits: u64,
    pub prefix_fallbacks: u64,
    pub no_candidate_calls: u64,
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
    pub reject_reasons: UploadRejectCounts,
}

impl UploadFastPathsReport {
    #[inline]
    pub const fn candidate_calls(&self) -> u64 {
        self.prefix_hits.saturating_add(self.prefix_fallbacks)
    }

    #[inline]
    pub const fn other_calls(&self) -> u64 {
        self.no_candidate_calls.saturating_add(self.patched_calls)
    }

    #[inline]
    pub fn candidate_hit_rate(&self) -> Option<f64> {
        let denom = self.candidate_calls();
        (denom > 0).then(|| (self.prefix_hits as f64) / (denom as f64))
    }

    #[inline]
    pub fn write_call_hit_rate(&self) -> Option<f64> {
        (self.write_calls > 0).then(|| (self.prefix_hits as f64) / (self.write_calls as f64))
    }
}

/// Observed interval aggregate for GPU partial-damage vs whole-frame fallback counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DamageFastPathsReport {
    pub observed_samples: u64,
    pub interval_resets: u64,
    pub partial_frames: u64,
    pub whole_frames: u64,
    pub damage_pct_sum: u64,
    pub whole_reasons: DamageWholeReasons,
}

impl DamageFastPathsReport {
    #[inline]
    pub const fn total_frames(&self) -> u64 {
        self.partial_frames.saturating_add(self.whole_frames)
    }

    #[inline]
    pub fn partial_rate(&self) -> Option<f64> {
        let denom = self.total_frames();
        (denom > 0).then(|| (self.partial_frames as f64) / (denom as f64))
    }

    #[inline]
    pub fn mean_damage_pct(&self) -> Option<f64> {
        let denom = self.total_frames();
        (denom > 0).then(|| (self.damage_pct_sum as f64) / (denom as f64))
    }
}

/// Observed interval aggregate for paint-keep reuse, build paths, and per-reason miss counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PaintKeepFastPathsReport {
    pub observed_samples: u64,
    pub interval_resets: u64,
    pub frames_built: u64,
    pub double_build_frames: u64,
    pub retained_retry_frames: u64,
    pub idle_skipped_frames: u64,
    pub shape_spliced_frames: u64,
    pub hits: u64,
    pub unshifted_hits: u64,
    pub shifted_hits: u64,
    pub misses: u64,
    pub miss_reasons: [u64; PaintKeepMissReason::COUNT],
}

impl PaintKeepFastPathsReport {
    #[inline]
    pub fn hit_rate(&self) -> Option<f64> {
        let denom = self.hits.saturating_add(self.misses);
        (denom > 0).then(|| (self.hits as f64) / (denom as f64))
    }
}

/// Observed interval aggregate for GPU pose-only retained scroll admission and rejection counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PoseFastPathsReport {
    pub observed_samples: u64,
    pub interval_resets: u64,
    pub telemetry: PoseTelemetry,
}

impl PoseFastPathsReport {
    #[inline]
    pub fn admission_rate(&self) -> Option<f64> {
        let denom = self
            .telemetry
            .pose_only_frames
            .saturating_add(self.telemetry.rejected_total);
        (denom > 0).then(|| (self.telemetry.pose_only_frames as f64) / (denom as f64))
    }
}

/// Observed interval aggregate for display-link pacing, acquire misses, scanout, and oversleeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PacingFastPathsReport {
    pub observed_samples: u64,
    pub interval_resets: u64,
    pub hw_period_us: u32,
    pub effective_period_us: u32,
    pub admitted_tick: u64,
    pub admitted_rested: u64,
    pub admitted_urgent: u64,
    pub admitted_slot_retry: u64,
    pub quiet_unclaimed: u64,
    pub display_link_skips_stale: u64,
    pub display_link_skips_submit_gap: u64,
    pub display_link_skips_target_gap: u64,
    pub display_link_skips_drain: u64,
    pub acquire_misses_timeout: u64,
    pub acquire_misses_slot_busy: u64,
    pub acquire_misses_drawable_nil: u64,
    pub acquire_misses_surface: u64,
    pub scanout_on_time: u64,
    pub scanout_late: u64,
    pub scanout_dropped: u64,
    pub timer_oversleeps_minor: u64,
    pub timer_oversleeps_major: u64,
    pub transactional_presents: u64,
    pub watchdog_rebuilds: u64,
    pub ca_target_phase_shifts: u64,
    pub last_tick_age_us: u32,
    pub last_raw_lead_us: i32,
    pub last_tick_interval_us: u32,
    pub drain_floor_us: u32,
    pub drain_plateau_us: u32,
    pub drain_last_pre_skip_lag_us: u32,
    pub drain_last_post_skip_lag_us: u32,
    pub drain_probes_improved: u64,
    pub drain_probes_unchanged: u64,
    pub drain_probes_inconclusive: u64,
    pub drain_floor_latches: u64,
}

/// Observed interval aggregate for GPU spatial-node uploads and persistent chunk-arena hits/misses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SpatialFastPathsReport {
    pub observed_samples: u64,
    pub interval_resets: u64,
    pub spatial_nodes_active: u32,
    pub spatial_upload_bytes: u64,
    pub chunk_hits: u64,
    pub chunk_misses: u64,
}

/// Optional per-window cumulative fast-path and blocker interval aggregate exported under
/// `"fastPaths"` in `rune.perf.v1` and displayed in `PerfPanel`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FastPathsReport {
    pub remount: RemountFastPathsReport,
    pub upload: Option<UploadFastPathsReport>,
    pub damage: Option<DamageFastPathsReport>,
    pub paint_keep: Option<PaintKeepFastPathsReport>,
    pub pose_scroll: Option<PoseFastPathsReport>,
    pub pacing: Option<PacingFastPathsReport>,
    pub spatial: Option<SpatialFastPathsReport>,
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
type PaintKeepInterval = Interval<PaintKeepFastPathSnapshot>;
type PoseInterval = Interval<PoseFastPathSnapshot>;
type PacingInterval = Interval<PacingFastPathSnapshot>;
type SpatialInterval = Interval<SpatialFastPathSnapshot>;

impl<T: Copy> Interval<T> {
    #[inline]
    const fn baseline(snap: T) -> Self {
        Self {
            baseline: snap,
            latest: snap,
            samples: 1,
        }
    }

    /// Extends `slot` with `snap` while `!restart && continues(snap, latest)` holds.
    ///
    /// A transient `snap == None` frame (such as Win32 drag-resize where GPU damage counters are
    /// temporarily absent) preserves the active baseline without incrementing `resets`. Only an
    /// explicit `restart` (gate gap or window switch) or a non-monotonic counter decrease resets
    /// the interval.
    fn track(
        slot: &mut Option<Self>,
        snap: Option<T>,
        restart: bool,
        resets: &mut u64,
        continues: impl FnOnce(&T, &T) -> bool,
    ) {
        match snap {
            None => {
                if restart {
                    if slot.is_some() {
                        *resets = resets.saturating_add(1);
                    }
                    *slot = None;
                }
            }
            Some(snap) => {
                if !restart
                    && let Some(cur) = slot.as_mut()
                    && continues(&snap, &cur.latest)
                {
                    cur.latest = snap;
                    cur.samples = cur.samples.saturating_add(1);
                    return;
                }
                if slot.is_some() {
                    *resets = resets.saturating_add(1);
                }
                *slot = Some(Self::baseline(snap));
            }
        }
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

impl PaintKeepInterval {
    fn project(&self, interval_resets: u64) -> PaintKeepFastPathsReport {
        let d = self
            .latest
            .checked_delta_since(&self.baseline)
            .unwrap_or_default();
        PaintKeepFastPathsReport {
            observed_samples: self.samples,
            interval_resets,
            frames_built: d.frames_built,
            double_build_frames: d.double_build_frames,
            retained_retry_frames: d.retained_retry_frames,
            idle_skipped_frames: d.idle_skipped_frames,
            shape_spliced_frames: d.shape_spliced_frames,
            hits: d.hits,
            unshifted_hits: d.unshifted_hits,
            shifted_hits: d.shifted_hits,
            misses: d.misses,
            miss_reasons: d.miss_reasons,
        }
    }
}

impl PoseInterval {
    fn project(&self, interval_resets: u64) -> PoseFastPathsReport {
        let d = self
            .latest
            .checked_delta_since(&self.baseline)
            .unwrap_or_default();
        PoseFastPathsReport {
            observed_samples: self.samples,
            interval_resets,
            telemetry: d.telemetry,
        }
    }
}

impl PacingInterval {
    fn project(&self, interval_resets: u64) -> PacingFastPathsReport {
        let d = self
            .latest
            .checked_delta_since(&self.baseline)
            .unwrap_or_default();
        PacingFastPathsReport {
            observed_samples: self.samples,
            interval_resets,
            hw_period_us: d.hw_period_us,
            effective_period_us: d.effective_period_us,
            admitted_tick: d.admitted_tick,
            admitted_rested: d.admitted_rested,
            admitted_urgent: d.admitted_urgent,
            admitted_slot_retry: d.admitted_slot_retry,
            quiet_unclaimed: d.quiet_unclaimed,
            display_link_skips_stale: d.display_link_skips_stale,
            display_link_skips_submit_gap: d.display_link_skips_submit_gap,
            display_link_skips_target_gap: d.display_link_skips_target_gap,
            display_link_skips_drain: d.display_link_skips_drain,
            acquire_misses_timeout: d.acquire_misses_timeout,
            acquire_misses_slot_busy: d.acquire_misses_slot_busy,
            acquire_misses_drawable_nil: d.acquire_misses_drawable_nil,
            acquire_misses_surface: d.acquire_misses_surface,
            scanout_on_time: d.scanout_on_time,
            scanout_late: d.scanout_late,
            scanout_dropped: d.scanout_dropped,
            timer_oversleeps_minor: d.timer_oversleeps_minor,
            timer_oversleeps_major: d.timer_oversleeps_major,
            transactional_presents: d.transactional_presents,
            watchdog_rebuilds: d.watchdog_rebuilds,
            ca_target_phase_shifts: d.ca_target_phase_shifts,
            last_tick_age_us: d.last_tick_age_us,
            last_raw_lead_us: d.last_raw_lead_us,
            last_tick_interval_us: d.last_tick_interval_us,
            drain_floor_us: d.drain_floor_us,
            drain_plateau_us: d.drain_plateau_us,
            drain_last_pre_skip_lag_us: d.drain_last_pre_skip_lag_us,
            drain_last_post_skip_lag_us: d.drain_last_post_skip_lag_us,
            drain_probes_improved: d.drain_probes_improved,
            drain_probes_unchanged: d.drain_probes_unchanged,
            drain_probes_inconclusive: d.drain_probes_inconclusive,
            drain_floor_latches: d.drain_floor_latches,
        }
    }
}

impl SpatialInterval {
    fn project(&self, interval_resets: u64) -> SpatialFastPathsReport {
        let d = self
            .latest
            .checked_delta_since(&self.baseline)
            .unwrap_or_default();
        SpatialFastPathsReport {
            observed_samples: self.samples,
            interval_resets,
            spatial_nodes_active: d.spatial_nodes_active,
            spatial_upload_bytes: d.spatial_upload_bytes,
            chunk_hits: d.chunk_hits,
            chunk_misses: d.chunk_misses,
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
    paint_keep: Option<PaintKeepInterval>,
    pose_scroll: Option<PoseInterval>,
    pacing: Option<PacingInterval>,
    spatial: Option<SpatialInterval>,
    remount_resets: u64,
    upload_resets: u64,
    damage_resets: u64,
    paint_keep_resets: u64,
    pose_scroll_resets: u64,
    pacing_resets: u64,
    spatial_resets: u64,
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
                paint_keep: live
                    .paint_keep
                    .as_ref()
                    .map(|p| p.project(live.paint_keep_resets)),
                pose_scroll: live
                    .pose_scroll
                    .as_ref()
                    .map(|p| p.project(live.pose_scroll_resets)),
                pacing: live.pacing.as_ref().map(|p| p.project(live.pacing_resets)),
                spatial: live
                    .spatial
                    .as_ref()
                    .map(|s| s.project(live.spatial_resets)),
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
                // A gate gap or window switch restarts all intervals from this sample.
                let restart = gate_gap || prev_producer.is_some_and(|p| p != producer);
                Interval::track(
                    &mut live.remount,
                    Some(*sample.remount()),
                    restart,
                    &mut live.remount_resets,
                    |s, l| s.is_monotonic_from(l),
                );
                Interval::track(
                    &mut live.upload,
                    sample.upload().copied(),
                    restart,
                    &mut live.upload_resets,
                    |s, l| s.is_monotonic_from(l),
                );
                Interval::track(
                    &mut live.damage,
                    sample.damage().copied(),
                    restart,
                    &mut live.damage_resets,
                    |s, l| s.is_monotonic_from(l),
                );
                Interval::track(
                    &mut live.paint_keep,
                    sample.paint_keep().copied(),
                    restart,
                    &mut live.paint_keep_resets,
                    |s, l| s.is_monotonic_from(l),
                );
                Interval::track(
                    &mut live.pose_scroll,
                    sample.pose().copied(),
                    restart,
                    &mut live.pose_scroll_resets,
                    |s, l| s.is_monotonic_from(l),
                );
                Interval::track(
                    &mut live.pacing,
                    sample.pacing().copied(),
                    restart,
                    &mut live.pacing_resets,
                    |s, l| s.is_monotonic_from(l),
                );
                Interval::track(
                    &mut live.spatial,
                    sample.spatial().copied(),
                    restart,
                    &mut live.spatial_resets,
                    |s, l| s.is_monotonic_from(l),
                );
            }
        }
    }
}
