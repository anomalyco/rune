//! The pool's single lazy `rune-timer` thread: delayed jobs wait in one heap and are forwarded
//! to the pool when due, so no pool worker parks inside `std::thread::sleep`.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::time::Duration;

use super::{Job, LINGER, PoolHandle, TaskName};

/// Retry delay when `rune-timer` fails to dispatch a due job because the OS refused to spawn the
/// first pool worker (`threads == 0`).
const TIMER_RETRY: Duration = Duration::from_millis(100);
/// Stack reservation for the single shared timer thread, which only pops due entries and enqueues
/// them onto the pool (never executes user closures).
const TIMER_STACK: usize = 512 * 1024;

pub(super) struct DelayedJob {
    pub(super) due: crate::time::Instant,
    pub(super) seq: u64,
    pub(super) job: Job,
}

impl PartialEq for DelayedJob {
    fn eq(&self, other: &Self) -> bool {
        self.due == other.due && self.seq == other.seq
    }
}

impl Eq for DelayedJob {}

impl PartialOrd for DelayedJob {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for DelayedJob {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reversed so `BinaryHeap` pops the earliest `due` (and lowest `seq` on ties) first.
        other.due.cmp(&self.due).then_with(|| other.seq.cmp(&self.seq))
    }
}

/// Lifecycle state of the pool's single lazy timer thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TimerThread {
    Stopped,
    Running,
}

/// Pure decision returned by [`next_timer_action`] for the timer thread loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TimerAction {
    Dispatch,
    Wait(Duration),
    Stop,
}

pub(super) fn next_timer_action(
    next_due: Option<crate::time::Instant>,
    now: crate::time::Instant,
    linger_due: Option<crate::time::Instant>,
) -> TimerAction {
    match next_due {
        Some(due) if now >= due => TimerAction::Dispatch,
        Some(due) => TimerAction::Wait(due.saturating_duration_since(now)),
        None => match linger_due {
            Some(due) if now >= due => TimerAction::Stop,
            Some(due) => TimerAction::Wait(due.saturating_duration_since(now)),
            None => TimerAction::Wait(LINGER),
        },
    }
}

pub(super) struct TimerState {
    pub(super) pending: BinaryHeap<DelayedJob>,
    pub(super) next_seq: u64,
    pub(super) thread: TimerThread,
}

/// Marks `TimerThread::Stopped` if `rune-timer` exits via an unexpected unwind, spawning a
/// replacement when pending delayed jobs remain.
struct TimerGuard {
    pool: PoolHandle,
    armed: bool,
}

impl Drop for TimerGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut t = self.pool.lock_timer();
        t.thread = TimerThread::Stopped;
        if !t.pending.is_empty() {
            let handle = self.pool.clone();
            if std::thread::Builder::new()
                .name("rune-timer".into())
                .stack_size(TIMER_STACK)
                .spawn(move || handle.timer_worker())
                .is_ok()
            {
                t.thread = TimerThread::Running;
            }
        }
    }
}

impl PoolHandle {
    /// Schedules `work` onto this pool after `delay` using one shared lazy timer thread instead
    /// of parking a full-stack worker thread inside `std::thread::sleep`.
    pub(super) fn run_after(
        &self,
        name: TaskName,
        delay: Duration,
        work: Box<dyn FnOnce() + Send>,
    ) -> std::io::Result<()> {
        if delay.is_zero() {
            return self.run(name, work);
        }
        let Some(due) = crate::time::now().checked_add(delay) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "timer delay overflows Instant",
            ));
        };
        let mut t = self.lock_timer();
        if t.thread == TimerThread::Stopped {
            // Spawn `rune-timer` before pushing so spawn failure drops `work` outside `self.timer`.
            let handle = self.clone();
            match std::thread::Builder::new()
                .name("rune-timer".into())
                .stack_size(TIMER_STACK)
                .spawn(move || handle.timer_worker())
            {
                Ok(_) => t.thread = TimerThread::Running,
                Err(error) => {
                    drop(t);
                    drop(work);
                    return Err(error);
                }
            }
        }
        let seq = t.next_seq;
        t.next_seq = t.next_seq.wrapping_add(1);
        let is_earliest = t.pending.peek().is_none_or(|top| due < top.due);
        t.pending.push(DelayedJob {
            due,
            seq,
            job: (name, work),
        });
        if is_earliest {
            self.timer_cond.notify_one();
        }
        Ok(())
    }

    fn timer_worker(self) {
        let mut guard = TimerGuard {
            pool: self.clone(),
            armed: true,
        };
        let mut t = self.lock_timer();
        let mut last_active = crate::time::now();
        loop {
            let now = crate::time::now();
            let linger_due = last_active.checked_add(self.linger);
            let next_due = t.pending.peek().map(|item| item.due);
            match next_timer_action(next_due, now, linger_due) {
                TimerAction::Dispatch => {
                    if let Some(item) = t.pending.pop() {
                        drop(t);
                        let (name, work) = item.job;
                        let retry = self.try_run(name, work).err();
                        let after = crate::time::now();
                        t = self.lock_timer();
                        if let Some((_, job)) = retry {
                            let due = after.checked_add(TIMER_RETRY).unwrap_or(after);
                            t.pending.push(DelayedJob {
                                due,
                                seq: item.seq,
                                job,
                            });
                        } else {
                            last_active = after;
                        }
                    }
                }
                TimerAction::Wait(dur) => {
                    t = self
                        .timer_cond
                        .wait_timeout(t, dur)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                TimerAction::Stop => {
                    t.pending.shrink_to_fit();
                    t.thread = TimerThread::Stopped;
                    guard.armed = false;
                    return;
                }
            }
        }
    }
}
