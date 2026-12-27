//! Pure-Rust `VK_GOOGLE_display_timing` correlation tracker mapping non-zero Vulkan `presentID`
//! tags back to `(owner_id, FrameEncoded::seq)` for opt-in `FrameObservation::PresentedTime` and
//! `FrameObservation::TouchPresented` delivery across all pages sharing one swapchain.
//!
//! Zero heap allocations and zero platform calls: callers supply `(now, now_ns)` on the platform's
//! monotonic clock (`CLOCK_MONOTONIC` on Android). Unavailable or invalid driver timings
//! (`present_id == 0`, `actual_present_time_ns == 0`, or timestamps outside the monotonic sanity
//! window) are never substituted with Choreographer or queue-submit timestamps.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(target_os = "android", test, feature = "test-hooks")),
    allow(dead_code)
)]

use rune_gpu::PastPresentationTiming;

use std::time::Duration;

use crate::frame::stage::{
    CompletedPresentTime, PendingTouchPresent, PresentMarginTiming, ResolvedTouchPresent,
};
use crate::time::Instant;

/// Fixed ring capacity for in-flight `(present_id, owner_id, frame_seq, target_ns)` entries.
#[doc(hidden)]
pub const MAX_PENDING_PRESENTS: usize = 16;
/// Maximum inter-present gap counted as an active frame cadence interval rather than idle rest.
const MAX_CADENCE_GAP_NS: u64 = 500_000_000;
/// Maximum skew between `actual_present_time_ns` and `submitted_ns` (or ahead of `now_ns`)
/// accepted when validating driver timestamps (guards against non-`CLOCK_MONOTONIC` domains
/// without dropping valid samples harvested after > 60 s of idle time).
const MAX_CLOCK_SKEW_NS: u64 = 60_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingPresent {
    present_id: u32,
    owner_id: u64,
    gate_epoch: u64,
    frame_seq: u64,
    target_ns: Option<u64>,
    submitted_ns: u64,
    touch: Option<PendingTouchPresent>,
}

fn instant_to_mono_ns(target: Instant, now: Instant, now_ns: u64) -> Option<u64> {
    if target >= now {
        let delta = u64::try_from(target.duration_since(now).as_nanos()).ok()?;
        now_ns.checked_add(delta)
    } else {
        let delta = u64::try_from(now.duration_since(target).as_nanos()).ok()?;
        now_ns.checked_sub(delta)
    }
}

/// Correlates submitted Vulkan `presentID` tags with completed `PastPresentationTiming` samples
/// for a single shared swapchain, isolating entries by owning observer `owner_id`.
#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct DisplayTimingTracker {
    next_id: u32,
    pending: [Option<PendingPresent>; MAX_PENDING_PRESENTS],
    pending_next: usize,
    prev_actual_ns: Option<u64>,
    refresh_duration_ns: Option<u64>,
}

impl DisplayTimingTracker {
    #[must_use]
    #[doc(hidden)]
    pub const fn new() -> Self {
        Self {
            next_id: 0,
            pending: [None; MAX_PENDING_PRESENTS],
            pending_next: 0,
            prev_actual_ns: None,
            refresh_duration_ns: None,
        }
    }

    /// Returns `true` when at least one unresolved pending entry is tracked for any owner.
    #[inline]
    #[must_use]
    #[doc(hidden)]
    pub fn has_pending(&self) -> bool {
        self.pending.iter().any(Option::is_some)
    }

    /// Returns `true` when at least one unresolved pending entry is tracked for `owner_id`.
    #[inline]
    #[must_use]
    #[doc(hidden)]
    pub fn has_pending_for_owner(&self, owner_id: u64) -> bool {
        self.pending
            .iter()
            .any(|slot| slot.is_some_and(|entry| entry.owner_id == owner_id))
    }

    /// Drops pending correlations and cadence history for all owners while keeping `next_id`
    /// advancing so stale `presentID` values cannot alias newly submitted frames.
    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.drain_discarded_and_clear(|_, _| {});
    }

    /// Removes pending correlations belonging solely to `owner_id`, yielding each unresolved
    /// touch-tracked entry in oldest-to-newest submission order as `TouchPresentStatus::Discarded`
    /// (with all durations `None`). Other owners and swapchain cadence history stay untouched.
    #[doc(hidden)]
    pub fn drain_discarded_for_owner(
        &mut self,
        owner_id: u64,
        mut on_discarded: impl FnMut(ResolvedTouchPresent),
    ) {
        let start = self.pending_next;
        for offset in 0..MAX_PENDING_PRESENTS {
            let idx = (start + offset) % MAX_PENDING_PRESENTS;
            if let Some(entry) = self.pending[idx].take_if(|e| e.owner_id == owner_id)
                && let Some(touch) = entry.touch
            {
                on_discarded(ResolvedTouchPresent {
                    gate_epoch: touch.gate_epoch,
                    timing: touch.into_discarded(),
                });
            }
        }
    }

    /// Clears pending correlations and cadence history across all owners, yielding each pending
    /// touch-tracked entry in oldest-to-newest submission order as
    /// `(owner_id, TouchPresentStatus::Discarded)` (with all durations `None`). Keeps `next_id`
    /// advancing so stale `presentID` tags cannot alias.
    #[doc(hidden)]
    pub fn drain_discarded_and_clear(
        &mut self,
        mut on_discarded: impl FnMut(u64, ResolvedTouchPresent),
    ) {
        let start = self.pending_next;
        for offset in 0..MAX_PENDING_PRESENTS {
            let idx = (start + offset) % MAX_PENDING_PRESENTS;
            if let Some(entry) = self.pending[idx].take()
                && let Some(touch) = entry.touch
            {
                on_discarded(
                    entry.owner_id,
                    ResolvedTouchPresent {
                        gate_epoch: touch.gate_epoch,
                        timing: touch.into_discarded(),
                    },
                );
            }
        }
        self.pending_next = 0;
        self.prev_actual_ns = None;
        self.refresh_duration_ns = None;
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_refresh_duration_ns(&mut self, ns: Option<u64>) {
        self.refresh_duration_ns = ns.filter(|&v| v > 0);
    }

    #[inline]
    #[must_use]
    #[doc(hidden)]
    pub const fn refresh_duration_ns(&self) -> Option<u64> {
        self.refresh_duration_ns
    }

    /// Allocates the next non-zero wrapping `presentID` (`1..=u32::MAX`) unique across all owners
    /// sharing this swapchain, and records its correlation to `(owner_id, gate_epoch, frame_seq)`,
    /// paced `target` instant, and `submitted_ns` (`now_ns`).
    ///
    /// If overwriting the 16-slot ring evicts an unresolved pending entry with attached touch
    /// metadata, returns `(evicted_owner_id, Discarded)` (with all durations `None`).
    #[doc(hidden)]
    pub fn alloc_and_record(
        &mut self,
        owner_id: u64,
        gate_epoch: u64,
        frame_seq: u64,
        target: Option<Instant>,
        now: Instant,
        now_ns: u64,
    ) -> (u32, Option<(u64, ResolvedTouchPresent)>) {
        let mut id = self.next_id.wrapping_add(1);
        if id == 0 {
            id = 1;
        }
        self.next_id = id;
        let target_ns = target.and_then(|t| instant_to_mono_ns(t, now, now_ns));
        let evicted = self.pending[self.pending_next]
            .replace(PendingPresent {
                present_id: id,
                owner_id,
                gate_epoch,
                frame_seq,
                target_ns,
                submitted_ns: now_ns,
                touch: None,
            })
            .and_then(|old| {
                let touch = old.touch?;
                Some((
                    old.owner_id,
                    ResolvedTouchPresent {
                        gate_epoch: touch.gate_epoch,
                        timing: touch.into_discarded(),
                    },
                ))
            });
        self.pending_next = (self.pending_next + 1) % MAX_PENDING_PRESENTS;
        (id, evicted)
    }

    /// Attaches post-encode touch-latency correlation metadata to the pending entry matching both
    /// `owner_id` and `present_id`. Returns `true` when found, or `false` if `present_id == 0`,
    /// absent, or owned by a different page.
    #[doc(hidden)]
    pub fn attach_touch(
        &mut self,
        owner_id: u64,
        present_id: u32,
        touch: PendingTouchPresent,
    ) -> bool {
        if present_id == 0 {
            return false;
        }
        for slot in &mut self.pending {
            if let Some(entry) = slot.as_mut()
                && entry.present_id == present_id
                && entry.owner_id == owner_id
            {
                entry.touch = Some(touch);
                return true;
            }
        }
        false
    }

    fn take_pending(&mut self, present_id: u32) -> Option<PendingPresent> {
        self.pending
            .iter_mut()
            .find_map(|slot| slot.take_if(|entry| entry.present_id == present_id))
    }

    /// Correlates drained `samples` against pending frames and invokes
    /// `deliver(owner_id, gate_epoch, sample)`
    /// for each valid actual presentation timestamp and `deliver_touch(owner_id, resolved)` for
    /// each resolved or unavailable touch-tracked frame.
    ///
    /// Samples with `present_id == 0` or no matching pending frame are ignored. Samples with
    /// `actual_present_time_ns == 0`, skewed more than 60 s from `submitted_ns`, or more than
    /// 60 s ahead of `now_ns` are rejected as invalid/unavailable before updating cadence history
    /// (breaking the interval with `prev_actual_ns = None` so a bogus timestamp never poisons
    /// subsequent valid cadence). Valid samples harvested after > 60 s of idle time remain
    /// accepted because skew is checked against `submitted_ns` rather than `now_ns - 60 s`.
    #[doc(hidden)]
    pub fn ingest(
        &mut self,
        samples: &[PastPresentationTiming],
        now_ns: u64,
        mut deliver: impl FnMut(u64, u64, CompletedPresentTime),
        deliver_touch: impl FnMut(u64, ResolvedTouchPresent),
    ) {
        self.ingest_with_margin(
            samples,
            now_ns,
            |owner, gate_epoch, pt, _margin| deliver(owner, gate_epoch, pt),
            deliver_touch,
        );
    }

    /// Like [`Self::ingest`], also yielding each valid sample's [`PresentMarginTiming`]
    /// (`present_margin` and `earliest_to_actual`) derived from `VK_GOOGLE_display_timing`.
    #[doc(hidden)]
    pub fn ingest_with_margin(
        &mut self,
        samples: &[PastPresentationTiming],
        now_ns: u64,
        mut deliver: impl FnMut(u64, u64, CompletedPresentTime, PresentMarginTiming),
        mut deliver_touch: impl FnMut(u64, ResolvedTouchPresent),
    ) {
        for sample in samples {
            if sample.present_id == 0 {
                continue;
            }
            let Some(entry) = self.take_pending(sample.present_id) else {
                continue;
            };
            let actual = sample.actual_present_time_ns;
            if actual == 0
                || actual.abs_diff(entry.submitted_ns) > MAX_CLOCK_SKEW_NS
                || actual > now_ns.saturating_add(MAX_CLOCK_SKEW_NS)
            {
                self.prev_actual_ns = None;
                if let Some(touch) = entry.touch {
                    deliver_touch(
                        entry.owner_id,
                        ResolvedTouchPresent {
                            gate_epoch: touch.gate_epoch,
                            timing: touch.into_unavailable(),
                        },
                    );
                }
                continue;
            }
            let present_dt_us = self
                .prev_actual_ns
                .and_then(|prev| actual.checked_sub(prev))
                .filter(|&dt| dt > 0 && dt <= MAX_CADENCE_GAP_NS)
                .map(|dt| (dt / 1_000).min(u64::from(u32::MAX)) as u32);
            if self.prev_actual_ns.is_none_or(|prev| actual >= prev) {
                self.prev_actual_ns = Some(actual);
            }
            let target_lag_us = entry.target_ns.map(|t_ns| {
                let diff_us = (i128::from(actual) - i128::from(t_ns)) / 1_000;
                diff_us.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32
            });
            let earliest_to_actual = (sample.earliest_present_time_ns > 0
                && sample.earliest_present_time_ns <= actual)
                .then(|| Duration::from_nanos(actual - sample.earliest_present_time_ns));
            let margin = PresentMarginTiming::new(
                entry.frame_seq,
                Some(Duration::from_nanos(sample.present_margin_ns)),
                earliest_to_actual,
            );
            deliver(
                entry.owner_id,
                entry.gate_epoch,
                CompletedPresentTime {
                    seq: entry.frame_seq,
                    present_dt_us,
                    target_lag_us,
                },
                margin,
            );
            if let Some(touch) = entry.touch {
                deliver_touch(
                    entry.owner_id,
                    ResolvedTouchPresent {
                        gate_epoch: touch.gate_epoch,
                        timing: touch.into_presented(actual),
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod margin_tests {
    use super::*;

    #[test]
    fn computes_present_margin_and_earliest_to_actual_validity() {
        let mut tracker = DisplayTimingTracker::new();
        let now = crate::time::now();
        let base_ns = 1_000_000_000u64;
        let (id1, _) = tracker.alloc_and_record(1, 7, 10, None, now, base_ns);
        let (id2, _) = tracker.alloc_and_record(1, 7, 11, None, now, base_ns);
        let (id3, _) = tracker.alloc_and_record(1, 7, 12, None, now, base_ns);
        let (id4, _) = tracker.alloc_and_record(1, 7, 13, None, now, base_ns);

        let samples = [
            PastPresentationTiming {
                present_id: id1,
                desired_present_time_ns: 0,
                actual_present_time_ns: base_ns + 16_000_000,
                earliest_present_time_ns: base_ns + 8_000_000,
                present_margin_ns: 2_500_000,
            },
            PastPresentationTiming {
                present_id: id2,
                desired_present_time_ns: 0,
                actual_present_time_ns: base_ns + 24_000_000,
                earliest_present_time_ns: 0,
                present_margin_ns: 0,
            },
            PastPresentationTiming {
                present_id: id3,
                desired_present_time_ns: 0,
                actual_present_time_ns: base_ns + 32_000_000,
                earliest_present_time_ns: base_ns + 40_000_000,
                present_margin_ns: 123,
            },
            PastPresentationTiming {
                present_id: id4,
                desired_present_time_ns: 0,
                actual_present_time_ns: 0,
                earliest_present_time_ns: base_ns,
                present_margin_ns: 500,
            },
        ];

        let mut margins = Vec::new();
        tracker.ingest_with_margin(
            &samples,
            base_ns + 40_000_000,
            |_, _, _, m| margins.push(m),
            |_, _| {},
        );
        assert_eq!(margins.len(), 3);
        assert_eq!(margins[0].seq, 10);
        assert_eq!(margins[0].present_margin, Some(Duration::from_nanos(2_500_000)));
        assert_eq!(margins[0].earliest_to_actual, Some(Duration::from_nanos(8_000_000)));
        assert_eq!(margins[1].seq, 11);
        assert_eq!(margins[1].present_margin, Some(Duration::ZERO));
        assert_eq!(margins[1].earliest_to_actual, None);
        assert_eq!(margins[2].seq, 12);
        assert_eq!(margins[2].present_margin, Some(Duration::from_nanos(123)));
        assert_eq!(margins[2].earliest_to_actual, None);
    }
}
