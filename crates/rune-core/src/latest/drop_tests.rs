use super::*;
use crate::task::{DeferDrop, DropQueue};
use std::sync::mpsc;
use std::thread::{self, ThreadId};

struct DropThread {
    tx: mpsc::Sender<ThreadId>,
}

impl Drop for DropThread {
    fn drop(&mut self) {
        self.tx.send(thread::current().id()).ok();
    }
}

struct GatedPayload {
    enter: Option<mpsc::SyncSender<ThreadId>>,
    release: Option<mpsc::Receiver<()>>,
    done: mpsc::Sender<ThreadId>,
}

impl Drop for GatedPayload {
    fn drop(&mut self) {
        let tid = thread::current().id();
        if let Some(enter) = self.enter.take() {
            enter.send(tid).ok();
        }
        if let Some(release) = self.release.take() {
            release.recv().ok();
        }
        self.done.send(tid).ok();
    }
}

fn waker_channel() -> (Waker, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    (Arc::new(move || { tx.send(()).ok(); }), rx)
}

#[test]
fn native_drop_points_match_documented_threads() {
    let caller = thread::current().id();
    let timeout = Duration::from_secs(5);

    // 1. `cancel()` on a landed-but-untaken answer drops synchronously on the caller.
    let (waker, ready) = waker_channel();
    let results = Latest::on(Limiter::new(4), Some(waker));
    let (drop_tx, drop_rx) = mpsc::channel();
    results.request((), move |_| DropThread { tx: drop_tx });
    ready.recv_timeout(timeout).unwrap();
    assert!(results.has_ready());
    results.cancel();
    assert_eq!(drop_rx.try_recv().unwrap(), caller, "cancel() must drop unread answer on caller");

    // 2. `request()` superseding a landed-but-untaken answer drops synchronously on the caller.
    let (drop_tx, drop_rx) = mpsc::channel();
    results.request((), move |_| DropThread { tx: drop_tx });
    ready.recv_timeout(timeout).unwrap();
    let (next_tx, next_rx) = mpsc::channel();
    results.request((), move |_| DropThread { tx: next_tx });
    assert_eq!(drop_rx.try_recv().unwrap(), caller, "request() must drop unread answer on caller");
    ready.recv_timeout(timeout).unwrap();

    // 3. `request_opt()` superseding a landed-but-untaken answer drops synchronously on the caller.
    results.request_opt((), |_| None);
    assert_eq!(next_rx.try_recv().unwrap(), caller, "request_opt() must drop unread answer on caller");

    // 4. `request_if_changed()` superseding a landed-but-untaken answer drops both old key and
    //    old answer synchronously on the caller.
    #[derive(Clone)]
    struct TrackedKey {
        id: u32,
        tx: Option<mpsc::Sender<ThreadId>>,
    }
    impl PartialEq for TrackedKey {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }
    impl Drop for TrackedKey {
        fn drop(&mut self) {
            if let Some(tx) = self.tx.take() {
                tx.send(thread::current().id()).ok();
            }
        }
    }

    let (ans_tx, ans_rx) = mpsc::channel();
    let (key_tx, key_rx) = mpsc::channel();
    let mut key1_armed = TrackedKey { id: 1, tx: Some(key_tx) };
    results.request_if_changed(&key1_armed, move |mut k| {
        k.tx = None;
        DropThread { tx: ans_tx }
    });
    key1_armed.tx = None;
    drop(key1_armed);
    ready.recv_timeout(timeout).unwrap();

    let (ans2_tx, ans2_rx) = mpsc::channel();
    results.request_if_changed(&TrackedKey { id: 2, tx: None }, move |_| DropThread { tx: ans2_tx });
    assert_eq!(key_rx.try_recv().unwrap(), caller, "request_if_changed() must drop old key on caller");
    assert_eq!(ans_rx.try_recv().unwrap(), caller, "request_if_changed() must drop unread answer on caller");
    ready.recv_timeout(timeout).unwrap();

    // 5. Dropping `Latest` with a landed-but-untaken answer drops synchronously on the caller.
    drop(results);
    assert_eq!(ans2_rx.try_recv().unwrap(), caller, "Drop must drop unread answer on caller");

    // 6. `cancel()` on an unstarted debounced (`Waiting`) job drops its captured input on caller.
    let debounced = Latest::<()>::on(Limiter::new(4), None).debounce(Duration::from_secs(60));
    let (wait_tx, wait_rx) = mpsc::channel();
    debounced.request(DropThread { tx: wait_tx }, |_input| ());
    debounced.cancel();
    assert_eq!(wait_rx.try_recv().unwrap(), caller, "cancel() must drop unstarted job on caller");

    // 7. Cancelling an already-running job drops its discarded answer on the worker thread.
    let (waker, _ready) = waker_channel();
    let running = Latest::on(Limiter::new(4), Some(waker));
    let (started_tx, started_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let (worker_drop_tx, worker_drop_rx) = mpsc::channel();
    running.request((), move |_| {
        let worker_tid = thread::current().id();
        started_tx.send(worker_tid).ok();
        go_rx.recv().ok();
        DropThread { tx: worker_drop_tx }
    });
    let worker_tid = started_rx.recv_timeout(timeout).unwrap();
    assert_ne!(worker_tid, caller);
    running.cancel();
    assert!(worker_drop_rx.try_recv().is_err(), "running job has not returned yet");
    go_tx.send(()).ok();
    let dropped_on = worker_drop_rx.recv_timeout(timeout).unwrap();
    assert_eq!(dropped_on, worker_tid, "discarded running answer must drop on worker thread");
}

#[test]
fn latest_with_defer_drop_covers_unread_running_owned_and_backpressure() {
    let caller = thread::current().id();
    let timeout = Duration::from_secs(5);
    let drops = DropQueue::new(1);

    let (waker, ready) = waker_channel();
    let results = Latest::<DeferDrop<GatedPayload>>::on(Limiter::new(4), Some(waker));

    // 1. Superseding an unread answer offloads destruction onto the DropQueue worker without
    //    blocking `request()`.
    let (enter_tx, enter_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let (done1_tx, done1_rx) = mpsc::channel();
    let d = drops.clone();
    results.request((), move |_| {
        d.defer(GatedPayload {
            enter: Some(enter_tx),
            release: Some(release_rx),
            done: done1_tx,
        })
    });
    ready.recv_timeout(timeout).unwrap();
    assert!(results.has_ready());

    let (done2_tx, done2_rx) = mpsc::channel();
    let d = drops.clone();
    results.request((), move |_| {
        d.defer(GatedPayload { enter: None, release: None, done: done2_tx })
    });
    let disposal_tid = enter_rx.recv_timeout(timeout).unwrap();
    assert_ne!(disposal_tid, caller, "superseded unread answer must drop off the caller thread");

    // 2. Taking ownership via `take()` and dropping it fills the 1-slot bounded queue behind
    //    item 1 without blocking.
    ready.recv_timeout(timeout).unwrap();
    let owned = results.take().expect("second answer ready");
    drop(owned);
    assert!(done2_rx.try_recv().is_err(), "owned drop must wait behind blocked item 1");

    // 3. Even while the DropQueue is paused and full, an already-running job cancelled mid-flight
    //    drops directly on its `Latest` worker without consuming a DropQueue slot.
    let (started_tx, started_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let (done_running_tx, done_running_rx) = mpsc::channel();
    let d = drops.clone();
    results.request((), move |_| {
        let worker_tid = thread::current().id();
        started_tx.send(worker_tid).ok();
        go_rx.recv().ok();
        d.defer(GatedPayload { enter: None, release: None, done: done_running_tx })
    });
    let worker_tid = started_rx.recv_timeout(timeout).unwrap();
    assert_ne!(worker_tid, caller);
    assert_ne!(worker_tid, disposal_tid);
    results.cancel();
    go_tx.send(()).ok();
    assert_eq!(
        done_running_rx.recv_timeout(timeout).unwrap(),
        worker_tid,
        "cancelled running job must drop directly on its worker even when DropQueue is full"
    );

    // 4. Cancelling another unread answer while the DropQueue is full (1 dropping + 1 queued)
    //    does not block and falls back to dropping synchronously on the caller.
    let (done_full_tx, done_full_rx) = mpsc::channel();
    let d = drops.clone();
    results.request((), move |_| {
        d.defer(GatedPayload { enter: None, release: None, done: done_full_tx })
    });
    ready.recv_timeout(timeout).unwrap();
    results.cancel();
    assert_eq!(
        done_full_rx.try_recv().unwrap(),
        caller,
        "when DropQueue is full, cancel() must fall back to inline drop on caller"
    );

    // Unblock item 1: both item 1 and queued item 2 finish off the caller thread.
    release_tx.send(()).ok();
    assert_eq!(done1_rx.recv_timeout(timeout).unwrap(), disposal_tid);
    assert_ne!(done2_rx.recv_timeout(timeout).unwrap(), caller);

    // Once caught up, `Latest::cancel()` on an unread `DeferDrop::new` answer offloads again.
    let (done3_tx, done3_rx) = mpsc::channel();
    results.request((), move |_| {
        DeferDrop::new(GatedPayload { enter: None, release: None, done: done3_tx })
    });
    ready.recv_timeout(timeout).unwrap();
    results.cancel();
    assert_ne!(
        done3_rx.recv_timeout(timeout).unwrap(),
        caller,
        "cancel() on unread DeferDrop::new answer must offload off the caller thread"
    );
}
