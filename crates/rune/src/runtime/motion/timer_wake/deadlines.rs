//! Armed timer wakes on [`FrameState`]: unkeyed deadlines sorted by time, keyed ones sorted by
//! `(deadline, key)`, and the frame poll that spends whichever came due.
use super::*;

/// One armed keyed wake stored sorted by `(deadline, key)` inside [`FrameState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct KeyedWakeDeadline {
    pub(in crate::runtime) deadline: f64,
    pub(in crate::runtime) key: crate::WakeKey,
}

/// Prefix lengths of due unkeyed and keyed wakes captured before a frame's poll runs.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::runtime) struct DueWakes {
    unkeyed: usize,
    keyed: usize,
}

impl DueWakes {
    #[inline]
    pub(in crate::runtime) fn any(self) -> bool {
        self.unkeyed > 0 || self.keyed > 0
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

fn apply_keyed_wake(
    keyed: &mut Vec<KeyedWakeDeadline>,
    now: f64,
    wake: crate::el::KeyedWake,
    #[cfg(test)] mutations: &mut u64,
) {
    let target = match wake.op {
        crate::el::KeyedWakeOp::At(deadline) => Some(deadline),
        crate::el::KeyedWakeOp::After(delay) => {
            crate::el::normalize_wake_deadline(now + delay.as_secs_f64(), now)
        }
        crate::el::KeyedWakeOp::Cancel => None,
    };
    let Some(deadline) = target else {
        if let Some(pos) = keyed.iter().position(|entry| entry.key == wake.key) {
            keyed.remove(pos);
            #[cfg(test)]
            { *mutations += 1; }
        }
        return;
    };
    let order = |entry: &KeyedWakeDeadline, d: f64, k: crate::WakeKey| {
        entry.deadline.total_cmp(&d).then_with(|| entry.key.cmp(&k))
    };
    if let Some(pos) = keyed.iter().position(|entry| entry.key == wake.key) {
        if keyed[pos].deadline.to_bits() == deadline.to_bits() {
            return;
        }
        #[cfg(test)]
        { *mutations += 1; }
        let after_prev = pos == 0 || order(&keyed[pos - 1], deadline, wake.key).is_lt();
        let before_next = pos + 1 == keyed.len() || order(&keyed[pos + 1], deadline, wake.key).is_gt();
        if after_prev && before_next {
            keyed[pos].deadline = deadline;
            return;
        }
        keyed.remove(pos);
    } else {
        #[cfg(test)]
        { *mutations += 1; }
    }
    let index = keyed.partition_point(|entry| order(entry, deadline, wake.key).is_lt());
    keyed.insert(index, KeyedWakeDeadline { deadline, key: wake.key });
}

impl FrameState {
    #[inline]
    pub(in crate::runtime) fn schedule_wakes_from(&mut self, now: f64, wakes: impl IntoIterator<Item = std::time::Duration>) {
        for delay in wakes {
            insert_unkeyed_wake(&mut self.wake_deadlines, now + delay.as_secs_f64());
        }
    }

    #[inline]
    pub(in crate::runtime) fn schedule_keyed_wakes_from(&mut self, now: f64, wakes: impl IntoIterator<Item = crate::el::KeyedWake>) {
        for wake in wakes {
            apply_keyed_wake(
                &mut self.keyed_wakes,
                now,
                wake,
                #[cfg(test)]
                &mut self.keyed_wake_mutations,
            );
        }
    }

    /// Drains and applies both unkeyed and keyed wake requests queued on `self.pending`.
    #[inline]
    pub(in crate::runtime) fn schedule_pending_wakes_from(&mut self, now: f64) {
        for delay in self.pending.wakes.drain(..) {
            insert_unkeyed_wake(&mut self.wake_deadlines, now + delay.as_secs_f64());
        }
        if let Some(cold) = self.pending.cold.as_deref_mut() {
            for wake in cold.keyed_wakes.drain(..) {
                apply_keyed_wake(
                    &mut self.keyed_wakes,
                    now,
                    wake,
                    #[cfg(test)]
                    &mut self.keyed_wake_mutations,
                );
            }
        }
    }

    #[inline]
    pub(in crate::runtime) fn next_wake_deadline(&self) -> Option<f64> {
        min_deadline(
            self.wake_deadlines.first().copied(),
            self.keyed_wakes.first().map(|entry| entry.deadline),
        )
    }

    /// Earliest armed deadline excluding any keyed wake cancelled or pushed later in
    /// `self.pending`, so coarse headless steps do not sub-step at a superseded deadline.
    #[inline]
    pub(in crate::runtime) fn next_unshadowed_wake_deadline(&self, clock: f64) -> Option<f64> {
        let pending_keyed = self.pending.cold().map_or(&[][..], |cold| cold.keyed_wakes.as_slice());
        let keyed = if pending_keyed.is_empty() {
            self.keyed_wakes.first().map(|entry| entry.deadline)
        } else {
            self.keyed_wakes
                .iter()
                .find(|entry| {
                    !pending_keyed.iter().any(|pending| {
                        pending.key == entry.key
                            && match pending.op {
                                crate::el::KeyedWakeOp::Cancel => true,
                                crate::el::KeyedWakeOp::At(due) => due > entry.deadline,
                                crate::el::KeyedWakeOp::After(delay) => {
                                    crate::el::normalize_wake_deadline(clock + delay.as_secs_f64(), clock)
                                        .is_none_or(|due| due > entry.deadline)
                                }
                            }
                    })
                })
                .map(|entry| entry.deadline)
        };
        min_deadline(self.wake_deadlines.first().copied(), keyed)
    }

    #[inline]
    pub(in crate::runtime) fn begin_frame_poll(&mut self, clock: f64) -> (bool, DueWakes) {
        if matches!(self.timer_wake, TimerWake::FollowUp { .. }) {
            let polled = self.timer_wake.frame_polled(false);
            return (polled, DueWakes::default());
        }
        let polled = self.timer_wake.frame_polled(self.next_wake_deadline().is_some_and(|t| t <= clock));
        let due = DueWakes {
            unkeyed: self.wake_deadlines.partition_point(|t| *t <= clock),
            keyed: self.keyed_wakes.partition_point(|entry| entry.deadline <= clock),
        };
        (polled, due)
    }

    #[inline]
    pub(in crate::runtime) fn set_follow_up_poll(&mut self, at: f64) {
        self.timer_wake = self.timer_wake.step(TimerWakeEvent::FollowUp { at }).0;
    }

    #[inline]
    pub(in crate::runtime) fn drain_due_wakes(&mut self, due: DueWakes) {
        self.wake_deadlines.drain(..due.unkeyed);
        self.keyed_wakes.drain(..due.keyed);
    }

    #[inline]
    pub(in crate::runtime) fn drain_due_wakes_at(&mut self, clock: f64) {
        let unkeyed = self.wake_deadlines.partition_point(|t| *t <= clock);
        self.wake_deadlines.drain(..unkeyed);
        let keyed = self.keyed_wakes.partition_point(|entry| entry.deadline <= clock);
        self.keyed_wakes.drain(..keyed);
    }

    #[inline]
    pub(in crate::runtime) fn polled_at(&self, fallback: f64) -> f64 {
        self.timer_wake.polled_at().unwrap_or(fallback)
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn wake_deadlines(&self) -> &[f64] {
        &self.wake_deadlines
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn keyed_wakes(&self) -> &[KeyedWakeDeadline] {
        &self.keyed_wakes
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn keyed_wakes_capacity(&self) -> usize {
        self.keyed_wakes.capacity()
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn keyed_wake_mutations(&self) -> u64 {
        self.keyed_wake_mutations
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn clear_wake_deadlines(&mut self) {
        self.wake_deadlines.clear();
        self.keyed_wakes.clear();
    }
}
