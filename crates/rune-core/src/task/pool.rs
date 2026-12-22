//! Native task threads, shared: a task runs on a thread that's waiting for one, and a new thread
//! starts only when none is. Overflow workers beyond `keep` end [`LINGER`] after their last task.
//! Under the default policy ([`DEFAULT_KEEP`]), up to `keep` workers stay warm past [`LINGER`]
//! across bursts and then hibernate after [`KEEP_IDLE_EXIT`] of zero tasks so committed stack
//! pages and thread-local allocator scratch are returned to the OS; the next task lazily respawns
//! a worker. Calling `App::task_pool_keep_threads` sets an explicit floor (`0` retires every
//! worker after [`LINGER`]; `> 0` keeps up to `keep` workers alive indefinitely). Every retiring
//! worker runs [`super::on_idle`] on its way out when it ran work since its last tidy. Delayed
//! tasks ([`super::spawn_after`]) share a single lazy timer thread (`rune-timer`) that forwards
//! due jobs to the pool and exits [`LINGER`] after its last dispatch instead of parking a
//! pool worker thread inside `std::thread::sleep`.

use std::borrow::Cow;
use std::collections::{BinaryHeap, VecDeque};
use std::ops::Deref;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

#[path = "pool_timer.rs"]
mod timer;
#[cfg(test)]
use timer::{DelayedJob, TimerAction, next_timer_action};
use timer::{TimerState, TimerThread};

/// Default number of threads kept warm past [`LINGER`] across bursts before deep-idle hibernation.
const DEFAULT_KEEP: usize = 2;
/// How long any overflow worker (or idle timer thread) waits after its last job before exiting.
const LINGER: Duration = Duration::from_secs(10);
/// How long default-policy kept workers wait with zero tasks before hibernating back to zero
/// threads, returning committed stack pages and thread-local scratch to the OS.
const KEEP_IDLE_EXIT: Duration = Duration::from_secs(60);
/// Each thread's stack reservation: pure-Rust `rune-svg` is strictly iterative across SVG
/// nesting (512+ levels), so 2 MiB cuts per-worker stack address space 4× from 8 MiB while
/// keeping comfortable headroom for bounded curve-subdivision stroking and image/font decoding.
const STACK: usize = 2 * 1024 * 1024;

/// Compact owned task name: stores names up to 30 UTF-8 bytes inline with zero heap
/// allocation (covering `&'static str` and non-static `&'a str` equally), falling back to a
/// boxed slice for longer names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TaskName {
    Inline { len: u8, buf: [u8; 30] },
    Heap(Box<str>),
}

impl TaskName {
    pub(super) fn from_cow(name: Cow<'_, str>) -> Self {
        let bytes = name.as_bytes();
        if bytes.len() <= 30 {
            let mut buf = [0u8; 30];
            buf[..bytes.len()].copy_from_slice(bytes);
            Self::Inline {
                len: bytes.len() as u8,
                buf,
            }
        } else {
            match name {
                Cow::Owned(s) => Self::Heap(s.into_boxed_str()),
                Cow::Borrowed(s) => Self::Heap(s.into()),
            }
        }
    }

    #[inline]
    pub(super) fn as_str(&self) -> &str {
        match self {
            Self::Inline { len, buf } => {
                // Invariant: `buf[..*len]` was copied verbatim from a valid `&str`.
                std::str::from_utf8(&buf[..usize::from(*len)]).unwrap_or("")
            }
            Self::Heap(s) => s,
        }
    }
}

impl From<&str> for TaskName {
    fn from(s: &str) -> Self {
        Self::from_cow(Cow::Borrowed(s))
    }
}

impl From<String> for TaskName {
    fn from(s: String) -> Self {
        Self::from_cow(Cow::Owned(s))
    }
}

type Job = (TaskName, Box<dyn FnOnce() + Send>);

/// Idle-retention policy for the pool's baseline worker slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeepPolicy {
    /// Default policy: keep up to `keep` workers warm across bursts (past `linger`), then let
    /// them hibernate after `keep_idle_exit` of zero tasks.
    Default { keep: usize },
    /// Explicit caller floor (`App::task_pool_keep_threads`): keep up to `keep` workers alive
    /// indefinitely (passing `0` retires every worker after `linger`).
    Explicit { keep: usize },
}

impl KeepPolicy {
    const fn keep(self) -> usize {
        match self {
            Self::Default { keep } | Self::Explicit { keep } => keep,
        }
    }
}

/// Pure decision returned by [`next_worker_action`] for a worker thread with an empty queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerAction {
    /// Exit the worker thread (running any pending `on_idle` hook on the way out).
    Exit,
    /// Run the periodic `on_idle` hook, then re-lock and re-check the queue.
    Tidy,
    /// Wait on the pool condvar until woken or until the optional timeout elapses.
    Wait(Option<Duration>),
}

/// Two-tier idle exit deadline for a worker thread:
/// - Overflow workers (`threads > keep`) retire after `linger`.
/// - Default-policy kept workers (`threads <= keep`) hibernate after `keep_idle_exit`.
/// - Explicit caller-configured kept workers never arm an exit deadline.
fn worker_exit_due(
    threads: usize,
    keep_policy: KeepPolicy,
    last_active: crate::time::Instant,
    linger: Duration,
    keep_idle_exit: Option<Duration>,
) -> Option<crate::time::Instant> {
    if threads > keep_policy.keep() {
        last_active.checked_add(linger)
    } else {
        match keep_policy {
            KeepPolicy::Default { .. } => {
                keep_idle_exit.and_then(|dur| last_active.checked_add(dur))
            }
            KeepPolicy::Explicit { .. } => None,
        }
    }
}

fn next_worker_action(
    exit_due: Option<crate::time::Instant>,
    tidy_due: Option<crate::time::Instant>,
    now: crate::time::Instant,
) -> WorkerAction {
    if exit_due.is_some_and(|due| now >= due) {
        return WorkerAction::Exit;
    }
    if tidy_due.is_some_and(|due| now >= due) {
        return WorkerAction::Tidy;
    }
    let exit_wait = exit_due.map(|due| due.saturating_duration_since(now));
    let tidy_wait = tidy_due.map(|due| due.saturating_duration_since(now));
    let wait = match (exit_wait, tidy_wait) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    WorkerAction::Wait(wait)
}

struct QueuedJob {
    id: u64,
    job: Job,
}

struct State {
    jobs: VecDeque<QueuedJob>,
    /// Monotonic identifier assigned to each enqueued job so a failed cold spawn removes only its
    /// own entry if another caller pushed while `state` was unlocked.
    next_job_id: u64,
    /// Threads waiting for a task now.
    idle: usize,
    /// Live worker threads currently executing inside [`PoolHandle::worker`].
    threads: usize,
    /// Reserved worker slots between releasing `state` for thread creation and either entering
    /// [`PoolHandle::worker`] or rolling back on failure or unwind.
    spawning: usize,
    /// Callers whose cold spawn failed while `threads == 0 && spawning > 0`, waiting on `cond` to
    /// observe whether an in-flight sibling spawn starts a worker before rejecting their own job.
    spawn_waiters: usize,
    /// Retention policy for baseline worker slots.
    keep_policy: KeepPolicy,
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
    keep_idle_exit: Option<Duration>,
    tidy_idle: Duration,
    tidy_min_gap: Duration,
    tidy: TidyHook,
}

impl Pool {
    const fn new(
        keep_policy: KeepPolicy,
        linger: Duration,
        keep_idle_exit: Option<Duration>,
        tidy_idle: Duration,
        tidy_min_gap: Duration,
        tidy: TidyHook,
    ) -> Self {
        Self {
            state: Mutex::new(State {
                jobs: VecDeque::new(),
                next_job_id: 0,
                idle: 0,
                threads: 0,
                spawning: 0,
                spawn_waiters: 0,
                keep_policy,
            }),
            cond: Condvar::new(),
            timer: Mutex::new(TimerState {
                pending: BinaryHeap::new(),
                next_seq: 0,
                next_gen: 0,
                thread: TimerThread::Stopped,
            }),
            timer_cond: Condvar::new(),
            linger,
            keep_idle_exit,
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

    fn release_spawning(&self, s: &mut State) {
        s.spawning = s.spawning.saturating_sub(1);
        if s.threads == 0 && s.spawning == 0 && s.spawn_waiters > 0 {
            self.cond.notify_all();
        }
    }

    fn set_keep(&self, keep: usize) {
        let notify = {
            let mut s = self.lock();
            let next = KeepPolicy::Explicit { keep };
            if s.keep_policy == next {
                return;
            }
            s.keep_policy = next;
            s.idle > 0
        };
        if notify {
            self.cond.notify_all();
        }
    }

    fn keep(&self) -> usize {
        self.lock().keep_policy.keep()
    }

    #[cfg(test)]
    fn threads(&self) -> usize {
        let s = self.lock();
        s.threads + s.spawning
    }

    #[cfg(test)]
    fn counts(&self) -> (usize, usize, usize, usize) {
        let s = self.lock();
        (s.threads, s.spawning, s.jobs.len(), s.spawn_waiters)
    }

    #[cfg(test)]
    fn timer_running(&self) -> bool {
        matches!(self.lock_timer().thread, TimerThread::Running(_))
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

fn remove_job(jobs: &mut VecDeque<QueuedJob>, id: u64) -> Option<Job> {
    let idx = jobs.iter().rposition(|entry| entry.id == id)?;
    jobs.remove(idx).map(|entry| entry.job)
}

fn spawn_worker_thread_with(pool: PoolHandle, allow_replace: bool) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("rune-task".into())
        .stack_size(STACK)
        .spawn(move || pool.worker(allow_replace))
        .map(drop)
}

fn spawn_worker_thread(pool: PoolHandle) -> std::io::Result<()> {
    spawn_worker_thread_with(pool, true)
}

fn spawn_replacement_worker_thread(pool: PoolHandle) -> std::io::Result<()> {
    spawn_worker_thread_with(pool, false)
}

/// Releases a reserved `State::spawning` slot if thread creation fails or unwinds before handing
/// ownership to [`PoolHandle::worker`].
struct SpawnReservation<'a> {
    pool: &'a Pool,
    job_id: Option<u64>,
    armed: bool,
}

impl SpawnReservation<'_> {
    fn disarm(&mut self) {
        self.armed = false;
    }

    fn rollback(mut self, s: &mut State) {
        self.armed = false;
        self.pool.release_spawning(s);
    }
}

impl Drop for SpawnReservation<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let orphaned = {
            let mut s = self.pool.lock();
            self.pool.release_spawning(&mut s);
            if s.threads == 0 {
                self.job_id.and_then(|id| remove_job(&mut s.jobs, id))
            } else {
                None
            }
        };
        drop(orphaned);
    }
}

enum WorkerRegistration {
    /// Reserved in `State::spawning`, not yet moved into `State::threads`.
    /// `allow_replace` permits a single replacement attempt if startup unwinds with queued work
    /// and no live workers, preventing an infinite respawn loop on persistent startup panics.
    Spawning { allow_replace: bool },
    /// Active inside [`PoolHandle::worker`] and accounted for in `State::threads`.
    Running,
    /// Cleanly exited and already removed from `State::threads`.
    Exited,
}

/// Reconciles `spawning` or `threads` if a worker thread exits via an unexpected unwind (for
/// example, a startup panic or panicking `tidy` hook), spawning a replacement outside `state` if
/// queued jobs would otherwise be left with zero live workers.
struct WorkerGuard {
    pool: PoolHandle,
    registration: WorkerRegistration,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        let spawn_replacement = match self.registration {
            WorkerRegistration::Exited => return,
            WorkerRegistration::Spawning { allow_replace } => {
                let mut s = self.pool.lock();
                if allow_replace && !s.jobs.is_empty() && s.threads == 0 {
                    // Retain the reserved slot for one replacement worker without waking
                    // `spawn_waiters` prematurely while that replacement is still in flight.
                    s.spawning = s.spawning.max(1);
                    true
                } else {
                    self.pool.release_spawning(&mut s);
                    false
                }
            }
            WorkerRegistration::Running => {
                let mut s = self.pool.lock();
                s.threads = s.threads.saturating_sub(1);
                if !s.jobs.is_empty() && s.threads == 0 {
                    s.spawning += 1;
                    true
                } else {
                    false
                }
            }
        };
        if spawn_replacement {
            self.pool.spawn_reserved_detached();
        }
    }
}

impl PoolHandle {
    fn spawn_reserved_detached(&self) {
        self.spawn_reserved_detached_with(spawn_replacement_worker_thread);
    }

    fn spawn_reserved_detached_with(&self, spawn: impl FnOnce(PoolHandle) -> std::io::Result<()>) {
        let mut reservation = SpawnReservation {
            pool: self,
            job_id: None,
            armed: true,
        };
        if spawn(self.clone()).is_ok() {
            reservation.disarm();
        }
    }

    /// Queues `work` and returns ownership on failure outside `self.state` so the caller can retry
    /// or drop the user closure without holding a mutex.
    fn try_run(
        &self,
        name: TaskName,
        work: Box<dyn FnOnce() + Send>,
    ) -> Result<(), (std::io::Error, Job)> {
        self.try_run_with(name, work, spawn_worker_thread)
    }

    fn try_run_with(
        &self,
        name: TaskName,
        work: Box<dyn FnOnce() + Send>,
        spawn: impl FnOnce(PoolHandle) -> std::io::Result<()>,
    ) -> Result<(), (std::io::Error, Job)> {
        let (job_id, notify, spawn_handle) = {
            let mut s = self.lock();
            let job_id = s.next_job_id;
            s.next_job_id = s.next_job_id.wrapping_add(1);
            s.jobs.push_back(QueuedJob {
                id: job_id,
                job: (name, work),
            });
            let notify = s.idle > 0;
            // Skip spawning only when already-idle workers cover the queued depth. Never count
            // unconfirmed `spawning` slots as guaranteed capacity: if a live worker steals job A,
            // submits dependent job B, and blocks on B while A's spawn is still in flight,
            // skipping B's spawn would deadlock if A's spawn subsequently fails.
            let covered = s.idle >= s.jobs.len();
            let spawn_handle = if covered {
                None
            } else {
                let handle = self.clone();
                s.spawning += 1;
                Some(handle)
            };
            (job_id, notify, spawn_handle)
        };
        if notify {
            self.cond.notify_one();
        }
        let Some(handle) = spawn_handle else {
            return Ok(());
        };
        let mut reservation = SpawnReservation {
            pool: self,
            job_id: Some(job_id),
            armed: true,
        };
        match spawn(handle) {
            Ok(()) => {
                // Ownership of the reserved `spawning` slot transfers to `worker()`, avoiding a
                // second mutex acquisition on the caller's hot path.
                reservation.disarm();
                Ok(())
            }
            Err(error) => {
                let (notify_after, rejected) = {
                    let mut s = self.lock();
                    reservation.rollback(&mut s);
                    if s.threads == 0 && s.spawning > 0 {
                        s.spawn_waiters += 1;
                        while s.threads == 0 && s.spawning > 0 {
                            s = self.cond.wait(s).unwrap_or_else(|e| e.into_inner());
                        }
                        s.spawn_waiters -= 1;
                    }
                    // Another live worker takes it once free.
                    if s.threads > 0 {
                        (s.idle > 0 && !s.jobs.is_empty(), None)
                    } else {
                        (false, remove_job(&mut s.jobs, job_id))
                    }
                };
                if notify_after {
                    self.cond.notify_one();
                }
                match rejected {
                    Some(job) => Err((error, job)),
                    None => Ok(()),
                }
            }
        }
    }

    /// Queues `work`, and starts a thread for it when every thread is busy. Fails only when no
    /// thread is running and the system gives no new one.
    fn run(&self, name: TaskName, work: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        match self.try_run(name, work) {
            Ok(()) => Ok(()),
            Err((error, rejected)) => {
                drop(rejected);
                Err(error)
            }
        }
    }

    fn worker(self, allow_replace: bool) {
        self.worker_with_startup(allow_replace, || {});
    }

    fn worker_with_startup(self, allow_replace: bool, before_register: impl FnOnce()) {
        let mut guard = WorkerGuard {
            pool: self.clone(),
            registration: WorkerRegistration::Spawning { allow_replace },
        };
        // Overflow threads above `keep` retire `linger` after their last task. Default-policy
        // kept threads stay warm past `linger` across bursts and hibernate `keep_idle_exit` after
        // their last task; explicit `keep` floors wait without an exit timer. Spurious wakes and
        // keep toggles never reset `last_active`. Every worker arms a periodic tidy only after
        // work while a tidy hook is set (at most once per `tidy_min_gap`) and runs its tidy on
        // exit whenever it ran work since its last tidy.
        let mut tidy = super::Tidy::new();
        let mut last_active = crate::time::now();
        before_register();
        let mut s = self.lock();
        s.spawning = s.spawning.saturating_sub(1);
        s.threads += 1;
        guard.registration = WorkerRegistration::Running;
        if s.spawn_waiters > 0 {
            self.cond.notify_all();
        }
        loop {
            if let Some(entry) = s.jobs.pop_front() {
                drop(s);
                let (name, work) = entry.job;
                describe(name.as_str());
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
            let has_tidy = self.tidy.is_set();
            let exit_due = worker_exit_due(
                s.threads,
                s.keep_policy,
                last_active,
                self.linger,
                self.keep_idle_exit,
            );
            let tidy_due = tidy.due(has_tidy);

            match next_worker_action(exit_due, tidy_due, now) {
                WorkerAction::Exit => {
                    // Re-check queue emptiness under the pool mutex before exiting so a newly
                    // pushed task can never be stranded with zero workers.
                    if !s.jobs.is_empty() {
                        continue;
                    }
                    s.threads -= 1;
                    let retired_jobs = (s.threads == 0).then(|| std::mem::take(&mut s.jobs));
                    guard.registration = WorkerRegistration::Exited;
                    let run_tidy = tidy.take_on_exit(has_tidy);
                    drop(s);
                    drop(retired_jobs);
                    if run_tidy {
                        self.tidy.run();
                    }
                    return;
                }
                WorkerAction::Tidy => {
                    if tidy.take_due(now, has_tidy) {
                        drop(s);
                        self.tidy.run();
                        s = self.lock();
                    }
                    continue;
                }
                WorkerAction::Wait(wait) => {
                    s.idle += 1;
                    s = match wait {
                        Some(dur) => {
                            self.cond
                                .wait_timeout(s, dur)
                                .unwrap_or_else(|e| e.into_inner())
                                .0
                        }
                        None => self.cond.wait(s).unwrap_or_else(|e| e.into_inner()),
                    };
                    s.idle -= 1;
                }
            }
        }
    }
}

static POOL: Pool = Pool::new(
    KeepPolicy::Default { keep: DEFAULT_KEEP },
    LINGER,
    Some(KEEP_IDLE_EXIT),
    super::IDLE,
    super::IDLE_MIN_GAP,
    TidyHook::Global,
);

/// Queues `work`, and starts a thread for it when every thread is busy. Fails only when no
/// thread is running and the system gives no new one.
pub(super) fn run(name: TaskName, work: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    PoolHandle::Static(&POOL).run(name, work)
}

/// Schedules `work` onto the shared pool after `delay` using the single lazy timer thread.
pub(super) fn run_after(
    name: TaskName,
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
    use std::cell::RefCell;
    use rune_win32::Win32::System::Threading::{GetCurrentThread, SetThreadDescription};
    const PREFIX: &str = "rune-task: ";
    const MAX_RETAINED_CAP: usize = 512;
    thread_local! {
        static WIDE_NAME: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
    }
    WIDE_NAME.with(|cell| {
        let mut wide = cell.borrow_mut();
        crate::text::encode_wide_nul_into(&mut wide, &[PREFIX, name]);
        // SAFETY: the pseudo-handle names this thread; the string is NUL-terminated and outlives the call.
        unsafe { SetThreadDescription(GetCurrentThread(), wide.as_ptr()) };
        if wide.capacity() > MAX_RETAINED_CAP {
            wide.clear();
            wide.shrink_to(MAX_RETAINED_CAP);
        }
    });
}

#[cfg(not(target_os = "windows"))]
fn describe(_: &str) {}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pool_spawn_tests.rs"]
mod spawn_tests;
