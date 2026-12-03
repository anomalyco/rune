use super::*;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

static POOL_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn panicking_jobs_never_kill_worker_concurrency_or_run_on_caller_thread() {
    let _serial = POOL_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let caller_tid = std::thread::current().id();
    let (done_tx, done_rx) = mpsc::channel();

    // More than MAX_WORKERS (4) panicking jobs: old 4-thread pool died completely after 4 panics
    // and ran subsequent jobs synchronously on the calling UI thread.
    for i in 0..10 {
        let tx = done_tx.clone();
        spawn_blocking(move || {
            struct NotifyOnUnwind(mpsc::Sender<usize>, usize);
            impl Drop for NotifyOnUnwind {
                fn drop(&mut self) {
                    let _ = self.0.send(self.1);
                }
            }
            let _notify = NotifyOnUnwind(tx, i);
            panic!("worker job panic #{i}");
        });
    }
    for _ in 0..10 {
        done_rx.recv_timeout(Duration::from_secs(5)).expect("panicking job unwound");
    }

    // Verify all 4 worker slots remain healthy and run off the calling thread concurrently.
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let (tid_tx, tid_rx) = mpsc::channel();

    for _ in 0..MAX_WORKERS {
        let ready = ready_tx.clone();
        let release = Arc::clone(&release_rx);
        let tid_out = tid_tx.clone();
        spawn_blocking(move || {
            ready.send(()).unwrap();
            let _ = release.lock().unwrap().recv_timeout(Duration::from_secs(5));
            tid_out.send(std::thread::current().id()).unwrap();
        });
    }
    for _ in 0..MAX_WORKERS {
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("all 4 workers should run concurrently after panics");
    }
    for _ in 0..MAX_WORKERS {
        release_tx.send(()).unwrap();
    }
    for _ in 0..MAX_WORKERS {
        let worker_tid = tid_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(worker_tid, caller_tid, "job must run off the calling thread");
    }
}

#[test]
fn worker_pool_bounds_concurrency_to_max_workers_and_preserves_fifo_order() {
    let _serial = POOL_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(gate_rx));
    let (started_tx, started_rx) = mpsc::channel::<usize>();
    let (gated_done_tx, gated_done_rx) = mpsc::channel::<usize>();
    let (order_tx, order_rx) = mpsc::channel::<usize>();

    // Occupy all MAX_WORKERS slots first, then queue 6 more jobs behind them to test FIFO order.
    let total = MAX_WORKERS + 6;
    for idx in 0..total {
        let active = Arc::clone(&active);
        let peak = Arc::clone(&peak);
        let gate = Arc::clone(&gate_rx);
        let started = started_tx.clone();
        let gated_done = gated_done_tx.clone();
        let order = order_tx.clone();
        spawn_blocking(move || {
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(cur, Ordering::SeqCst);
            if idx < MAX_WORKERS {
                let _ = started.send(idx);
                let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(5));
                active.fetch_sub(1, Ordering::SeqCst);
                let _ = gated_done.send(idx);
            } else {
                let _ = order.send(idx);
                active.fetch_sub(1, Ordering::SeqCst);
            }
        });
    }

    for _ in 0..MAX_WORKERS {
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    assert_eq!(peak.load(Ordering::SeqCst), MAX_WORKERS);

    // Release 1 worker so it drains the 6 queued tail jobs sequentially in strict FIFO order,
    // then release and await the remaining 3 gated workers before dropping `_serial`.
    gate_tx.send(()).unwrap();
    let mut tail = Vec::with_capacity(6);
    for _ in 0..6 {
        tail.push(order_rx.recv_timeout(Duration::from_secs(5)).unwrap());
    }
    assert_eq!(tail, (MAX_WORKERS..total).collect::<Vec<_>>());

    for _ in 1..MAX_WORKERS {
        gate_tx.send(()).unwrap();
    }
    for _ in 0..MAX_WORKERS {
        gated_done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    assert!(peak.load(Ordering::SeqCst) <= MAX_WORKERS);
}

#[test]
fn set_waker_drops_previous_waker_unlocked_and_recovers_from_poison() {
    let shared = Arc::new(Shared::default());
    let dropped_reentrant = Arc::new(AtomicUsize::new(0));

    struct ReentrantOnDrop {
        shared: Arc<Shared>,
        dropped: Arc<AtomicUsize>,
    }
    impl Drop for ReentrantOnDrop {
        fn drop(&mut self) {
            // Must not deadlock on `shared.waker` mutex!
            self.shared.wake();
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    let guard_obj = ReentrantOnDrop {
        shared: Arc::clone(&shared),
        dropped: Arc::clone(&dropped_reentrant),
    };
    shared.set_waker(Arc::new(move || {
        let _keep = &guard_obj;
    }));

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = Arc::clone(&wakes);
    // Replacing the waker drops `guard_obj`, which re-enters `shared.wake()` and fires the new waker.
    shared.set_waker(Arc::new(move || {
        wakes_ref.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(dropped_reentrant.load(Ordering::SeqCst), 1);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Poison both mutexes and verify `Completer` + `take_completions` + `wake` still succeed.
    let s1 = Arc::clone(&shared);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _g = s1.waker.lock().unwrap();
        panic!("poison waker");
    }));
    let s2 = Arc::clone(&shared);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _g = s2.completions.lock().unwrap();
        panic!("poison completions");
    }));

    let completer = shared.job();
    completer.complete(42);
    assert!(shared.take_dirty());
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    let completions = shared.take_completions();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].1, Ok(Data::from(42)));
}
