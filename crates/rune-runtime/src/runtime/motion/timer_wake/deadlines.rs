//! Armed timer wakes on [`FrameState`]: unkeyed deadlines sorted by time, keyed ones sorted by
//! `(deadline, key)`, wall-clock deadlines stored in [`WallWakeState`], and the frame poll that
//! spends whichever came due.
use super::*;

/// One armed keyed wake stored sorted by `(deadline, key)` inside [`FrameState`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct KeyedWakeDeadline {
    #[doc(hidden)] pub deadline: f64,
    #[doc(hidden)] pub key: crate::WakeKey,
}

/// Prefix lengths of due monotonic and wall-clock wakes captured before a frame's poll runs.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct DueWakes {
    unkeyed: usize,
    keyed: usize,
    wall_unkeyed: usize,
    wall_keyed: usize,
    wall_view: bool,
}

impl DueWakes {
    #[inline]
    #[doc(hidden)] pub fn any(self) -> bool {
        self.unkeyed > 0
            || self.keyed > 0
            || self.wall_unkeyed > 0
            || self.wall_keyed > 0
            || self.wall_view
    }
}

#[inline]
fn min_deadline(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a.total_cmp(&b).is_le() { a } else { b }),
        (a, b) => a.or(b),
    }
}

#[inline]
fn insert_unkeyed_wake(deadlines: &mut Vec<f64>, deadline: f64) {
    if let Err(index) = deadlines.binary_search_by(|t| t.total_cmp(&deadline)) {
        deadlines.insert(index, deadline);
    }
}

fn remove_monotonic_key(keyed: &mut Vec<KeyedWakeDeadline>, key: crate::WakeKey) -> bool {
    if let Some(pos) = keyed.iter().position(|entry| entry.key == key) {
        keyed.remove(pos);
        true
    } else {
        false
    }
}

fn apply_keyed_wake(
    keyed: &mut Vec<KeyedWakeDeadline>,
    wall: &mut WallWakeState,
    now: f64,
    wake: crate::el::KeyedWake,
    #[cfg(any(test, feature = "test-helpers"))] mutations: &mut u64,
) {
    if let crate::el::KeyedWakeOp::AtWall(deadline_ns) = wake.op {
        let removed_mono = remove_monotonic_key(keyed, wake.key);
        #[cfg(any(test, feature = "test-helpers"))]
        if removed_mono {
            *mutations += 1;
        }
        _ = removed_mono;
        wall.set_keyed(
            wake.key,
            deadline_ns,
            #[cfg(any(test, feature = "test-helpers"))]
            mutations,
        );
        return;
    }

    let target = match wake.op {
        crate::el::KeyedWakeOp::At(deadline) => Some(deadline),
        crate::el::KeyedWakeOp::After(delay) => {
            crate::el::normalize_wake_deadline(now + delay.as_secs_f64(), now)
        }
        crate::el::KeyedWakeOp::AtWall(_) => unreachable!(),
        crate::el::KeyedWakeOp::Cancel => None,
    };

    let removed_wall = wall.remove_key(wake.key);
    let Some(deadline) = target else {
        let removed_mono = remove_monotonic_key(keyed, wake.key);
        #[cfg(any(test, feature = "test-helpers"))]
        if removed_wall || removed_mono {
            *mutations += 1;
        }
        _ = (removed_wall, removed_mono);
        return;
    };
    #[cfg(any(test, feature = "test-helpers"))]
    if removed_wall {
        *mutations += 1;
    }
    _ = removed_wall;

    let order = |entry: &KeyedWakeDeadline, d: f64, k: crate::WakeKey| {
        entry.deadline.total_cmp(&d).then_with(|| entry.key.cmp(&k))
    };
    if let Some(pos) = keyed.iter().position(|entry| entry.key == wake.key) {
        if keyed[pos].deadline.to_bits() == deadline.to_bits() {
            return;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        {
            *mutations += 1;
        }
        let after_prev = pos == 0 || order(&keyed[pos - 1], deadline, wake.key).is_lt();
        let before_next =
            pos + 1 == keyed.len() || order(&keyed[pos + 1], deadline, wake.key).is_gt();
        if after_prev && before_next {
            keyed[pos].deadline = deadline;
            return;
        }
        keyed.remove(pos);
    } else {
        #[cfg(any(test, feature = "test-helpers"))]
        {
            *mutations += 1;
        }
    }
    let index = keyed.partition_point(|entry| order(entry, deadline, wake.key).is_lt());
    keyed.insert(index, KeyedWakeDeadline { deadline, key: wake.key });
}

impl FrameState {
    #[inline]
    #[doc(hidden)] pub fn wall_now_ns(&self, clock: f64) -> i128 {
        self.wall_wakes.now_ns(clock)
    }

    #[inline]
    #[doc(hidden)] pub fn wall_now(&self, clock: f64) -> crate::time::SystemTime {
        self.wall_wakes.now(clock)
    }

    #[inline]
    #[doc(hidden)] pub fn virtual_wall_now(&self, clock: f64) -> Option<crate::time::SystemTime> {
        self.wall_wakes.virtual_now(clock)
    }

    #[inline]
    #[doc(hidden)] pub fn set_virtual_wall_time(
        &mut self,
        at: crate::time::SystemTime,
        clock: f64,
    ) {
        self.wall_wakes.set_virtual_time(at, clock);
    }

    #[inline]
    #[doc(hidden)] pub fn advance_virtual_wall_time(
        &mut self,
        by: std::time::Duration,
        clock: f64,
    ) {
        self.wall_wakes.advance_virtual_time(by, clock);
    }

    #[inline]
    #[doc(hidden)] pub fn set_view_wall_wake(&mut self, deadline_ns: Option<i128>) {
        self.wall_wakes.set_view_deadline(deadline_ns);
    }

    #[inline]
    #[doc(hidden)] pub fn schedule_wakes_from(
        &mut self,
        now: f64,
        wakes: impl IntoIterator<Item = std::time::Duration>,
    ) {
        for delay in wakes {
            insert_unkeyed_wake(&mut self.wake_deadlines, now + delay.as_secs_f64());
        }
    }

    #[inline]
    #[doc(hidden)] pub fn schedule_wall_wakes(
        &mut self,
        wakes: impl IntoIterator<Item = i128>,
    ) {
        for deadline_ns in wakes {
            self.wall_wakes.insert_unkeyed(deadline_ns);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn schedule_keyed_wakes_from(
        &mut self,
        now: f64,
        wakes: impl IntoIterator<Item = crate::el::KeyedWake>,
    ) {
        for wake in wakes {
            apply_keyed_wake(
                &mut self.keyed_wakes,
                &mut self.wall_wakes,
                now,
                wake,
                #[cfg(any(test, feature = "test-helpers"))]
                &mut self.keyed_wake_mutations,
            );
        }
    }

    /// Drains and applies monotonic, wall-clock, and keyed wake requests queued on `self.pending`.
    #[inline]
    #[doc(hidden)] pub fn schedule_pending_wakes_from(&mut self, now: f64) {
        for delay in self.pending.wakes.drain(..) {
            insert_unkeyed_wake(&mut self.wake_deadlines, now + delay.as_secs_f64());
        }
        if let Some(cold) = self.pending.cold.as_deref_mut() {
            for deadline_ns in cold.wall_wakes.drain(..) {
                self.wall_wakes.insert_unkeyed(deadline_ns);
            }
            for wake in cold.keyed_wakes.drain(..) {
                apply_keyed_wake(
                    &mut self.keyed_wakes,
                    &mut self.wall_wakes,
                    now,
                    wake,
                    #[cfg(any(test, feature = "test-helpers"))]
                    &mut self.keyed_wake_mutations,
                );
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn next_wake_deadline(&self, clock: f64) -> Option<f64> {
        let monotonic = min_deadline(
            self.wake_deadlines.first().copied(),
            self.keyed_wakes.first().map(|entry| entry.deadline),
        );
        min_deadline(monotonic, self.wall_wakes.next_logical_deadline(clock))
    }

    /// Earliest armed deadline excluding any keyed wake cancelled or pushed later in
    /// `self.pending`, so coarse headless steps do not sub-step at a superseded deadline.
    #[inline]
    #[doc(hidden)] pub fn next_unshadowed_wake_deadline(&self, clock: f64) -> Option<f64> {
        let pending_keyed = self
            .pending
            .cold()
            .map_or(&[][..], |cold| cold.keyed_wakes.as_slice());
        let keyed = if pending_keyed.is_empty() {
            self.keyed_wakes.first().map(|entry| entry.deadline)
        } else {
            self.keyed_wakes
                .iter()
                .find(|entry| {
                    !pending_keyed.iter().any(|pending| {
                        pending.key == entry.key
                            && match pending.op {
                                crate::el::KeyedWakeOp::Cancel
                                | crate::el::KeyedWakeOp::AtWall(_) => true,
                                crate::el::KeyedWakeOp::At(due) => due > entry.deadline,
                                crate::el::KeyedWakeOp::After(delay) => {
                                    crate::el::normalize_wake_deadline(
                                        clock + delay.as_secs_f64(),
                                        clock,
                                    )
                                    .is_none_or(|due| due > entry.deadline)
                                }
                            }
                    })
                })
                .map(|entry| entry.deadline)
        };
        let monotonic = min_deadline(self.wake_deadlines.first().copied(), keyed);
        let wall = self
            .wall_wakes
            .next_unshadowed_logical_deadline(clock, pending_keyed);
        min_deadline(monotonic, wall)
    }

    #[inline]
    #[doc(hidden)] pub fn begin_frame_poll(&mut self, clock: f64) -> (bool, DueWakes) {
        if matches!(self.timer_wake, TimerWake::FollowUp { .. }) {
            let polled = self.timer_wake.frame_polled(false);
            return (polled, DueWakes::default());
        }
        let polled = self
            .timer_wake
            .frame_polled(self.next_wake_deadline(clock).is_some_and(|t| t <= clock));
        let (wall_unkeyed, wall_keyed, wall_view) = self.wall_wakes.due_counts(clock);
        let due = DueWakes {
            unkeyed: self.wake_deadlines.partition_point(|t| *t <= clock),
            keyed: self.keyed_wakes.partition_point(|entry| entry.deadline <= clock),
            wall_unkeyed,
            wall_keyed,
            wall_view,
        };
        (polled, due)
    }

    /// Transitions `timer_wake` to `Idle` for a standalone poll so [`Self::polled_at`] tracks the
    /// poll's new clock rather than an earlier `Taken` frame.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn begin_poll_alone(&mut self) {
        self.timer_wake = self.timer_wake.step(TimerWakeEvent::PollAlone).0;
    }

    #[inline]
    #[doc(hidden)] pub fn set_follow_up_poll(&mut self, at: f64) {
        self.timer_wake = self.timer_wake.step(TimerWakeEvent::FollowUp { at }).0;
    }

    /// Drains all wakes captured in `due`; returns `true` if the view's own wall-clock wake
    /// (`Cx::wake_at_wall_time`) came due and requires a view rebuild.
    #[inline]
    #[doc(hidden)] pub fn drain_due_wakes(&mut self, due: DueWakes) -> bool {
        self.wake_deadlines.drain(..due.unkeyed);
        self.keyed_wakes.drain(..due.keyed);
        self.wall_wakes
            .drain_due(due.wall_unkeyed, due.wall_keyed, due.wall_view)
    }

    /// Drains all monotonic and wall-clock wakes due at `clock`; returns `true` if the view's own
    /// wall-clock wake (`Cx::wake_at_wall_time`) came due.
    #[inline]
    #[doc(hidden)] pub fn drain_due_wakes_at(&mut self, clock: f64) -> bool {
        let unkeyed = self.wake_deadlines.partition_point(|t| *t <= clock);
        self.wake_deadlines.drain(..unkeyed);
        let keyed = self.keyed_wakes.partition_point(|entry| entry.deadline <= clock);
        self.keyed_wakes.drain(..keyed);
        self.wall_wakes.drain_due_at(clock)
    }

    #[inline]
    #[doc(hidden)] pub fn polled_at(&self, fallback: f64) -> f64 {
        self.timer_wake.polled_at().unwrap_or(fallback)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn wake_deadlines(&self) -> &[f64] {
        &self.wake_deadlines
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn keyed_wakes(&self) -> &[KeyedWakeDeadline] {
        &self.keyed_wakes
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn keyed_wakes_capacity(&self) -> usize {
        self.keyed_wakes.capacity()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn keyed_wake_mutations(&self) -> u64 {
        self.keyed_wake_mutations
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn has_wall_wakes(&self) -> bool {
        self.wall_wakes.has_any()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn clear_wake_deadlines(&mut self) {
        self.wake_deadlines.clear();
        self.keyed_wakes.clear();
        self.wall_wakes.clear();
    }
}