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
///
/// Active reservations carry a monotonic `u64` generation from `TimerState::next_gen` so a
/// late-waking or unwinding worker from an aborted spawn cannot match or clobber a newer
/// reservation (ABA).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TimerThread {
    /// No timer thread is running or being spawned.
    Stopped,
    /// Reservation `id` owns timer-thread creation and has released `self.timer` while invoking
    /// `std::thread::Builder::spawn`. Concurrent callers wait on `timer_cond` (unlocked), and the
    /// worker for `id` stays parked until `id` transitions to `Running(id)` or is aborted.
    Spawning(u64),
    /// The worker launched for reservation `id` unwound before its owner committed `Running(id)`.
    /// Keeps reservation ownership exclusive until that owner observes it.
    SpawnExited(u64),
    /// One live timer thread for reservation `id` owns `pending` until it retires via
    /// `TimerAction::Stop` or unwinds through `TimerGuard`.
    Running(u64),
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
    pub(super) next_gen: u64,
    pub(super) thread: TimerThread,
}

fn alloc_gen(t: &mut TimerState) -> u64 {
    let id = t.next_gen;
    t.next_gen = t.next_gen.wrapping_add(1);
    id
}

fn spawn_timer_thread_with(
    pool: PoolHandle,
    id: u64,
    allow_replace: bool,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("rune-timer".into())
        .stack_size(TIMER_STACK)
        .spawn(move || pool.timer_worker(id, allow_replace))
        .map(drop)
}

fn push_delayed(t: &mut TimerState, due: crate::time::Instant, job: Job) {
    let seq = t.next_seq;
    t.next_seq = t.next_seq.wrapping_add(1);
    t.pending.push(DelayedJob { due, seq, job });
}

fn release_spawn_reservation(pool: &Pool, reservation: &mut TimerSpawnGuard<'_>) {
    let notify = {
        let mut t = pool.lock_timer();
        let release = t.thread == TimerThread::Spawning(reservation.id)
            || t.thread == TimerThread::SpawnExited(reservation.id);
        if release {
            t.thread = TimerThread::Stopped;
        }
        reservation.disarm();
        release
    };
    if notify {
        pool.timer_cond.notify_all();
    }
}

/// Releases the `TimerThread::Spawning(id)` reservation if thread creation unwinds before the
/// spawner commits `Running(id)` or rolls back to `Stopped`.
struct TimerSpawnGuard<'a> {
    pool: &'a Pool,
    id: u64,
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
        let pool = self.pool;
        release_spawn_reservation(pool, self);
    }
}

enum CommitResult {
    Committed,
    Retry { job: Job, next_id: u64 },
    Aborted(Job),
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
    id: u64,
    state: TimerGuardState,
}

impl TimerGuard {
    fn drop_with(&mut self, mut spawn: impl FnMut(PoolHandle, u64, bool) -> std::io::Result<()>) {
        let TimerGuardState::Armed { allow_replace } = self.state else {
            return;
        };
        self.state = TimerGuardState::Disarmed;
        let replacement_id = {
            let mut t = self.pool.lock_timer();
            match t.thread {
                TimerThread::Spawning(cur) if cur == self.id => {
                    t.thread = TimerThread::SpawnExited(self.id);
                    None
                }
                TimerThread::Running(cur) if cur == self.id => {
                    if allow_replace && !t.pending.is_empty() {
                        let next_id = alloc_gen(&mut t);
                        t.thread = TimerThread::Spawning(next_id);
                        Some(next_id)
                    } else {
                        t.thread = TimerThread::Stopped;
                        None
                    }
                }
                _ => None,
            }
        };
        let Some(next_id) = replacement_id else {
            return;
        };
        let mut reservation = TimerSpawnGuard {
            pool: &self.pool,
            id: next_id,
            armed: true,
        };
        match spawn(self.pool.clone(), next_id, false) {
            Ok(()) => {
                let notify = {
                    let mut t = self.pool.lock_timer();
                    reservation.disarm();
                    match t.thread {
                        TimerThread::Spawning(cur) if cur == next_id => {
                            t.thread = TimerThread::Running(next_id);
                            true
                        }
                        TimerThread::SpawnExited(cur) if cur == next_id => {
                            t.thread = TimerThread::Stopped;
                            true
                        }
                        _ => false,
                    }
                };
                if notify {
                    self.pool.timer_cond.notify_all();
                }
            }
            Err(_) => release_spawn_reservation(&self.pool, &mut reservation),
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
        mut spawn: impl FnMut(PoolHandle, u64, bool) -> std::io::Result<()>,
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
        let (handle, id) = {
            let mut t = self.lock_timer();
            loop {
                match t.thread {
                    TimerThread::Running(_) => {
                        let notify = t.pending.peek().is_none_or(|top| due < top.due);
                        push_delayed(&mut t, due, (name, work));
                        drop(t);
                        if notify {
                            self.timer_cond.notify_one();
                        }
                        return Ok(());
                    }
                    TimerThread::Stopped => {
                        let id = alloc_gen(&mut t);
                        t.thread = TimerThread::Spawning(id);
                        break (self.clone(), id);
                    }
                    TimerThread::Spawning(_) | TimerThread::SpawnExited(_) => {
                        // Release `self.timer` while another thread is creating `rune-timer`, and
                        // accept this job only once a live `Running(id)` worker is committed so a
                        // failed spawn never strands an accepted timer in `pending`.
                        t = self.timer_cond.wait(t).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        };
        let mut reservation = TimerSpawnGuard {
            pool: self,
            id,
            armed: true,
        };
        match spawn(handle, id, true) {
            Ok(()) => match self.commit_spawned_job(&mut reservation, due, (name, work), true) {
                CommitResult::Committed => {
                    self.timer_cond.notify_all();
                    Ok(())
                }
                CommitResult::Retry { job, next_id } => {
                    // Move `reservation` into a local declared after `job` so LIFO unwind drops
                    // `retry_guard` (releasing `Spawning(next_id) -> Stopped` and notifying
                    // waiters) strictly before `job` if the replacement `spawn` panics.
                    let job = job;
                    let mut retry_guard = reservation;
                    match spawn(self.clone(), next_id, false) {
                        Ok(()) => match self.commit_spawned_job(&mut retry_guard, due, job, false) {
                            CommitResult::Committed => {
                                self.timer_cond.notify_all();
                                Ok(())
                            }
                            CommitResult::Aborted(rejected)
                            | CommitResult::Retry { job: rejected, .. } => {
                                self.timer_cond.notify_all();
                                drop(rejected);
                                Err(std::io::Error::other("rune-timer exited before starting"))
                            }
                        },
                        Err(error) => {
                            release_spawn_reservation(self, &mut retry_guard);
                            drop(job);
                            Err(error)
                        }
                    }
                }
                CommitResult::Aborted(rejected) => {
                    self.timer_cond.notify_all();
                    drop(rejected);
                    Err(std::io::Error::other("rune-timer exited before starting"))
                }
            },
            Err(error) => {
                // Release `Spawning(id) -> Stopped` and wake waiters before dropping `work`
                // outside `self.timer`, so a re-entrant `run_after` in `Drop` observes `Stopped`
                // instead of deadlocking while waiting on its own `Spawning(id)` reservation.
                release_spawn_reservation(self, &mut reservation);
                drop(work);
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
    ) -> CommitResult {
        let mut t = self.lock_timer();
        if t.thread == TimerThread::Spawning(reservation.id) {
            t.thread = TimerThread::Running(reservation.id);
            push_delayed(&mut t, due, job);
            reservation.disarm();
            return CommitResult::Committed;
        }
        debug_assert_eq!(t.thread, TimerThread::SpawnExited(reservation.id));
        if retry_on_exit && t.thread == TimerThread::SpawnExited(reservation.id) {
            let next_id = alloc_gen(&mut t);
            t.thread = TimerThread::Spawning(next_id);
            reservation.id = next_id;
            return CommitResult::Retry { job, next_id };
        }
        if t.thread == TimerThread::SpawnExited(reservation.id) {
            t.thread = TimerThread::Stopped;
        }
        reservation.disarm();
        CommitResult::Aborted(job)
    }

    fn timer_worker(self, id: u64, allow_replace: bool) {
        self.timer_worker_with_startup(id, allow_replace, || {});
    }

    fn timer_worker_with_startup(
        self,
        id: u64,
        allow_replace: bool,
        before_register: impl FnOnce(),
    ) {
        let mut guard = TimerGuard {
            pool: self.clone(),
            id,
            state: TimerGuardState::Armed { allow_replace },
        };
        before_register();
        let mut t = self.lock_timer();
        while t.thread == TimerThread::Spawning(id) {
            t = self.timer_cond.wait(t).unwrap_or_else(|e| e.into_inner());
        }
        if t.thread != TimerThread::Running(id) {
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
