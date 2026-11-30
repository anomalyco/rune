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
