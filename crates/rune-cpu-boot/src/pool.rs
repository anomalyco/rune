//! A small persistent pool of painting threads: parked between frames, woken together for one
//! job, which the calling thread runs too, and joined before `run` returns, so a job may borrow
//! the frame. Spawning threads per frame costs tens of microseconds each on Windows; waking a
//! parked one costs a few.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use super::raster::ScratchPool;

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;

/// A job: run by every thread of the pool (`1..=workers`) and by the caller (`0`).
type Job = dyn Fn(usize) + Sync;

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    done: Condvar,
    /// Workers still running the current job.
    running: AtomicUsize,
}

/// What the workers see, as one state: parked, a job to run (and which one, so a worker runs each
/// once), or told to leave.
enum State {
    Idle { round: u64 },
    Working { round: u64, job: JobRef, wanted: usize },
    Leaving,
}

/// A job borrowed for one `run`: `run` waits until every worker that took it is done, so the
/// reference never outlives what it points at.
#[derive(Clone, Copy)]
struct JobRef(*const Job);

// SAFETY: the job is `Sync`; the pointer is only dereferenced while `run` keeps it alive.
unsafe impl Send for JobRef {}

pub struct Pool {
    shared: Arc<Shared>,
    workers: Vec<std::thread::JoinHandle<()>>,
    scratch: ScratchPool,
}

struct Worker {
    shared: Arc<Shared>,
    k: usize,
}

impl Worker {
    fn run(self) { work(&self.shared, self.k); }
}

impl Pool {
    /// A pool that runs jobs on `threads` threads in all: the caller and `threads - 1` workers.
    pub fn new(threads: usize) -> Pool {
        Self::new_with(threads, |name, worker| {
            std::thread::Builder::new().name(name).spawn(move || worker.run())
        })
    }

    fn new_with(
        threads: usize,
        mut spawn: impl FnMut(String, Worker) -> std::io::Result<std::thread::JoinHandle<()>>,
    ) -> Pool {
        let shared = Arc::new(Shared { state: Mutex::new(State::Idle { round: 0 }), wake: Condvar::new(), done: Condvar::new(), running: AtomicUsize::new(0) });
        let mut workers = Vec::with_capacity(threads.saturating_sub(1));
        for k in 1..threads.max(1) {
            let worker = Worker { shared: shared.clone(), k };
            let Ok(handle) = spawn(format!("rune-cpu-paint-{k}"), worker) else { break };
            workers.push(handle);
        }
        let scratch = ScratchPool::new(workers.len() + 1);
        Pool { shared, workers, scratch }
    }

    /// Threads a job runs on, the caller included.
    pub fn threads(&self) -> usize { self.workers.len() + 1 }

    /// Reusable per-worker and caller rasterization scratch bank owned by this pool.
    pub(super) fn scratch_pool(&self) -> &ScratchPool { &self.scratch }

    /// Periodic soft trim of retained worker and caller scratch buffers.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test)), allow(dead_code))]
    pub(super) fn trim_scratch(&self) { self.scratch.trim_soft(); }

    /// Releases retained worker and caller scratch buffers on window rest.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test)), allow(dead_code))]
    pub(super) fn give_back_scratch(&self, all: bool) { self.scratch.give_back(all); }

    /// Runs `job` on the caller and on `extra` workers (at most all of them), returning once all
    /// have finished it.
    pub fn run(&self, extra: usize, job: &(dyn Fn() + Sync + '_)) {
        self.run_indexed(extra, &|_| job());
    }

    /// Runs `job` on the caller (slot `0`) and on `extra` workers (slots `1..=extra`), returning
    /// once all have finished it.
    pub(super) fn run_indexed(&self, extra: usize, job: &(dyn Fn(usize) + Sync + '_)) {
        let extra = extra.min(self.workers.len());
        if extra == 0 { return job(0); }
        // SAFETY: only the trait-object lifetime is erased in raw-pointer land (without forging a
        // `&'static` reference); `run_indexed` doesn't return or unwind before `running` is back
        // to zero (`Join`), so no worker holds the pointer past this call.
        let erased: *const Job = unsafe {
            std::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), *const Job>(std::ptr::from_ref(job))
        };
        {
            let mut s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let State::Idle { round } = *s else {
                // A job already in flight (this call is inside it): run this one in place, without
                // the lock, which it may need to run the pool again.
                drop(s);
                return job(0);
            };
            self.shared.running.store(extra, Ordering::Release);
            *s = State::Working { round: round + 1, job: JobRef(erased), wanted: extra };
        }
        // From here the workers may hold the pointer: however `run_indexed` leaves, panicking
        // included, `Join` waits for them first.
        let _join = Join(&self.shared);
        self.shared.wake.notify_all();
        job(0);
    }
}

/// Waits, when dropped, until every worker has finished the round in flight, then parks the pool.
struct Join<'a>(&'a Shared);

impl Drop for Join<'_> {
    fn drop(&mut self) {
        let shared = self.0;
        let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while shared.running.load(Ordering::Acquire) > 0 {
            s = shared.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        if let State::Working { round, .. } = *s { *s = State::Idle { round }; }
    }
}

/// A worker: waits for a round it hasn't run, runs it if it's among those wanted, reports done.
fn work(shared: &Shared, k: usize) {
    let mut last = 0;
    loop {
        let job = {
            let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match *s {
                    State::Leaving => return,
                    State::Working { round, job, wanted } if round != last => {
                        last = round;
                        if k <= wanted { break job; }
                    }
                    _ => {}
                }
                s = shared.wake.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        // SAFETY: `run_indexed` keeps the job alive until `running` reaches zero, which this
        // decrement can only do after the call returns.
        // A panic in a job is the caller's to see; the count must still go down.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { (*job.0)(k) })).ok();
        if shared.running.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _guard = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            shared.done.notify_all();
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        *self.shared.state.lock().unwrap_or_else(|e| e.into_inner()) = State::Leaving;
        self.shared.wake.notify_all();
        for w in self.workers.drain(..) { w.join().ok(); }
    }
}