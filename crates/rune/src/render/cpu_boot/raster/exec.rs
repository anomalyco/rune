//! The thread runners that paint tiles.

use super::scratch::ScratchPool;

/// Runs a painting job on some threads at once, the caller among them, and returns when all are
/// done.
pub(in super::super) trait Exec {
    fn threads(&self) -> usize;
    fn run(&self, job: &(dyn Fn() + Sync));

    /// Runs `job` with a per-thread slot index (`0` for the caller, `1..` for pool workers).
    fn run_indexed(&self, job: &(dyn Fn(usize) + Sync)) {
        self.run(&|| job(0));
    }

    /// Reusable per-worker and caller scratch pool, if this executor owns one.
    fn scratch_pool(&self) -> Option<&ScratchPool> {
        None
    }
}

/// Threads made for the one job (`paint`), joined at its end.
pub(in super::super) struct Spawn(pub usize);

impl Exec for Spawn {
    fn threads(&self) -> usize { self.0.max(1) }

    fn run(&self, job: &(dyn Fn() + Sync)) {
        std::thread::scope(|s| {
            for _ in 1..self.0 { s.spawn(job); }
            job();
        });
    }
}