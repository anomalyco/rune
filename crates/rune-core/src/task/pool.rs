//! Native task threads, shared: a task runs on a thread that's waiting for one, and a new thread
//! starts only when none is. Up to `keep` threads (default [`DEFAULT_KEEP`], configurable via
//! `App::task_pool_keep_threads`) wait indefinitely; any other thread ends [`LINGER`] after its
//! last task, running [`super::on_idle`] on its way out when it ran work since its last tidy. So a
//! burst of tasks (a session opening its images, a plugin's jobs) reuses threads instead of making
//! and ending one each, while an app that wants idle threads and their allocator heaps gone
//! between bursts can set `keep` to zero. Delayed tasks ([`super::spawn_after`]) share a single
//! lazy timer thread (`rune-timer`) that forwards due jobs to the pool and exits [`LINGER`] after
//! its last dispatch instead of parking an `8 MiB`-stack worker thread inside `std::thread::sleep`.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};
use std::ops::Deref;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Default number of threads that wait for tasks for as long as the process lives.
const DEFAULT_KEEP: usize = 2;
/// How long any overflow worker (or idle timer thread) waits after its last job before exiting.
const LINGER: Duration = Duration::from_secs(10);
/// Retry delay when `rune-timer` fails to dispatch a due job because the OS refused to spawn the
/// first pool worker (`threads == 0`).
const TIMER_RETRY: Duration = Duration::from_millis(100);
/// Each thread's stack reservation: image decoding runs here, and an SVG at `rune-image`'s
/// 512-level nesting bound needs ~2.3 MiB in `usvg` + `resvg` on an LTO build. Address space
/// only; pages are committed as a thread touches them.
const STACK: usize = 8 * 1024 * 1024;
/// Stack reservation for the single shared timer thread, which only pops due entries and enqueues
/// them onto the pool (never executes user closures).
const TIMER_STACK: usize = 512 * 1024;

type Job = (String, Box<dyn FnOnce() + Send>);

struct DelayedJob {
    due: crate::time::Instant,
    seq: u64,
    job: Job,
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
enum TimerThread {
    Stopped,
    Running,
}

/// Pure decision returned by [`next_timer_action`] for the timer thread loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimerAction {
    Dispatch,
    Wait(Duration),
    Stop,
}

fn next_timer_action(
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

struct TimerState {
    pending: BinaryHeap<DelayedJob>,
    next_seq: u64,
    thread: TimerThread,
}

struct State {
    jobs: VecDeque<Job>,
    /// Threads waiting for a task now.
    idle: usize,
    threads: usize,
    /// Idle threads kept alive indefinitely.
    keep: usize,
}

enum TidyHook {
    Global,
    #[cfg(test)]
    Custom(Option<std::sync::Arc<dyn Fn() + Send + Sync>>),
}

impl TidyHook {
    fn is_set(&self) -> bool {
        match self {
            Self::Global => super::has_idle(),
            #[cfg(test)]
            Self::Custom(hook) => hook.is_some(),
        }
    }

    fn run(&self) {
        match self {
            Self::Global => super::idle(),
            #[cfg(test)]
            Self::Custom(Some(hook)) => hook(),
            #[cfg(test)]
            Self::Custom(None) => {}
        }
    }
}

struct Pool {
    state: Mutex<State>,
    cond: Condvar,
    timer: Mutex<TimerState>,
    timer_cond: Condvar,
    linger: Duration,
    tidy_idle: Duration,
    tidy_min_gap: Duration,
    tidy: TidyHook,
}

impl Pool {
    const fn new(
        keep: usize,
        linger: Duration,
        tidy_idle: Duration,
        tidy_min_gap: Duration,
        tidy: TidyHook,
    ) -> Self {
        Self {
            state: Mutex::new(State {
                jobs: VecDeque::new(),
                idle: 0,
                threads: 0,
                keep,
            }),
            cond: Condvar::new(),
            timer: Mutex::new(TimerState {
                pending: BinaryHeap::new(),
                next_seq: 0,
                thread: TimerThread::Stopped,
            }),
            timer_cond: Condvar::new(),
            linger,
            tidy_idle,
            tidy_min_gap,
            tidy,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_timer(&self) -> MutexGuard<'_, TimerState> {
        self.timer.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_keep(&self, keep: usize) {
        let mut s = self.lock();
        if s.keep == keep {
            return;
        }
        s.keep = keep;
        if s.idle > 0 {
            self.cond.notify_all();
        }
    }

    fn keep(&self) -> usize {
        self.lock().keep
    }

    #[cfg(test)]
    fn threads(&self) -> usize {
        self.lock().threads
    }

    #[cfg(test)]
    fn timer_running(&self) -> bool {
        self.lock_timer().thread == TimerThread::Running
    }

    #[cfg(test)]
    fn pending_timers(&self) -> usize {
        self.lock_timer().pending.len()
    }

    #[cfg(test)]
    fn wake_all(&self) {
        let _s = self.lock();
        self.cond.notify_all();
    }
}

#[derive(Clone)]
enum PoolHandle {
    Static(&'static Pool),
    #[cfg(test)]
    Owned(std::sync::Arc<Pool>),
}

impl Deref for PoolHandle {
    type Target = Pool;

    fn deref(&self) -> &Pool {
        match self {
            Self::Static(pool) => pool,
            #[cfg(test)]
            Self::Owned(pool) => pool,
        }
    }
}

/// Decrements `threads` if a worker thread exits via an unexpected unwind (for example, a panicking
/// `tidy` hook), spawning a replacement if queued jobs would otherwise be left with zero workers.
struct WorkerGuard {
    pool: PoolHandle,
    armed: bool,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut s = self.pool.lock();
        s.threads = s.threads.saturating_sub(1);
        if !s.jobs.is_empty() && s.threads == 0 {
            let handle = self.pool.clone();
            if std::thread::Builder::new()
                .name("rune-task".into())
                .stack_size(STACK)
                .spawn(move || handle.worker())
                .is_ok()
            {
                s.threads += 1;
            }
        }
    }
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
    /// Queues `work` and returns ownership on failure outside `self.state` so the caller can retry
    /// or drop the user closure without holding a mutex.
    fn try_run(
        &self,
        name: String,
        work: Box<dyn FnOnce() + Send>,
    ) -> Result<(), (std::io::Error, Job)> {
        let mut s = self.lock();
        s.jobs.push_back((name, work));
        self.cond.notify_one();
        if s.idle >= s.jobs.len() {
            return Ok(());
        }
        let handle = self.clone();
        match std::thread::Builder::new()
            .name("rune-task".into())
            .stack_size(STACK)
            .spawn(move || handle.worker())
        {
            Ok(_) => {
                s.threads += 1;
                Ok(())
            }
            // Another thread takes it once it's free.
            Err(_) if s.threads > 0 => Ok(()),
            Err(error) => {
                let rejected = s.jobs.pop_back();
                drop(s);
                match rejected {
                    Some(job) => Err((error, job)),
                    None => Ok(()),
                }
            }
        }
    }

    /// Queues `work`, and starts a thread for it when every thread is busy. Fails only when no
    /// thread is running and the system gives no new one.
    fn run(&self, name: String, work: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        match self.try_run(name, work) {
            Ok(()) => Ok(()),
            Err((error, rejected)) => {
                drop(rejected);
                Err(error)
            }
        }
    }

    /// Schedules `work` onto this pool after `delay` using one shared lazy timer thread instead
    /// of parking a full-stack worker thread inside `std::thread::sleep`.
    fn run_after(
        &self,
        name: String,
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

    fn worker(self) {
        let mut guard = WorkerGuard {
            pool: self.clone(),
            armed: true,
        };
        let mut s = self.lock();
        // Kept threads arm a tidy only after work while a tidy hook is set, at most once per
        // `tidy_min_gap`, and otherwise wait with no timer. Any thread above `keep` retires
        // `linger` after its last task (never reset by spurious wakes, stolen notifies, or keep
        // changes) and runs its tidy on the way out whenever it ran work since its last tidy.
        let mut tidy = super::Tidy::new();
        let mut last_active = crate::time::now();
        loop {
            if let Some((name, work)) = s.jobs.pop_front() {
                drop(s);
                describe(&name);
                // A task that panics ends itself, not the thread (the panic hook has reported it).
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).ok();
                describe("idle");
                let now = crate::time::now();
                last_active = now;
                tidy = tidy.on_work_with(now, self.tidy_idle, self.tidy_min_gap);
                s = self.lock();
                continue;
            }

            let now = crate::time::now();
            let linger_due = last_active.checked_add(self.linger);
            let has_tidy = self.tidy.is_set();

            if s.threads > s.keep && linger_due.is_some_and(|due| now >= due) {
                s.threads -= 1;
                guard.armed = false;
                let run_tidy = tidy.take_on_exit(has_tidy);
                drop(s);
                if run_tidy {
                    self.tidy.run();
                }
                return;
            }

            if tidy.take_due(now, has_tidy) {
                drop(s);
                self.tidy.run();
                s = self.lock();
                continue;
            }

            let linger_wait = (s.threads > s.keep)
                .then(|| linger_due.map(|due| due.saturating_duration_since(now)))
                .flatten();
            let tidy_wait = tidy.wait(now, has_tidy);
            let wait = match (linger_wait, tidy_wait) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };

            s.idle += 1;
            s = match wait {
                Some(dur) => self.cond.wait_timeout(s, dur).unwrap_or_else(|e| e.into_inner()).0,
                None => self.cond.wait(s).unwrap_or_else(|e| e.into_inner()),
            };
            s.idle -= 1;
        }
    }
}

static POOL: Pool = Pool::new(
    DEFAULT_KEEP,
    LINGER,
    super::IDLE,
    super::IDLE_MIN_GAP,
    TidyHook::Global,
);

/// Queues `work`, and starts a thread for it when every thread is busy. Fails only when no
/// thread is running and the system gives no new one.
pub(super) fn run(name: String, work: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    PoolHandle::Static(&POOL).run(name, work)
}

/// Schedules `work` onto the shared pool after `delay` using the single lazy timer thread.
pub(super) fn run_after(
    name: String,
    delay: Duration,
    work: Box<dyn FnOnce() + Send>,
) -> std::io::Result<()> {
    PoolHandle::Static(&POOL).run_after(name, delay, work)
}

/// Sets how many idle threads the shared pool keeps alive indefinitely.
pub(super) fn set_keep(keep: usize) {
    POOL.set_keep(keep);
}

/// Current keep count of the shared pool.
pub(super) fn keep() -> usize {
    POOL.keep()
}

/// Names the thread after its task, where a profiler or debugger reads it (Windows' thread
/// description): `rune-task: <name>`.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn describe(name: &str) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadDescription};
    let wide: Vec<u16> = format!("rune-task: {name}").encode_utf16().chain([0]).collect();
    // SAFETY: the pseudo-handle names this thread; the string is NUL-terminated and outlives the call.
    unsafe { SetThreadDescription(GetCurrentThread(), wide.as_ptr()) };
}

#[cfg(not(target_os = "windows"))]
fn describe(_: &str) {}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;
