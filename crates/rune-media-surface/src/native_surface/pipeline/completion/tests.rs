use super::{CompletionWorker, WAIT_SLICE, poll_type_for};
use rune_gpu::health::PollFailed;
use rune_gpu::{PollError, PollStatus, PollType};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

const WAIT_TIMEOUT: Duration = Duration::from_secs(5);

struct DeviceWitness(Arc<AtomicBool>);

impl Drop for DeviceWitness {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn poll_type_for_waits_only_when_blocking_and_resolves_submitted() {
    assert!(matches!(
        poll_type_for(true, true),
        PollType::Wait { submission_index: None, timeout: Some(t) } if t == WAIT_SLICE
    ));
    assert!(matches!(poll_type_for(true, false), PollType::Poll));
    assert!(matches!(poll_type_for(false, true), PollType::Poll));
    assert!(matches!(poll_type_for(false, false), PollType::Poll));
    assert!(WAIT_SLICE > Duration::from_millis(16));
    assert!(WAIT_SLICE <= Duration::from_secs(1));
}

#[test]
fn wait_succeeded_loops_without_backoff_until_queue_empty() {
    // 100 iterations under the 1 -> 4 -> 8 ms backoff would take >= 789 ms; without backoff they
    // complete immediately while still draining before `request_exit_when_idle` retires the worker.
    const WAIT_ROUNDS: usize = 100;
    let polls = Arc::new(AtomicUsize::new(0));
    let released = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::channel();
    let polls_for = polls.clone();
    let witness = DeviceWitness(released.clone());
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        let n = polls_for.fetch_add(1, Ordering::SeqCst) + 1;
        if n <= WAIT_ROUNDS {
            Ok(PollStatus::WaitSucceeded)
        } else {
            done_tx.send(n).ok();
            Ok(PollStatus::QueueEmpty)
        }
    });

    let started = rune_core::time::now();
    worker.wake();
    let finished_at = done_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker drains WaitSucceeded rounds to QueueEmpty");
    let elapsed = rune_core::time::now().saturating_duration_since(started);
    assert_eq!(finished_at, WAIT_ROUNDS + 1);
    assert!(
        elapsed < Duration::from_millis(500),
        "WaitSucceeded should not sleep on polling backoff (took {elapsed:?})"
    );
    drop(worker);
    assert!(released.load(Ordering::SeqCst));
}

#[test]
fn wait_succeeded_keeps_draining_after_exit_when_idle_requested() {
    let polls = Arc::new(AtomicUsize::new(0));
    let released = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let polls_for = polls.clone();
    let witness = DeviceWitness(released.clone());
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        let n = polls_for.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 1 {
            entered_tx.send(()).ok();
            release_rx.recv().ok();
            Ok(PollStatus::WaitSucceeded)
        } else {
            Ok(PollStatus::QueueEmpty)
        }
    });

    let waker = worker.waker();
    worker.wake();
    entered_rx.recv_timeout(WAIT_TIMEOUT).expect("entered first wait");
    assert!(!worker.request_exit_when_idle(), "busy worker defers exit");
    release_tx.send(()).ok();
    waker.wait_stopped();
    assert_eq!(polls.load(Ordering::SeqCst), 2);
    assert!(released.load(Ordering::SeqCst));
}

#[test]
fn wait_timeout_keeps_worker_alive_and_retries_until_complete() {
    let polls = Arc::new(AtomicUsize::new(0));
    let released = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::channel();
    let polls_for = polls.clone();
    let witness = DeviceWitness(released.clone());
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        let n = polls_for.fetch_add(1, Ordering::SeqCst) + 1;
        match n {
            1 | 2 => Err(PollFailed::Wait(PollError::Timeout)),
            _ => {
                done_tx.send(n).ok();
                Ok(PollStatus::QueueEmpty)
            }
        }
    });

    worker.wake();
    assert_eq!(done_rx.recv_timeout(WAIT_TIMEOUT).expect("completes after timeouts"), 3);
    assert!(!worker.is_stopped(), "bounded wait timeout must not kill worker");

    worker.wake();
    assert_eq!(done_rx.recv_timeout(WAIT_TIMEOUT).expect("handles later wake"), 4);
    drop(worker);
    assert!(released.load(Ordering::SeqCst));
}

#[test]
fn wait_timeout_exits_without_repolling_when_stop_requested() {
    let polls = Arc::new(AtomicUsize::new(0));
    let released = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let polls_for = polls.clone();
    let witness = DeviceWitness(released.clone());
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        polls_for.fetch_add(1, Ordering::SeqCst);
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        Err(PollFailed::Wait(PollError::Timeout))
    });

    let waker = worker.waker();
    worker.wake();
    entered_rx.recv_timeout(WAIT_TIMEOUT).expect("entered wait");
    let unblocker = std::thread::spawn(move || {
        waker.wait_stopping();
        release_tx.send(()).ok();
    });
    drop(worker);
    unblocker.join().expect("unblocker");
    assert_eq!(polls.load(Ordering::SeqCst), 1);
    assert!(released.load(Ordering::SeqCst));
}

#[test]
fn wrong_submission_index_still_stops_worker() {
    let polls = Arc::new(AtomicUsize::new(0));
    let released = Arc::new(AtomicBool::new(false));
    let polls_for = polls.clone();
    let witness = DeviceWitness(released.clone());
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        polls_for.fetch_add(1, Ordering::SeqCst);
        Err(PollFailed::Wait(PollError::WrongSubmissionIndex(2, 1)))
    });

    let waker = worker.waker();
    worker.wake();
    waker.wait_stopped();
    assert_eq!(polls.load(Ordering::SeqCst), 1);
    assert!(released.load(Ordering::SeqCst));
}
