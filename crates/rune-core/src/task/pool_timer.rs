//! The pool's single lazy `rune-timer` thread: delayed jobs wait in one heap and are forwarded
//! to the pool when due, so no pool worker parks inside `std::thread::sleep`.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::time::Duration;

use super::{Job, LINGER, Pool, PoolHandle, TaskName};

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
    /// No timer thread is running or being spawned.
    Stopped,
    /// One caller (or unwind respawn) owns timer-thread creation and has released `self.timer`
    /// while invoking `std::thread::Builder::spawn` until it commits `Running` or rolls back to
    /// `Stopped`. Concurrent callers enqueue into `pending` without spawning a second thread, and
    /// the newly spawned worker stays parked instead of taking `TimerAction::Stop`.
    Spawning,
    /// The worker launched by the active `Spawning` owner unwound before the owner re-locked
    /// `self.timer` to commit `Running`. Keeps reservation ownership exclusive until the owner
    /// observes it, preventing a concurrent caller from racing into `Spawning` (ABA).
    SpawnExited,
    /// One live timer thread owns `pending` until it retires via `TimerAction::Stop` or unwinds
    /// through `TimerGuard`.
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

fn spawn_timer_thread_with(pool: PoolHandle, allow_replace: bool) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("rune-timer".into())
        .stack_size(TIMER_STACK)
        .spawn(move || pool.timer_worker(allow_replace))
        .map(drop)
}

fn push_delayed(t: &mut TimerState, due: crate::time::Instant, job: Job) {
    let seq = t.next_seq;
    t.next_seq = t.next_seq.wrapping_add(1);
    t.pending.push(DelayedJob { due, seq, job });
}

/// Releases the `TimerThread::Spawning` reservation if thread creation or a rejected job's `Drop`
/// unwinds before the spawner commits `Running` or rolls back to `Stopped`.
struct TimerSpawnGuard<'a> {
    pool: &'a Pool,
    armed: bool,
}

impl TimerSpawnGuard<'_> {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TimerSpawnGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let notify = {
            let mut t = self.pool.lock_timer();
            let release = matches!(t.thread, TimerThread::Spawning | TimerThread::SpawnExited);
            if release {
                t.thread = TimerThread::Stopped;
            }
            release
        };
        if notify {
            self.pool.timer_cond.notify_all();
        }
    }
}

/// Registration state of a single `rune-timer` thread tracked by `TimerGuard` across unwinds.
#[derive(Clone, Copy)]
enum TimerGuardState {
    /// Active inside `PoolHandle::timer_worker`. `allow_replace` permits one unlocked respawn if
    /// the thread unwinds while pending timers remain.
    Armed { allow_replace: bool },
    /// Cleanly exited after committing `TimerThread::Stopped` or aborting an orphaned startup.
    Disarmed,
}

/// Reconciles `TimerState::thread` if `rune-timer` exits via an unexpected unwind, spawning one
/// replacement outside `self.timer` when pending delayed jobs remain.
struct TimerGuard {
    pool: PoolHandle,
    state: TimerGuardState,
}

impl TimerGuard {
    fn drop_with(&mut self, spawn: impl FnMut(PoolHandle, bool) -> std::io::Result<()>) {
        let TimerGuardState::Armed { allow_replace } = self.state else {
            return;
        };
        self.state = TimerGuardState::Disarmed;
        let spawn_replacement = {
            let mut t = self.pool.lock_timer();
            match t.thread {
                TimerThread::Spawning => {
                    t.thread = TimerThread::SpawnExited;
                    false
                }
                TimerThread::Running => {
                    if allow_replace && !t.pending.is_empty() {
                        t.thread = TimerThread::Spawning;
                        true
                    } else {
                        t.thread = TimerThread::Stopped;
                        false
                    }
                }
                TimerThread::Stopped | TimerThread::SpawnExited => false,
            }
        };
        if spawn_replacement {
            let reservation = TimerSpawnGuard {
                pool: &self.pool,
                armed: true,
            };
            self.pool.spawn_reserved_handoff(reservation, spawn);
        }
    }
}

impl Drop for TimerGuard {
    fn drop(&mut self) {
        self.drop_with(spawn_timer_thread_with);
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
        self.run_after_with(name, delay, work, spawn_timer_thread_with)
    }

    fn run_after_with(
        &self,
        name: TaskName,
        delay: Duration,
        work: Box<dyn FnOnce() + Send>,
        mut spawn: impl FnMut(PoolHandle, bool) -> std::io::Result<()>,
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
        let handle = {
            let mut t = self.lock_timer();
            if t.thread != TimerThread::Stopped {
                let notify = t.thread == TimerThread::Running
                    && t.pending.peek().is_none_or(|top| due < top.due);
                push_delayed(&mut t, due, (name, work));
                drop(t);
                if notify {
                    self.timer_cond.notify_one();
                }
                return Ok(());
            }
            // Reserve creation and release `self.timer` before spawning so concurrent callers can
            // enqueue without waiting on OS thread creation, and spawn failure drops `work`
            // strictly outside `self.timer`.
            t.thread = TimerThread::Spawning;
            self.clone()
        };
        let mut reservation = TimerSpawnGuard {
            pool: self,
            armed: true,
        };
        match spawn(handle, true) {
            Ok(()) => {
                let Some(job) =
                    self.commit_spawned_job(&mut reservation, due, (name, work), true)
                else {
                    self.timer_cond.notify_one();
                    return Ok(());
                };
                // The newly spawned worker unwound before `Running` was committed; attempt one
                // bounded replacement outside `self.timer` with `allow_replace = false`.
                match spawn(self.clone(), false) {
                    Ok(()) => {
                        let Some(rejected) =
                            self.commit_spawned_job(&mut reservation, due, job, false)
                        else {
                            self.timer_cond.notify_one();
                            return Ok(());
                        };
                        drop(rejected);
                        Err(std::io::Error::other("rune-timer exited before starting"))
                    }
                    Err(error) => {
                        self.release_spawn_reservation(&mut reservation);
                        drop(job);
                        Err(error)
                    }
                }
            }
            Err(error) => {
                // Drop the rejected closure strictly outside `self.timer` so a re-entrant `Drop`
                // cannot deadlock this mutex; `reservation` stays armed in case `Drop` unwinds.
                drop(work);
                let needs_handoff = {
                    let mut t = self.lock_timer();
                    if t.pending.is_empty() {
                        t.thread = TimerThread::Stopped;
                        reservation.disarm();
                        false
                    } else {
                        // A concurrent (or re-entrant `Drop`) caller enqueued while `Spawning`;
                        // keep the reservation for one unlocked handoff spawn so it is not
                        // stranded by a transient spawn failure.
                        true
                    }
                };
                if needs_handoff {
                    self.spawn_reserved_handoff(reservation, spawn);
                }
                Err(error)
            }
        }
    }

    fn commit_spawned_job(
        &self,
        reservation: &mut TimerSpawnGuard<'_>,
        due: crate::time::Instant,
        job: Job,
        retry_on_exit: bool,
    ) -> Option<Job> {
        let mut t = self.lock_timer();
        if t.thread == TimerThread::Spawning {
            t.thread = TimerThread::Running;
            push_delayed(&mut t, due, job);
            reservation.disarm();
            return None;
        }
        // Only the active reservation holder leaves `Spawning` (aside from its worker setting
        // `SpawnExited` on startup unwind), so re-arming `Spawning` remains exclusive on retry.
        debug_assert_eq!(t.thread, TimerThread::SpawnExited);
        if retry_on_exit {
            t.thread = TimerThread::Spawning;
        } else {
            t.thread = TimerThread::Stopped;
            reservation.disarm();
        }
        Some(job)
    }

    fn release_spawn_reservation(&self, reservation: &mut TimerSpawnGuard<'_>) {
        let mut t = self.lock_timer();
        t.thread = TimerThread::Stopped;
        reservation.disarm();
    }

    fn spawn_reserved_handoff(
        &self,
        mut reservation: TimerSpawnGuard<'_>,
        mut spawn: impl FnMut(PoolHandle, bool) -> std::io::Result<()>,
    ) {
        let notify = match spawn(self.clone(), false) {
            Ok(()) => {
                let mut t = self.lock_timer();
                let started = t.thread == TimerThread::Spawning;
                t.thread = if started {
                    TimerThread::Running
                } else {
                    TimerThread::Stopped
                };
                reservation.disarm();
                started
            }
            Err(_) => {
                self.release_spawn_reservation(&mut reservation);
                false
            }
        };
        if notify {
            self.timer_cond.notify_one();
        }
    }

    fn timer_worker(self, allow_replace: bool) {
        self.timer_worker_with_startup(allow_replace, || {});
    }

    fn timer_worker_with_startup(self, allow_replace: bool, before_register: impl FnOnce()) {
        let mut guard = TimerGuard {
            pool: self.clone(),
            state: TimerGuardState::Armed { allow_replace },
        };
        before_register();
        let mut t = self.lock_timer();
        while t.thread == TimerThread::Spawning {
            t = self.timer_cond.wait(t).unwrap_or_else(|e| e.into_inner());
        }
        if t.thread != TimerThread::Running {
            guard.state = TimerGuardState::Disarmed;
            return;
        }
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
                            guard.state = TimerGuardState::Armed {
                                allow_replace: true,
                            };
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
                    let retired = std::mem::take(&mut t.pending);
                    t.thread = TimerThread::Stopped;
                    guard.state = TimerGuardState::Disarmed;
                    drop(t);
                    drop(retired);
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "pool_timer_tests.rs"]
mod tests;
