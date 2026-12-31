use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::dispatch::{PasteboardQueue, with_pasteboard};

#[test]
fn main_thread_runs_inline_without_scheduling_and_allows_reentry() {
    let queue = PasteboardQueue::new();
    let scheduled = AtomicUsize::new(0);
    let caller = std::thread::current().id();
    let ran_on = queue.run_with(
        true,
        || true,
        || {
            scheduled.fetch_add(1, Ordering::SeqCst);
        },
        || std::thread::current().id(),
    );
    assert_eq!(ran_on, caller);
    assert_eq!(scheduled.load(Ordering::SeqCst), 0);

    // Re-entering on the same thread must not self-deadlock on `pb_lock`.
    let nested = with_pasteboard(|| with_pasteboard(|| 42));
    assert_eq!(nested, 42);
}

#[test]
fn background_without_main_loop_runs_inline_and_serializes() {
    let queue = Arc::new(PasteboardQueue::new());
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let scheduled = Arc::new(AtomicUsize::new(0));

    let handles: Vec<_> = (0..6)
        .map(|i| {
            let q = Arc::clone(&queue);
            let active = Arc::clone(&active);
            let max_active = Arc::clone(&max_active);
            let scheduled = Arc::clone(&scheduled);
            std::thread::spawn(move || {
                q.run_with(
                    false,
                    || false,
                    || {
                        scheduled.fetch_add(1, Ordering::SeqCst);
                    },
                    move || {
                        let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                        max_active.fetch_max(cur, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(5));
                        active.fetch_sub(1, Ordering::SeqCst);
                        i * 2
                    },
                )
            })
        })
        .collect();

    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results, vec![0, 2, 4, 6, 8, 10]);
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
    assert_eq!(scheduled.load(Ordering::SeqCst), 0);
}

#[test]
fn background_with_running_loop_executes_on_draining_main_thread_and_coalesces_schedule() {
    let queue = Arc::new(PasteboardQueue::new());
    let scheduled = Arc::new(AtomicUsize::new(0));
    let (sched_tx, sched_rx) = mpsc::channel();
    let main_id = std::thread::current().id();

    let spawn_job = |val: usize| {
        let q = Arc::clone(&queue);
        let scheduled = Arc::clone(&scheduled);
        let tx = sched_tx.clone();
        std::thread::spawn(move || {
            q.run_with(
                false,
                || true,
                move || {
                    scheduled.fetch_add(1, Ordering::SeqCst);
                    tx.send(()).ok();
                },
                move || (std::thread::current().id(), val),
            )
        })
    };

    let h1 = spawn_job(1);
    let h2 = spawn_job(2);
    sched_rx.recv_timeout(Duration::from_secs(2)).expect("scheduled");
    // Wait until both jobs are queued before draining so we verify coalescing.
    let deadline = rune_core::time::now() + Duration::from_secs(2);
    while queue.pending_len() < 2 && rune_core::time::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(scheduled.load(Ordering::SeqCst), 1);

    queue.drain_from_main_queue();
    assert_eq!(h1.join().unwrap(), (main_id, 1));
    assert_eq!(h2.join().unwrap(), (main_id, 2));

    // A subsequent job schedules a fresh wakeup after `drain_from_main_queue`.
    let h3 = spawn_job(3);
    sched_rx.recv_timeout(Duration::from_secs(2)).expect("rescheduled");
    queue.drain_from_main_queue();
    assert_eq!(h3.join().unwrap(), (main_id, 3));
    assert_eq!(scheduled.load(Ordering::SeqCst), 2);
}

#[test]
fn recv_pumping_and_join_pumping_do_not_deadlock_main_thread() {
    let queue = Arc::new(PasteboardQueue::new());
    let main_id = std::thread::current().id();

    // Simulate a synchronous `direct_wait` on the main thread while the worker calls back.
    let (reply_tx, reply_rx) = mpsc::channel();
    let q = Arc::clone(&queue);
    let worker = std::thread::spawn(move || {
        let ran_on = q.run_with(false, || true, || {}, || std::thread::current().id());
        reply_tx.send(ran_on).ok();
    });
    let ran_on = queue
        .recv_pumping_with(true, &reply_rx, Duration::from_secs(2))
        .expect("worker reply without deadlock");
    assert_eq!(ran_on, main_id);
    worker.join().unwrap();

    // Simulate `MacClipboardWatch::drop` joining a thread blocked on a pasteboard poll.
    let q = Arc::clone(&queue);
    let ran_on_main = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran_on_main);
    let watcher = std::thread::spawn(move || {
        let id = q.run_with(false, || true, || {}, || std::thread::current().id());
        flag.store(id == main_id, Ordering::SeqCst);
        q.notify_main_waiters();
    });
    queue.join_pumping_with(true, watcher);
    assert!(ran_on_main.load(Ordering::SeqCst));
}

#[test]
fn pending_job_is_reclaimed_once_when_main_loop_stops() {
    let queue = Arc::new(PasteboardQueue::new());
    let pumping = Arc::new(AtomicBool::new(true));
    let runs = Arc::new(AtomicUsize::new(0));
    let (sched_tx, sched_rx) = mpsc::channel();

    let q = Arc::clone(&queue);
    let p = Arc::clone(&pumping);
    let r = Arc::clone(&runs);
    let worker = std::thread::spawn(move || {
        q.run_with(
            false,
            || p.load(Ordering::Acquire),
            move || {
                sched_tx.send(()).ok();
            },
            move || {
                r.fetch_add(1, Ordering::SeqCst);
                99usize
            },
        )
    });

    sched_rx.recv_timeout(Duration::from_secs(2)).expect("enqueued");
    // Main loop exits without ever draining the queued job.
    pumping.store(false, Ordering::Release);

    assert_eq!(worker.join().unwrap(), 99);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(queue.pending_len(), 0);

    // A stale main-queue drain later must be a no-op.
    queue.drain_from_main_queue();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn panic_in_dispatched_job_propagates_to_caller_without_hanging() {
    let queue = Arc::new(PasteboardQueue::new());
    let (sched_tx, sched_rx) = mpsc::channel();
    let q = Arc::clone(&queue);
    let worker = std::thread::spawn(move || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            q.run_with(
                false,
                || true,
                move || {
                    sched_tx.send(()).ok();
                },
                || -> () { panic!("pasteboard boom") },
            );
        }))
        .is_err()
    });
    sched_rx.recv_timeout(Duration::from_secs(2)).expect("enqueued");
    queue.drain_from_main_queue();
    assert!(worker.join().unwrap());
}

#[test]
fn concurrent_revision_reads_do_not_start_worker() {
    let handles: Vec<_> = (0..4)
        .map(|_| std::thread::spawn(crate::clipboard::revision))
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let expected = crate::clipboard::native::with_general_pasteboard(|_| ()).is_some();
    for rev in results {
        assert_eq!(rev.is_some(), expected);
    }
    assert!(!crate::clipboard::native::worker_started());
}
