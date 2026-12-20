use super::*;
use std::collections::hash_map::DefaultHasher;
use std::ops::ControlFlow;
use std::sync::mpsc;
use std::thread::{self, ThreadId};
use std::time::Duration;

struct DropSignal {
    tx: mpsc::Sender<ThreadId>,
}

impl Drop for DropSignal {
    fn drop(&mut self) {
        self.tx.send(thread::current().id()).ok();
    }
}

struct GatedDrop {
    enter: Option<mpsc::SyncSender<ThreadId>>,
    release: Option<mpsc::Receiver<()>>,
    done: mpsc::Sender<ThreadId>,
}

impl Drop for GatedDrop {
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

#[test]
fn defer_drop_offloads_off_caller_and_into_inner_keeps_caller() {
    let caller = thread::current().id();
    let timeout = Duration::from_secs(5);

    let (tx, rx) = mpsc::channel();
    drop(DeferDrop::new(DropSignal { tx }));
    let dropped_on = rx.recv_timeout(timeout).unwrap();
    assert_ne!(dropped_on, caller, "DeferDrop::new must drop off the calling thread");

    let (tx2, rx2) = mpsc::channel();
    let inner = DeferDrop::into_inner(DeferDrop::new(DropSignal { tx: tx2 }));
    assert!(rx2.try_recv().is_err(), "into_inner must not drop the value");
    drop(inner);
    assert_eq!(rx2.try_recv().unwrap(), caller, "unwrapped value drops synchronously on caller");
}

#[test]
fn defer_drop_forwarding_traits_and_queue_bounds() {
    assert_eq!(DEFAULT_DEFER_DROP_BOUND, 4);
    assert_eq!(DropQueue::default().bound(), DEFAULT_DEFER_DROP_BOUND);
    assert_eq!(DropQueue::new(0).bound(), 1, "zero bound clamps to 1");
    assert_eq!(DropQueue::new(3).bound(), 3);

    // Use an isolated queue (or `!needs_drop` values / `into_inner`) so this test never fills the
    // process-wide shared queue while parallel tests assert shared-queue offloading.
    let queue = DropQueue::new(4);
    let mut d: DeferDrop<String> = queue.defer("hello".to_owned());
    assert_eq!(&*d, "hello");
    assert_eq!(d.as_ref(), "hello");
    d.push_str(" world");
    d.as_mut().push('!');
    assert_eq!(&*d, "hello world!");
    assert_eq!(format!("{d:?}"), "\"hello world!\"");

    let cloned = d.clone();
    assert_eq!(d, cloned);
    assert!(DeferDrop::new(1u32) < DeferDrop::new(2u32));
    assert_eq!(DeferDrop::into_inner(DeferDrop::from("abc".to_owned())), "abc");
    assert_eq!(DeferDrop::into_inner(DeferDrop::<String>::default()), "");

    let mut h1 = DefaultHasher::new();
    let mut h2 = DefaultHasher::new();
    d.hash(&mut h1);
    (*d).hash(&mut h2);
    assert_eq!(h1.finish(), h2.finish());
}

#[test]
fn drop_queue_enforces_bound_and_resumes_after_drain() {
    let caller = thread::current().id();
    let timeout = Duration::from_secs(5);
    let queue = DropQueue::new(1);

    let (enter_tx, enter_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let (done1_tx, done1_rx) = mpsc::channel();
    drop(queue.defer(GatedDrop {
        enter: Some(enter_tx),
        release: Some(release_rx),
        done: done1_tx,
    }));
    let worker_tid = enter_rx.recv_timeout(timeout).unwrap();
    assert_ne!(worker_tid, caller);

    // Fill the single queued slot behind the actively dropping item.
    let (done2_tx, done2_rx) = mpsc::channel();
    drop(queue.defer(GatedDrop { enter: None, release: None, done: done2_tx }));
    assert!(done2_rx.try_recv().is_err(), "second item must wait behind first");

    // Overflow: queue is full (1 dropping + 1 queued), so third drops inline without blocking.
    let (done3_tx, done3_rx) = mpsc::channel();
    drop(queue.defer(GatedDrop { enter: None, release: None, done: done3_tx }));
    assert_eq!(
        done3_rx.try_recv().unwrap(),
        caller,
        "overflow must drop synchronously on caller"
    );

    // Release item 1: both item 1 and queued item 2 finish off the caller thread.
    release_tx.send(()).ok();
    assert_eq!(done1_rx.recv_timeout(timeout).unwrap(), worker_tid);
    assert_ne!(done2_rx.recv_timeout(timeout).unwrap(), caller);

    // Once drained, subsequent drops offload again.
    let (done4_tx, done4_rx) = mpsc::channel();
    drop(queue.defer(GatedDrop { enter: None, release: None, done: done4_tx }));
    assert_ne!(done4_rx.recv_timeout(timeout).unwrap(), caller);
}

#[test]
fn worker_and_serve_threads_drop_inline_without_consuming_queue_slots() {
    let caller = thread::current().id();
    let timeout = Duration::from_secs(5);
    let queue = DropQueue::new(1);

    // Saturate the queue (1 actively dropping + 1 queued).
    let (enter_tx, enter_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let (done1_tx, done1_rx) = mpsc::channel();
    drop(queue.defer(GatedDrop {
        enter: Some(enter_tx),
        release: Some(release_rx),
        done: done1_tx,
    }));
    let drain_tid = enter_rx.recv_timeout(timeout).unwrap();
    let (done2_tx, done2_rx) = mpsc::channel();
    drop(queue.defer(GatedDrop { enter: None, release: None, done: done2_tx }));

    // A `task::spawn` worker drops `DeferDrop` directly on itself even while the queue is full.
    let (worker_tid_tx, worker_tid_rx) = mpsc::channel();
    let (worker_drop_tx, worker_drop_rx) = mpsc::channel();
    let q = queue.clone();
    crate::task::spawn("defer-drop-worker-test", move || {
        worker_tid_tx.send(thread::current().id()).ok();
        drop(q.defer(DropSignal { tx: worker_drop_tx }));
    })
    .unwrap();
    let worker_tid = worker_tid_rx.recv_timeout(timeout).unwrap();
    assert_ne!(worker_tid, caller);
    assert_eq!(
        worker_drop_rx.recv_timeout(timeout).unwrap(),
        worker_tid,
        "task::spawn worker must drop DeferDrop inline without touching the full queue"
    );

    // A `task::serve` thread also drops `DeferDrop` directly on itself.
    let (serve_tx, serve_rx) = mpsc::channel();
    let (serve_tid_tx, serve_tid_rx) = mpsc::channel();
    let (serve_drop_tx, serve_drop_rx) = mpsc::channel();
    let q = queue.clone();
    crate::task::serve("defer-drop-serve-test", serve_rx, move |()| {
        serve_tid_tx.send(thread::current().id()).ok();
        drop(q.defer(DropSignal { tx: serve_drop_tx.clone() }));
        ControlFlow::Break(())
    })
    .unwrap();
    serve_tx.send(()).unwrap();
    let serve_tid = serve_tid_rx.recv_timeout(timeout).unwrap();
    assert_ne!(serve_tid, caller);
    assert_eq!(
        serve_drop_rx.recv_timeout(timeout).unwrap(),
        serve_tid,
        "task::serve thread must drop DeferDrop inline without touching the full queue"
    );

    release_tx.send(()).ok();
    assert_eq!(done1_rx.recv_timeout(timeout).unwrap(), drain_tid);
    assert_ne!(done2_rx.recv_timeout(timeout).unwrap(), caller);
}

#[test]
fn nested_defer_drop_and_panicking_drop_and_spawn_refusal_recover_cleanly() {
    let caller = thread::current().id();
    let timeout = Duration::from_secs(5);

    // Nested `DeferDrop<DeferDrop<T>>` drops cleanly on a single worker pass without deadlock.
    let queue = DropQueue::new(1);
    let (nested_tx, nested_rx) = mpsc::channel();
    let nested = queue.defer(queue.defer(DropSignal { tx: nested_tx }));
    drop(nested);
    assert_ne!(nested_rx.recv_timeout(timeout).unwrap(), caller);

    // A panicking destructor does not poison the queue or strand an item queued behind it.
    let panic_queue = DropQueue::new(2);
    struct PanicDrop;
    impl Drop for PanicDrop {
        fn drop(&mut self) {
            panic!("boom during deferred drop");
        }
    }
    drop(panic_queue.defer(PanicDrop));
    let (after_tx, after_rx) = mpsc::channel();
    drop(panic_queue.defer(DropSignal { tx: after_tx }));
    assert_ne!(
        after_rx.recv_timeout(timeout).unwrap(),
        caller,
        "queue must keep draining after a panicking drop"
    );

    // Spawn refusal falls back cleanly to synchronous inline drop on the caller without leaking,
    // and the queue remains usable once spawning succeeds again.
    let refused_queue = DropQueue::new(2);
    refused_queue.set_refuse_spawn(true);
    let (refused_tx, refused_rx) = mpsc::channel();
    drop(refused_queue.defer(DropSignal { tx: refused_tx }));
    assert_eq!(
        refused_rx.try_recv().unwrap(),
        caller,
        "spawn refusal must fall back to inline drop on caller"
    );

    refused_queue.set_refuse_spawn(false);
    let (recovered_tx, recovered_rx) = mpsc::channel();
    drop(refused_queue.defer(DropSignal { tx: recovered_tx }));
    assert_ne!(
        recovered_rx.recv_timeout(timeout).unwrap(),
        caller,
        "queue must offload again after spawn refusal clears"
    );
}
