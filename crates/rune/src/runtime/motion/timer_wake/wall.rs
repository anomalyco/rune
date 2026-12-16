//! Wall-clock deadline state on [`FrameState`]: unkeyed wall-clock wakes, keyed replaceable
//! wall-clock wakes sharing [`crate::WakeKey`], and the view's earliest [`Cx::wake_at_wall_time`]
//! deadline. Deadlines stay stored in wall-clock nanoseconds since `UNIX_EPOCH` and project onto
//! the logical clock dynamically so sleep/wake, NTP steps, and `notify_clock_change` re-evaluate
//! them immediately without leaking stale monotonic timers.

use std::time::Duration;

use crate::clock::{
    NS_PER_SEC, system_time_to_unix_ns, unix_ns_to_system_time,
};
use crate::time::SystemTime;

/// Maximum forward projection onto the logical clock (1 year, matching `Tx::wake_at`).
const MAX_WALL_WAKE_SECS: f64 = 31_536_000.0;

/// One armed keyed wall-clock wake stored sorted by `(deadline_ns, key)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) struct KeyedWallWakeDeadline {
    pub(in crate::runtime) deadline_ns: i128,
    pub(in crate::runtime) key: crate::WakeKey,
}

#[inline]
pub(in crate::runtime) fn clock_secs_to_ns(clock: f64) -> i128 {
    if !clock.is_finite() {
        return 0;
    }
    let ns = (clock * 1e9_f64).round();
    if ns >= (i128::MAX as f64) {
        i128::MAX
    } else if ns <= (i128::MIN as f64) {
        i128::MIN
    } else {
        ns as i128
    }
}

/// Projects a wall-clock deadline (`deadline_ns`) onto the logical clock (`clock`) relative to the
/// current wall time (`now_wall_ns`), rounding up by 1 ULP if `f64` rounding would otherwise fall
/// short of `deadline_ns` under virtual wall-clock stepping.
#[inline]
pub(in crate::runtime) fn project_wall_deadline(
    deadline_ns: i128,
    now_wall_ns: i128,
    clock: f64,
    virtual_offset_ns: Option<i128>,
) -> f64 {
    let base = if clock.is_finite() { clock.max(0.0) } else { 0.0 };
    let remaining_ns = deadline_ns.saturating_sub(now_wall_ns);
    if remaining_ns <= 0 {
        return base;
    }
    let remaining_secs = (remaining_ns as f64) / (NS_PER_SEC as f64);
    if !remaining_secs.is_finite() || remaining_secs >= MAX_WALL_WAKE_SECS {
        return base + MAX_WALL_WAKE_SECS;
    }
    let mut projected = base + remaining_secs;
    if let Some(offset) = virtual_offset_ns
        && offset.saturating_add(clock_secs_to_ns(projected)) < deadline_ns
    {
        projected = f64::from_bits(projected.to_bits() + 1);
    }
    projected
}

#[inline]
fn min_ns(a: Option<i128>, b: Option<i128>) -> Option<i128> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

#[derive(Default)]
pub(in crate::runtime) struct WallWakeState {
    /// Virtual wall-clock anchor (`wall_ns - clock_ns`) for deterministic headless tests; `None`
    /// reads `crate::time::system_now()` live.
    virtual_offset_ns: Option<i128>,
    /// Unkeyed sorted wall-clock deadlines (nanoseconds since `UNIX_EPOCH`).
    unkeyed: Vec<i128>,
    /// Keyed replaceable wall-clock deadlines sorted by `(deadline_ns, key)`.
    keyed: Vec<KeyedWallWakeDeadline>,
    /// Earliest wall-clock deadline requested by the view via `Cx::wake_at_wall_time` during its
    /// most recent commit.
    view_deadline: Option<i128>,
}

impl WallWakeState {
    /// Current wall-clock timestamp in nanoseconds since `UNIX_EPOCH` at logical `clock`.
    #[inline]
    pub(in crate::runtime) fn now_ns(&self, clock: f64) -> i128 {
        match self.virtual_offset_ns {
            Some(offset) => offset.saturating_add(clock_secs_to_ns(clock)),
            None => system_time_to_unix_ns(crate::time::system_now()),
        }
    }

    /// Current wall-clock time at logical `clock`.
    #[inline]
    pub(in crate::runtime) fn now(&self, clock: f64) -> SystemTime {
        unix_ns_to_system_time(self.now_ns(clock))
    }

    /// Current virtual wall-clock time at logical `clock` when pinned via `set_virtual_time` or
    /// `advance_virtual_time`, or `None` when tracking the live system clock.
    #[inline]
    pub(in crate::runtime) fn virtual_now(&self, clock: f64) -> Option<SystemTime> {
        self.virtual_offset_ns.map(|_| self.now(clock))
    }

    /// Pins the virtual wall clock so it reads `at` at the current logical `clock` and advances
    /// lock-step with future logical clock deltas.
    #[inline]
    pub(in crate::runtime) fn set_virtual_time(&mut self, at: SystemTime, clock: f64) {
        let target_ns = system_time_to_unix_ns(at);
        self.virtual_offset_ns = Some(target_ns.saturating_sub(clock_secs_to_ns(clock)));
    }

    /// Advances the virtual wall clock by `by` without changing the logical clock (simulating
    /// sleep/wake or a forward NTP step). If no virtual wall clock was set yet, anchors it to the
    /// current system time plus `by`.
    #[inline]
    pub(in crate::runtime) fn advance_virtual_time(&mut self, by: Duration, clock: f64) {
        let delta = i128::try_from(by.as_nanos()).unwrap_or(i128::MAX);
        let next_ns = self.now_ns(clock).saturating_add(delta);
        self.virtual_offset_ns = Some(next_ns.saturating_sub(clock_secs_to_ns(clock)));
    }

    #[inline]
    pub(in crate::runtime) fn insert_unkeyed(&mut self, deadline_ns: i128) {
        if let Err(index) = self.unkeyed.binary_search(&deadline_ns) {
            self.unkeyed.insert(index, deadline_ns);
        }
    }

    #[inline]
    pub(in crate::runtime) fn remove_key(&mut self, key: crate::WakeKey) -> bool {
        if let Some(pos) = self.keyed.iter().position(|entry| entry.key == key) {
            self.keyed.remove(pos);
            true
        } else {
            false
        }
    }

    pub(in crate::runtime) fn set_keyed(
        &mut self,
        key: crate::WakeKey,
        deadline_ns: i128,
        #[cfg(test)] mutations: &mut u64,
    ) {
        let order = |entry: &KeyedWallWakeDeadline, d: i128, k: crate::WakeKey| {
            entry.deadline_ns.cmp(&d).then_with(|| entry.key.cmp(&k))
        };
        if let Some(pos) = self.keyed.iter().position(|entry| entry.key == key) {
            if self.keyed[pos].deadline_ns == deadline_ns {
                return;
            }
            #[cfg(test)]
            {
                *mutations += 1;
            }
            let after_prev = pos == 0 || order(&self.keyed[pos - 1], deadline_ns, key).is_lt();
            let before_next =
                pos + 1 == self.keyed.len() || order(&self.keyed[pos + 1], deadline_ns, key).is_gt();
            if after_prev && before_next {
                self.keyed[pos].deadline_ns = deadline_ns;
                return;
            }
            self.keyed.remove(pos);
        } else {
            #[cfg(test)]
            {
                *mutations += 1;
            }
        }
        let index = self
            .keyed
            .partition_point(|entry| order(entry, deadline_ns, key).is_lt());
        self.keyed
            .insert(index, KeyedWallWakeDeadline { deadline_ns, key });
    }

    #[inline]
    pub(in crate::runtime) fn set_view_deadline(&mut self, deadline_ns: Option<i128>) {
        self.view_deadline = deadline_ns;
    }

    /// Earliest armed wall-clock deadline projected onto logical `clock`.
    #[inline]
    pub(in crate::runtime) fn next_logical_deadline(&self, clock: f64) -> Option<f64> {
        let earliest = min_ns(
            min_ns(self.unkeyed.first().copied(), self.keyed.first().map(|e| e.deadline_ns)),
            self.view_deadline,
        )?;
        let now_ns = self.now_ns(clock);
        Some(project_wall_deadline(earliest, now_ns, clock, self.virtual_offset_ns))
    }

    /// Earliest armed wall-clock deadline excluding keyed wall wakes shadowed by `pending_keyed`.
    #[inline]
    pub(in crate::runtime) fn next_unshadowed_logical_deadline(
        &self,
        clock: f64,
        pending_keyed: &[crate::el::KeyedWake],
    ) -> Option<f64> {
        let keyed = if pending_keyed.is_empty() {
            self.keyed.first().map(|e| e.deadline_ns)
        } else {
            self.keyed
                .iter()
                .find(|entry| {
                    !pending_keyed.iter().any(|pending| {
                        pending.key == entry.key
                            && match pending.op {
                                crate::el::KeyedWakeOp::Cancel => true,
                                crate::el::KeyedWakeOp::AtWall(due_ns) => due_ns > entry.deadline_ns,
                                crate::el::KeyedWakeOp::At(_)
                                | crate::el::KeyedWakeOp::After(_) => true,
                            }
                    })
                })
                .map(|e| e.deadline_ns)
        };
        let earliest = min_ns(min_ns(self.unkeyed.first().copied(), keyed), self.view_deadline)?;
        let now_ns = self.now_ns(clock);
        Some(project_wall_deadline(earliest, now_ns, clock, self.virtual_offset_ns))
    }

    /// Counts how many unkeyed, keyed, and view wall-clock deadlines are due at logical `clock`.
    #[inline]
    pub(in crate::runtime) fn due_counts(&self, clock: f64) -> (usize, usize, bool) {
        if !self.has_any() {
            return (0, 0, false);
        }
        let now_ns = self.now_ns(clock);
        let unkeyed = self.unkeyed.partition_point(|&t| t <= now_ns);
        let keyed = self.keyed.partition_point(|e| e.deadline_ns <= now_ns);
        let view = self.view_deadline.is_some_and(|t| t <= now_ns);
        (unkeyed, keyed, view)
    }

    #[inline]
    pub(in crate::runtime) fn drain_due(&mut self, unkeyed: usize, keyed: usize, view: bool) -> bool {
        self.unkeyed.drain(..unkeyed);
        self.keyed.drain(..keyed);
        if view {
            self.view_deadline = None;
            true
        } else {
            false
        }
    }

    #[inline]
    pub(in crate::runtime) fn drain_due_at(&mut self, clock: f64) -> bool {
        let (u, k, v) = self.due_counts(clock);
        self.drain_due(u, k, v)
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn clear(&mut self) {
        self.unkeyed.clear();
        self.keyed.clear();
        self.view_deadline = None;
    }

    #[inline]
    pub(in crate::runtime) fn has_any(&self) -> bool {
        !self.unkeyed.is_empty() || !self.keyed.is_empty() || self.view_deadline.is_some()
    }
}

#[cfg(test)]
#[path = "wall_tests.rs"]
mod tests;
