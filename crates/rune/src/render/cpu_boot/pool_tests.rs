use super::Pool;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The caller's share of a job panics while every worker still reads what the caller's frame
/// lends them: `run` must not unwind past that frame before the workers are done with it, and the
/// pool must be ready for the next job on all its threads.
#[test]
fn a_caller_panic_unwinds_only_after_every_worker_is_done() {
    let pool = Pool::new(4);
    let finished = Arc::new(AtomicUsize::new(0));
    let caller = std::thread::current().id();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Lives in this frame, which the panic unwinds.
        let lent = AtomicUsize::new(0);
        pool.run(3, &|| {
            if std::thread::current().id() == caller { panic!("the caller's share of the job"); }
            std::thread::sleep(Duration::from_millis(5));
            lent.fetch_add(1, Ordering::SeqCst);
            finished.fetch_add(1, Ordering::SeqCst);
        });
    }));
    assert!(caught.is_err(), "the caller's panic reaches the caller");
    assert_eq!(finished.load(Ordering::SeqCst), 3, "every worker finished before the caller's frame went");
    let ran = AtomicUsize::new(0);
    pool.run(3, &|| { ran.fetch_add(1, Ordering::SeqCst); });
    assert_eq!(ran.load(Ordering::SeqCst), 4, "the next job runs on every thread again");
}

/// A job that calls `run` again while its own round is in flight runs the inner job on its own
/// thread, as many levels deep as it nests, without taking the pool's lock it would wait on.
#[test]
fn a_job_that_runs_the_pool_again_runs_it_in_place() {
    let pool = Arc::new(Pool::new(2));
    let (tx, rx) = std::sync::mpsc::channel();
    let shared = pool.clone();
    // On its own thread, so a deadlock fails the test instead of hanging it.
    std::thread::spawn(move || {
        let ran = AtomicUsize::new(0);
        shared.run(1, &|| {
            shared.run(1, &|| {
                shared.run(1, &|| { ran.fetch_add(1, Ordering::SeqCst); });
            });
        });
        tx.send(ran.load(Ordering::SeqCst)).ok();
    });
    let ran = rx.recv_timeout(Duration::from_secs(30)).expect("a nested run finishes");
    assert_eq!(ran, 2, "the innermost job ran once on the caller and once on the worker");
    let again = AtomicUsize::new(0);
    pool.run(1, &|| { again.fetch_add(1, Ordering::SeqCst); });
    assert_eq!(again.load(Ordering::SeqCst), 2, "the pool is idle again afterwards");
}

#[test]
fn zero_and_single_thread_pools_run_inline_without_spawning_workers() {
    for requested in [0, 1] {
        let mut spawns = 0usize;
        let pool = Pool::new_with(requested, |name, worker| {
            spawns += 1;
            std::thread::Builder::new().name(name).spawn(move || worker.run())
        });
        assert_eq!(spawns, 0);
        assert_eq!(pool.threads(), 1);
        let ran = AtomicUsize::new(0);
        pool.run(4, &|| {
            ran.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn thread_spawn_failure_stops_spawning_and_joins_prior_workers_on_drop() {
    struct AliveGuard(Arc<AtomicUsize>);
    impl Drop for AliveGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    // 1. Partial failure at k = 3 after workers 1 and 2 spawned: must not panic, must not attempt
    // k = 4 (keeping indices 1..=2 contiguous for `k <= wanted`), must run jobs across all live
    // threads, and must park + join workers 1 and 2 cleanly when dropped.
    let alive = Arc::new(AtomicUsize::new(0));
    let mut attempts = Vec::new();
    let pool = Pool::new_with(5, |name, worker| {
        let k = worker.k;
        attempts.push(k);
        if k == 3 {
            return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "thread limit reached"));
        }
        let alive = Arc::clone(&alive);
        alive.fetch_add(1, Ordering::SeqCst);
        std::thread::Builder::new().name(name).spawn(move || {
            let _guard = AliveGuard(alive);
            worker.run();
        })
    });
    assert_eq!(attempts, vec![1, 2, 3], "must stop on the first spawn error to keep worker indices contiguous");
    assert_eq!(pool.threads(), 3, "caller plus two spawned workers");
    assert_eq!(alive.load(Ordering::SeqCst), 2);
    let ran = AtomicUsize::new(0);
    pool.run(4, &|| {
        ran.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(ran.load(Ordering::SeqCst), 3, "job runs on caller and both contiguous workers");
    drop(pool);
    assert_eq!(alive.load(Ordering::SeqCst), 0, "dropping degraded pool joins every spawned worker");

    // 2. Failure on the very first worker (k = 1) degrades to caller-only execution cleanly.
    let mut first_attempts = 0usize;
    let solo = Pool::new_with(4, |_, _| {
        first_attempts += 1;
        Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "thread limit reached"))
    });
    assert_eq!(first_attempts, 1);
    assert_eq!(solo.threads(), 1);
    let solo_ran = AtomicUsize::new(0);
    solo.run(3, &|| {
        solo_ran.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(solo_ran.load(Ordering::SeqCst), 1);
}

#[test]
fn run_indexed_assigns_distinct_caller_and_worker_slots_without_extra_threads() {
    let pool = Pool::new(2);
    assert_eq!(pool.threads(), 2);
    let mask = AtomicUsize::new(0);
    pool.run_indexed(1, &|slot| {
        assert!(slot < 2, "slot {slot} out of bounds for 2-thread pool");
        mask.fetch_or(1usize << slot, Ordering::SeqCst);
    });
    assert_eq!(mask.load(Ordering::SeqCst), 0b11, "caller gets slot 0 and worker gets slot 1");

    // Inline extra == 0 runs strictly on caller slot 0.
    let solo_mask = AtomicUsize::new(0);
    pool.run_indexed(0, &|slot| {
        solo_mask.fetch_or(1usize << slot, Ordering::SeqCst);
    });
    assert_eq!(solo_mask.load(Ordering::SeqCst), 0b01);
}
