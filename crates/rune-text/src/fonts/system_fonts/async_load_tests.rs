use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::ThreadId;
use std::time::Duration;

use rune_core::tok::TextStyle;

use crate::TextSystem;

use super::super::blobs;
use super::super::worker::OnDemandWorker;
use super::{FallbackResult, SlotLoadState};

static WORKER_TEST_LOCK: Mutex<()> = Mutex::new(());

fn bundled_font(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../rune/assets").join(name)
}

/// Sends the current thread's `ThreadId` on `tx` when the thread's TLS destructors run on exit.
fn arm_thread_exit_signal(tx: mpsc::Sender<ThreadId>) {
    struct ExitSignal(Option<(mpsc::Sender<ThreadId>, ThreadId)>);
    impl Drop for ExitSignal {
        fn drop(&mut self) {
            if let Some((tx, id)) = self.0.take() {
                tx.send(id).ok();
            }
        }
    }
    thread_local! {
        static SIGNAL: RefCell<Option<ExitSignal>> = const { RefCell::new(None) };
    }
    let id = std::thread::current().id();
    SIGNAL.with(|slot| {
        *slot.borrow_mut() = Some(ExitSignal(Some((tx, id))));
    });
}

fn run_boxed(job: Box<dyn FnOnce() + Send>) {
    job();
}

#[cfg(target_os = "linux")]
fn has_fallback_thread_in_proc() -> bool {
    let Ok(entries) = std::fs::read_dir("/proc/self/task") else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        if comm.trim().starts_with("rune-font-fallb") {
            return true;
        }
    }
    false
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = rune_core::time::now() + timeout;
    while rune_core::time::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    pred()
}

#[test]
fn default_text_system_keeps_async_fallbacks_disabled_for_deterministic_headless_runs() {
    let ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    assert!(!ts.async_fallbacks_enabled());
    assert!(!ts.async_fallbacks_ready());
    assert!(!ts.families_behind());
}

#[test]
fn async_fallback_arrival_registers_preloaded_blobs_bumps_epoch_and_clears_ready() {
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    ts.set_async_fallback_waker(Some(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    })));
    assert!(ts.async_fallbacks_enabled());
    assert!(!ts.async_fallbacks_ready());

    let mono_path = bundled_font("IBMPlexMono-Regular.ttf");
    let mono_blob = blobs::load_blob(&mono_path).expect("bundled IBMPlexMono-Regular.ttf");
    let epoch_before = ts.shaped_epoch;

    ts.fallbacks.async_load.push_for_test(FallbackResult::InstalledFamily {
        name: "IBM Plex Mono".to_owned(),
        entries: vec![(mono_path.clone(), mono_blob)],
    });

    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(ts.async_fallbacks_ready());
    assert!(ts.families_behind());

    let emit_before = ts.emit_key();
    assert!(ts.follow_async_fallbacks(), "first follow must register arrived faces and request relayout");
    assert_ne!(ts.shaped_epoch, epoch_before, "follow must invalidate shaped layouts");
    assert_ne!(ts.emit_key(), emit_before, "follow must advance emit_key so PaintKeep and grid caches invalidate");
    assert!(!ts.async_fallbacks_ready());
    assert!(ts.font_cx.collection.family_id("IBM Plex Mono").is_some());
    assert!(ts.font_files.contains_key(&mono_path));

    // Second follow with no new arrivals must be a no-op (no redraw loop).
    assert!(!ts.follow_async_fallbacks());
}

#[test]
fn empty_non_deferred_async_result_does_not_trigger_spurious_relayout() {
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    let epoch_before = ts.shaped_epoch;

    ts.fallbacks.async_load.push_for_test(FallbackResult::Cjk {
        entries: Vec::new(),
    });
    assert!(ts.async_fallbacks_ready());
    assert!(!ts.follow_async_fallbacks(), "empty CJK result adds no faces and needs no relayout");
    assert_eq!(ts.shaped_epoch, epoch_before);
    assert!(!ts.async_fallbacks_ready());
}

#[test]
fn slot_load_state_deduplicates_pending_dispatches() {
    let mut state = super::AsyncFallbacks::default();
    assert_eq!(state.math, SlotLoadState::Idle);
    assert!(state.mark_math_pending());
    assert!(state.math_pending());
    assert!(!state.mark_math_pending(), "second pending mark while in-flight must be ignored");
    state.mark_math_loaded();
    assert!(!state.math_pending());
    assert!(!state.mark_math_pending(), "loaded slot must not re-enter pending");
}

#[test]
fn async_fallback_worker_resolves_cjk_off_thread_and_wakes_caller() {
    if !super::super::system_fonts_enabled() {
        return;
    }
    let _guard = WORKER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let (tx, rx) = mpsc::channel();
    ts.set_async_fallback_waker(Some(Arc::new(move || {
        tx.send(()).ok();
    })));

    let style = TextStyle::new(14.0, 400.0);
    // Frame 0: uncached CJK dispatches off-thread and returns immediately without loading CJK files synchronously.
    let _ = ts.layout_rich("han \u{6F22}", &[], style, 1.0, None);

    // Wait for the background worker to finish and fire the wake callback.
    rx.recv_timeout(Duration::from_secs(5))
        .expect("background fallback worker must wake caller once CJK lookup finishes");
    assert!(ts.async_fallbacks_ready());

    let files_before = ts.font_files.len();
    let changed = ts.follow_async_fallbacks();
    // On hosts with a system CJK font, the fallback registers with zero extra wake loops;
    // on minimal containers with no CJK font installed, changed may be false.
    if changed {
        assert!(ts.font_files.len() >= files_before);
    }
    assert!(!ts.async_fallbacks_ready());

    // Frame 1: laying out the same CJK text must not re-dispatch a second background job.
    let _ = ts.layout_rich("han \u{6F22}", &[], style, 1.0, None);
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err(), "already-loaded CJK must not re-dispatch");
}

#[test]
fn on_demand_worker_exits_when_queue_empties_and_respawns_for_later_work() {
    static WORKER: OnDemandWorker<Box<dyn FnOnce() + Send>> = OnDemandWorker::new("rune-fb-exit");
    let (done_tx, done_rx) = mpsc::channel();
    let (exit_tx, exit_rx) = mpsc::channel();

    let done1 = done_tx.clone();
    let exit1 = exit_tx.clone();
    assert!(WORKER.enqueue(
        Box::new(move || {
            arm_thread_exit_signal(exit1);
            done1.send(std::thread::current().id()).ok();
        }),
        run_boxed,
    ));

    let tid1 = done_rx.recv_timeout(Duration::from_secs(2)).expect("first job must run");
    let exited1 = exit_rx.recv_timeout(Duration::from_secs(2)).expect("worker thread must exit when idle");
    assert_eq!(exited1, tid1);
    assert!(!WORKER.is_running());

    assert!(WORKER.enqueue(
        Box::new(move || {
            arm_thread_exit_signal(exit_tx);
            done_tx.send(std::thread::current().id()).ok();
        }),
        run_boxed,
    ));

    let tid2 = done_rx.recv_timeout(Duration::from_secs(2)).expect("second job must respawn worker");
    assert_ne!(tid2, tid1, "second job after exit must run on a freshly spawned worker thread");
    let exited2 = exit_rx.recv_timeout(Duration::from_secs(2)).expect("respawned worker must exit when idle");
    assert_eq!(exited2, tid2);
    assert!(!WORKER.is_running());
}

#[test]
fn on_demand_worker_drains_burst_on_single_thread_in_fifo_order() {
    static WORKER: OnDemandWorker<Box<dyn FnOnce() + Send>> = OnDemandWorker::new("rune-fb-burst");
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (order_tx, order_rx) = mpsc::channel();
    let (exit_tx, exit_rx) = mpsc::channel();

    let o1 = order_tx.clone();
    assert!(WORKER.enqueue(
        Box::new(move || {
            arm_thread_exit_signal(exit_tx);
            started_tx.send(()).ok();
            release_rx.recv_timeout(Duration::from_secs(2)).ok();
            o1.send((1usize, std::thread::current().id())).ok();
        }),
        run_boxed,
    ));

    started_rx.recv_timeout(Duration::from_secs(2)).expect("first burst job must start");
    let o2 = order_tx.clone();
    assert!(WORKER.enqueue(
        Box::new(move || {
            o2.send((2usize, std::thread::current().id())).ok();
        }),
        run_boxed,
    ));
    assert!(WORKER.enqueue(
        Box::new(move || {
            order_tx.send((3usize, std::thread::current().id())).ok();
        }),
        run_boxed,
    ));
    release_tx.send(()).ok();

    let mut results = Vec::new();
    for _ in 0..3 {
        results.push(order_rx.recv_timeout(Duration::from_secs(2)).expect("burst job must finish"));
    }
    assert_eq!(results.iter().map(|(n, _)| *n).collect::<Vec<_>>(), vec![1, 2, 3]);
    let tid = results[0].1;
    assert!(results.iter().all(|(_, id)| *id == tid), "burst jobs must share one worker thread");

    let exited = exit_rx.recv_timeout(Duration::from_secs(2)).expect("worker must exit after draining burst");
    assert_eq!(exited, tid);
    assert!(!WORKER.is_running());
}

#[test]
fn on_demand_worker_recovers_after_panic_with_empty_queue() {
    static WORKER: OnDemandWorker<Box<dyn FnOnce() + Send>> = OnDemandWorker::new("rune-fb-panic");
    let (exit_tx, exit_rx) = mpsc::channel();

    let exit1 = exit_tx.clone();
    assert!(WORKER.enqueue(
        Box::new(move || {
            arm_thread_exit_signal(exit1);
            panic!("simulated fallback job panic");
        }),
        run_boxed,
    ));

    let panicked_tid = exit_rx.recv_timeout(Duration::from_secs(2)).expect("panicking worker must unwind and exit");
    assert!(!WORKER.is_running(), "drop guard must clear running flag after panic");

    let (done_tx, done_rx) = mpsc::channel();
    assert!(WORKER.enqueue(
        Box::new(move || {
            arm_thread_exit_signal(exit_tx);
            done_tx.send(std::thread::current().id()).ok();
        }),
        run_boxed,
    ));

    let recovered_tid = done_rx.recv_timeout(Duration::from_secs(2)).expect("next job after panic must run");
    assert_ne!(recovered_tid, panicked_tid);
    let exited = exit_rx.recv_timeout(Duration::from_secs(2)).expect("replacement worker must exit when idle");
    assert_eq!(exited, recovered_tid);
    assert!(!WORKER.is_running());
}

#[test]
fn on_demand_worker_hands_off_remaining_queued_jobs_when_a_job_panics() {
    static WORKER: OnDemandWorker<Box<dyn FnOnce() + Send>> = OnDemandWorker::new("rune-fb-handoff");
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let (exit_tx, exit_rx) = mpsc::channel();

    assert!(WORKER.enqueue(
        Box::new(move || {
            started_tx.send(std::thread::current().id()).ok();
            release_rx.recv_timeout(Duration::from_secs(2)).ok();
            panic!("simulated panic with queued follow-up");
        }),
        run_boxed,
    ));

    let panicked_tid = started_rx.recv_timeout(Duration::from_secs(2)).expect("first job must start");
    assert!(WORKER.enqueue(
        Box::new(move || {
            arm_thread_exit_signal(exit_tx);
            done_tx.send(std::thread::current().id()).ok();
        }),
        run_boxed,
    ));
    release_tx.send(()).ok();

    let follow_tid = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("queued job behind panicking job must still run on a replacement worker");
    assert_ne!(follow_tid, panicked_tid);
    let exited = exit_rx.recv_timeout(Duration::from_secs(2)).expect("replacement worker must exit when idle");
    assert_eq!(exited, follow_tid);
    assert!(!WORKER.is_running());
}

#[test]
fn fallback_worker_exits_after_idle_and_respawns_for_next_request() {
    if !super::super::system_fonts_enabled() {
        return;
    }
    let _guard = WORKER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let (tx, rx) = mpsc::channel();
    ts.set_async_fallback_waker(Some(Arc::new(move || {
        tx.send(()).ok();
    })));

    ts.load_installed_maybe_async("RuneNonExistentFallbackProbeA", false);
    rx.recv_timeout(Duration::from_secs(5))
        .expect("first fallback probe must wake caller");
    let _ = ts.follow_async_fallbacks();

    assert!(
        wait_until(Duration::from_secs(2), || !super::fallback_worker_running()),
        "rune-font-fallback worker must clear running once its queue drains"
    );
    #[cfg(target_os = "linux")]
    assert!(
        wait_until(Duration::from_secs(2), || !has_fallback_thread_in_proc()),
        "rune-font-fallback thread must exit from /proc/self/task once idle"
    );

    ts.load_installed_maybe_async("RuneNonExistentFallbackProbeB", false);
    rx.recv_timeout(Duration::from_secs(5))
        .expect("second fallback probe must respawn worker and wake caller");
    let _ = ts.follow_async_fallbacks();

    assert!(
        wait_until(Duration::from_secs(2), || !super::fallback_worker_running()),
        "respawned rune-font-fallback worker must exit again once idle"
    );
    #[cfg(target_os = "linux")]
    assert!(
        wait_until(Duration::from_secs(2), || !has_fallback_thread_in_proc()),
        "respawned rune-font-fallback thread must exit from /proc/self/task once idle"
    );
}
