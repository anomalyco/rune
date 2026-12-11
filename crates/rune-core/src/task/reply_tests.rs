use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

fn counting_waker() -> (Waker, Arc<AtomicUsize>, mpsc::Receiver<()>) {
    let count = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel();
    let count_clone = Arc::clone(&count);
    let waker: Waker = Arc::new(move || {
        count_clone.fetch_add(1, Ordering::SeqCst);
        tx.send(()).ok();
    });
    (waker, count, rx)
}

struct DropSignal {
    dropped: Arc<AtomicBool>,
    done: mpsc::Sender<()>,
}

impl Drop for DropSignal {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
        self.done.send(()).ok();
    }
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = crate::time::now() + timeout;
    while !pred() {
        if crate::time::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

#[test]
fn live_handle_tracks_pending_wakes_and_takes_once() {
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let (waker, wakes, woke_rx) = counting_waker();

    let mut reply = spawn_reply("reply-live", Some(waker), move || {
        gate_rx.recv().ok();
        42u32
    })
    .expect("spawn reply job");

    assert!(reply.is_pending());
    assert_eq!(reply.take(), None);
    assert!(reply.is_pending());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    gate_tx.send(()).expect("release job gate");
    woke_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("waker should fire on completion");

    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(!reply.is_pending());
    assert_eq!(reply.take(), Some(Ok(42)));
    assert!(!reply.is_pending());
    assert_eq!(reply.take(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn dropped_handle_before_start_still_runs_job_without_waking() {
    let (start_tx, start_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let (drop_tx, drop_rx) = mpsc::channel::<()>();
    let ran = Arc::new(AtomicBool::new(false));
    let result_dropped = Arc::new(AtomicBool::new(false));
    let (waker, wakes, _woke_rx) = counting_waker();

    let ran_clone = Arc::clone(&ran);
    let result_dropped_clone = Arc::clone(&result_dropped);
    let reply = spawn_reply("reply-dropped-before-start", Some(waker), move || {
        start_rx.recv().ok();
        ran_clone.store(true, Ordering::SeqCst);
        done_tx.send(()).ok();
        DropSignal {
            dropped: result_dropped_clone,
            done: drop_tx,
        }
    })
    .expect("spawn reply job");

    assert!(reply.is_pending());
    drop(reply);

    start_tx.send(()).expect("release job after dropping handle");
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("job should still run to completion");
    drop_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("discarded result should be dropped");

    assert!(ran.load(Ordering::SeqCst));
    assert!(result_dropped.load(Ordering::SeqCst));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn panicking_job_delivers_panicked_error_and_wakes_live_handle() {
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let (waker, wakes, woke_rx) = counting_waker();

    let mut reply: Reply<u32> = spawn_reply("reply-panic", Some(waker), move || {
        gate_rx.recv().ok();
        panic!("intentional spawn_reply test panic");
    })
    .expect("spawn panicking reply job");

    assert!(reply.is_pending());
    gate_tx.send(()).expect("release panicking job");
    woke_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("waker should fire when job panics");

    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(!reply.is_pending());
    assert_eq!(reply.take(), Some(Err(ReplyError::Panicked)));
    assert!(!reply.is_pending());
    assert_eq!(reply.take(), None);
}

#[test]
fn panicking_job_with_dropped_handle_does_not_wake() {
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let (drop_tx, drop_rx) = mpsc::channel::<()>();
    let unwound = Arc::new(AtomicBool::new(false));
    let (waker, wakes, _woke_rx) = counting_waker();

    let unwound_clone = Arc::clone(&unwound);
    let reply: Reply<u32> = spawn_reply("reply-panic-dropped", Some(waker), move || {
        let _guard = DropSignal {
            dropped: unwound_clone,
            done: drop_tx,
        };
        gate_rx.recv().ok();
        panic!("intentional dropped-handle test panic");
    })
    .expect("spawn panicking reply job");

    drop(reply);
    gate_tx.send(()).expect("release panicking job");
    drop_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("panicking job should unwind cleanly");

    assert!(unwound.load(Ordering::SeqCst));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn dropped_handle_after_completion_discards_untaken_result() {
    let (drop_tx, drop_rx) = mpsc::channel::<()>();
    let result_dropped = Arc::new(AtomicBool::new(false));
    let (waker, _wakes, woke_rx) = counting_waker();

    let result_dropped_clone = Arc::clone(&result_dropped);
    let reply = spawn_reply("reply-untaken-drop", Some(waker), move || DropSignal {
        dropped: result_dropped_clone,
        done: drop_tx,
    })
    .expect("spawn reply job");

    woke_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("waker should fire on completion");
    assert!(!reply.is_pending());
    assert!(!result_dropped.load(Ordering::SeqCst));

    drop(reply);
    drop_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("dropping handle should drop untaken result");
    assert!(result_dropped.load(Ordering::SeqCst));
}

#[test]
fn spawn_reply_without_waker_still_delivers_result() {
    let mut reply = spawn_reply("reply-no-waker", None, || String::from("ok"))
        .expect("spawn reply job without waker");

    assert!(
        wait_until(Duration::from_secs(5), || !reply.is_pending()),
        "reply should settle without a waker",
    );
    assert_eq!(reply.take(), Some(Ok(String::from("ok"))));
    assert_eq!(reply.take(), None);
}

#[test]
fn dropped_job_guard_reports_disconnected_only_after_submission() {
    // Post-submission disconnect wakes and reports `ReplyError::Disconnected`.
    let (waker, wakes, _rx) = counting_waker();
    let inner = Arc::new(Mutex::new(Slot::<u32> {
        state: State::Pending,
        submitted: true,
        wake: Some(waker),
    }));
    let mut reply = Reply {
        inner: Arc::clone(&inner),
    };
    let guard = JobGuard {
        inner,
        delivered: false,
    };
    assert!(reply.is_pending());
    drop(guard);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(!reply.is_pending());
    assert_eq!(reply.take(), Some(Err(ReplyError::Disconnected)));
    assert_eq!(reply.take(), None);

    // Pre-submission drop (failed `spawn`) must not invoke the waker.
    let (waker, wakes, _rx) = counting_waker();
    let inner = Arc::new(Mutex::new(Slot::<u32> {
        state: State::Pending,
        submitted: false,
        wake: Some(waker),
    }));
    let guard = JobGuard {
        inner,
        delivered: false,
    };
    drop(guard);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn reply_error_traits_and_reply_debug_and_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    fn assert_error<E: std::error::Error + fmt::Display + fmt::Debug + PartialEq + Eq>() {}

    assert_send_sync::<Reply<std::cell::Cell<u32>>>();
    assert_send_sync::<ReplyError>();
    assert_error::<ReplyError>();

    assert_ne!(ReplyError::Panicked, ReplyError::Disconnected);
    assert!(!ReplyError::Panicked.to_string().is_empty());
    assert!(!ReplyError::Disconnected.to_string().is_empty());

    struct NotDebug;
    let ready = Reply {
        inner: Arc::new(Mutex::new(Slot {
            state: State::Ready(Ok(NotDebug)),
            submitted: true,
            wake: None,
        })),
    };
    let formatted = format!("{ready:?}");
    assert!(formatted.contains("Reply"));
    assert!(formatted.contains("pending: false"));

    let pending = Reply {
        inner: Arc::new(Mutex::new(Slot::<u32> {
            state: State::Pending,
            submitted: true,
            wake: None,
        })),
    };
    assert!(format!("{pending:?}").contains("pending: true"));
}
