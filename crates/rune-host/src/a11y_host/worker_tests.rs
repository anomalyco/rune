use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use super::{A11yWorkerHandle, QueuedBatch, UrgentA11yOp, WorkerMailbox, WorkerTarget};

#[derive(Default)]
struct GateState {
    entered: bool,
    open: bool,
}

#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    cv: Condvar,
}

impl Gate {
    fn wait_entered(&self) {
        let state = self.state.lock().unwrap();
        let (guard, res) = self
            .cv
            .wait_timeout_while(state, Duration::from_secs(5), |s| !s.entered)
            .unwrap();
        drop(guard);
        assert!(!res.timed_out(), "timed out waiting for worker to enter gate");
    }

    fn wait_open(&self) {
        let state = self.state.lock().unwrap();
        let (guard, res) = self
            .cv
            .wait_timeout_while(state, Duration::from_secs(5), |s| !s.open)
            .unwrap();
        drop(guard);
        assert!(!res.timed_out(), "timed out waiting for worker guard drop");
    }

    fn is_open(&self) -> bool {
        self.state.lock().unwrap().open
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.open = true;
        drop(state);
        self.cv.notify_all();
    }

    fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        state.entered = true;
        self.cv.notify_all();
        let (guard, res) = self
            .cv
            .wait_timeout_while(state, Duration::from_secs(5), |s| !s.open)
            .unwrap();
        drop(guard);
        assert!(!res.timed_out(), "timed out waiting for test gate release");
    }
}

struct Guard(Arc<Gate>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.release();
    }
}

struct TestTarget {
    gate: Option<Arc<Gate>>,
    saw_shutting_down: Option<Arc<AtomicBool>>,
    dropped: Arc<Gate>,
}

impl WorkerTarget for TestTarget {
    type ThreadGuard = Guard;

    fn enter_thread(&self) -> Self::ThreadGuard {
        Guard(Arc::clone(&self.dropped))
    }

    fn apply_urgent(&mut self, _op: UrgentA11yOp, shutting_down: &AtomicBool) {
        if let Some(gate) = &self.gate {
            gate.pass();
        }
        if let Some(flag) = &self.saw_shutting_down {
            flag.store(shutting_down.load(Ordering::Acquire), Ordering::Release);
        }
    }

    fn apply_batch(&mut self, _queued: QueuedBatch, _shutting_down: &AtomicBool) {}
}

fn spawn_test_worker(
    gate: Option<Arc<Gate>>,
    saw_shutting_down: Option<Arc<AtomicBool>>,
) -> (A11yWorkerHandle, Arc<WorkerMailbox>, Arc<Gate>) {
    let dropped = Arc::new(Gate::default());
    let dropped_c = Arc::clone(&dropped);
    let mut handle = A11yWorkerHandle::new();
    let mailbox = handle
        .ensure_spawned(
            move || TestTarget {
                gate,
                saw_shutting_down,
                dropped: dropped_c,
            },
            Arc::new(|| {}),
        )
        .expect("spawn a11y test worker");
    (handle, mailbox, dropped)
}

fn wait_for_shutting_down(mailbox: &WorkerMailbox) {
    let started = crate::time::now();
    while !mailbox.is_shutting_down() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timed out waiting for shutdown_with_timeout to set shutting_down",
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn shutdown_with_timeout_joins_unspawned_and_idle_workers_immediately() {
    let mut unspawned = A11yWorkerHandle::new();
    assert!(unspawned.shutdown_with_timeout(Duration::ZERO));
    assert!(unspawned.shutdown_with_timeout(Duration::from_secs(5)));

    let (mut handle, mailbox, dropped) = spawn_test_worker(None, None);
    let started = crate::time::now();
    assert!(handle.shutdown_with_timeout(Duration::from_secs(5)));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "idle worker shutdown must wake promptly instead of waiting out timeout",
    );
    assert!(!handle.is_running());
    assert!(mailbox.is_shutting_down());
    assert!(dropped.is_open(), "ThreadGuard must drop before shutdown returns");
}

#[test]
fn shutdown_with_timeout_wakes_promptly_when_in_flight_worker_exits() {
    let gate = Arc::new(Gate::default());
    let saw_shutting_down = Arc::new(AtomicBool::new(false));
    let (mut handle, mailbox, dropped) =
        spawn_test_worker(Some(Arc::clone(&gate)), Some(Arc::clone(&saw_shutting_down)));

    assert!(handle.submit_urgent(UrgentA11yOp::HostFocus { focused: true, seq: 1 }));
    gate.wait_entered();

    let mailbox_c = Arc::clone(&mailbox);
    let gate_c = Arc::clone(&gate);
    let releaser = thread::spawn(move || {
        wait_for_shutting_down(&mailbox_c);
        // Let `shutdown_with_timeout` park in `done_cv.wait_timeout` before releasing the worker.
        thread::sleep(Duration::from_millis(20));
        let released_at = crate::time::now();
        gate_c.release();
        released_at
    });

    let joined = handle.shutdown_with_timeout(Duration::from_secs(5));
    let joined_at = crate::time::now();
    let released_at = releaser.join().expect("releaser thread joined");

    assert!(joined, "worker exiting before deadline must join cleanly");
    assert!(
        joined_at.saturating_duration_since(released_at) < Duration::from_secs(2),
        "shutdown_with_timeout must wake promptly when ExitSignal notifies done_cv",
    );
    assert!(!handle.is_running());
    assert!(dropped.is_open(), "ThreadGuard must drop before shutdown returns");
    assert!(saw_shutting_down.load(Ordering::Acquire));
}

#[test]
fn shutdown_with_timeout_detaches_at_deadline_and_ignores_spurious_wakes() {
    let gate = Arc::new(Gate::default());
    let saw_shutting_down = Arc::new(AtomicBool::new(false));
    let (mut handle, mailbox, dropped) =
        spawn_test_worker(Some(Arc::clone(&gate)), Some(Arc::clone(&saw_shutting_down)));

    assert!(handle.submit_urgent(UrgentA11yOp::HostFocus { focused: true, seq: 1 }));
    gate.wait_entered();

    let mailbox_c = Arc::clone(&mailbox);
    let spurious = thread::spawn(move || {
        wait_for_shutting_down(&mailbox_c);
        for _ in 0..2 {
            thread::sleep(Duration::from_millis(15));
            mailbox_c.done_cv.notify_all();
        }
    });

    let timeout = Duration::from_millis(120);
    let started = crate::time::now();
    let joined = handle.shutdown_with_timeout(timeout);
    let elapsed = started.elapsed();
    spurious.join().expect("spurious notifier thread joined");

    assert!(!joined, "hung worker must detach once timeout expires");
    assert!(
        elapsed >= Duration::from_millis(60),
        "shutdown_with_timeout must wait for remaining deadline after spurious wakes ({elapsed:?})",
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown_with_timeout must detach promptly once deadline elapses ({elapsed:?})",
    );
    assert!(!handle.is_running());
    assert!(mailbox.is_shutting_down());
    assert!(handle.shutdown_with_timeout(Duration::ZERO));

    gate.release();
    dropped.wait_open();
    assert!(saw_shutting_down.load(Ordering::Acquire));
}

#[test]
fn shutdown_with_zero_timeout_detaches_hung_worker_immediately() {
    let gate = Arc::new(Gate::default());
    let (mut handle, mailbox, dropped) = spawn_test_worker(Some(Arc::clone(&gate)), None);

    assert!(handle.submit_urgent(UrgentA11yOp::HostFocus { focused: true, seq: 1 }));
    gate.wait_entered();

    let started = crate::time::now();
    assert!(!handle.shutdown_with_timeout(Duration::ZERO));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(!handle.is_running());
    assert!(mailbox.is_shutting_down());

    gate.release();
    dropped.wait_open();
}
