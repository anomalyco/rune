//! Native task threads, shared: a task runs on a thread that's waiting for one, and a new thread
//! starts only when none is. Up to `keep` threads (default [`DEFAULT_KEEP`], configurable via
//! `App::task_pool_keep_threads`) wait indefinitely; any other thread ends [`LINGER`] after its
//! last task, running [`super::on_idle`] on its way out when it ran work since its last tidy. So a
//! burst of tasks (a session opening its images, a plugin's jobs) reuses threads instead of making
//! and ending one each, while an app that wants idle threads and their allocator heaps gone
//! between bursts can set `keep` to zero.

use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Default number of threads that wait for tasks for as long as the process lives.
const DEFAULT_KEEP: usize = 2;
/// How long any other thread waits after its last task before it ends.
const LINGER: Duration = Duration::from_secs(10);
/// Each thread's stack reservation: image decoding runs here, and an SVG at `rune-image`'s
/// 512-level nesting bound needs ~2.3 MiB in `usvg` + `resvg` on an LTO build. Address space
/// only; pages are committed as a thread touches them.
const STACK: usize = 8 * 1024 * 1024;

type Job = (String, Box<dyn FnOnce() + Send>);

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
            linger,
            tidy_idle,
            tidy_min_gap,
            tidy,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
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

impl PoolHandle {
    /// Queues `work`, and starts a thread for it when every thread is busy. Fails only when no
    /// thread is running and the system gives no new one.
    fn run(&self, name: String, work: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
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
                s.jobs.pop_back();
                Err(error)
            }
        }
    }

    fn worker(self) {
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
            let linger_due = last_active + self.linger;
            let has_tidy = self.tidy.is_set();

            if s.threads > s.keep && now >= linger_due {
                s.threads -= 1;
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

            let linger_wait = (s.threads > s.keep).then(|| linger_due.saturating_duration_since(now));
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
