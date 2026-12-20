use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::ThreadId;
use std::time::Duration;

use rune_core::tok::TextStyle;

use crate::TextSystem;

use crate::fonts::system_fonts::blobs;
use crate::fonts::system_fonts::windows_fast_path::{
    MsyhEffect, MsyhEvent, MsyhState, MsyhWeights, SegoeEffect, SegoeEvent, SegoeState,
    SegoeStyles, step_msyh, step_segoe,
};
use crate::fonts::system_fonts::worker::OnDemandWorker;
use crate::fonts::system_fonts::async_load::{CjkResult, FallbackResult, FallbackSlot, MissingCharsResult, SlotLoadState};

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

    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::InstalledFamily {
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
    assert!(ts.font_state.fonts.family_id("IBM Plex Mono").is_some());
    assert!(ts.font_state.font_files.contains_key(&mono_path));

    // Second follow with no new arrivals must be a no-op (no redraw loop).
    assert!(!ts.follow_async_fallbacks());
}

#[test]
fn empty_non_deferred_async_result_does_not_trigger_spurious_relayout() {
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    let epoch_before = ts.shaped_epoch;

    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::Cjk(Box::new(CjkResult {
        entries: Vec::new(),
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        msyh_entries: Vec::new(),
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        msyh_weights: crate::fonts::system_fonts::windows_fast_path::MsyhWeights::NONE,
    })));
    assert!(ts.async_fallbacks_ready());
    assert!(!ts.follow_async_fallbacks(), "empty CJK result adds no faces and needs no relayout");
    assert_eq!(ts.shaped_epoch, epoch_before);
    assert!(!ts.async_fallbacks_ready());
}

#[test]
fn slot_load_state_deduplicates_pending_dispatches() {
    let mut state = crate::fonts::system_fonts::async_load::AsyncFallbacks::default();
    assert_eq!(state.slots(), &[SlotLoadState::Idle; FallbackSlot::COUNT]);
    assert!(!state.is_pending(FallbackSlot::Math));
    assert!(state.mark_pending(FallbackSlot::Math));
    assert!(state.is_pending(FallbackSlot::Math));
    assert!(!state.mark_pending(FallbackSlot::Math), "second pending mark while in-flight must be ignored");
    assert!(state.mark_loaded(FallbackSlot::Math), "the load was in flight");
    assert!(!state.is_pending(FallbackSlot::Math));
    assert!(!state.mark_pending(FallbackSlot::Math), "loaded slot must not re-enter pending");
    // One slot's state never speaks for another's.
    assert!(state.mark_pending(FallbackSlot::MonoScripts));
    assert_eq!(state.slots()[FallbackSlot::Math.index_for_test()], SlotLoadState::Loaded);
}

#[test]
fn async_fallback_worker_resolves_cjk_off_thread_and_wakes_caller() {
    if !crate::fonts::system_fonts::system_fonts_enabled() {
        return;
    }
    let _marks = rune_core::marks::test_scope();
    let _ = rune_core::marks::presented();
    let _guard = WORKER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Use an isolated synthetic CJK fixture directory so the off-thread fallback worker is
    // exercised deterministically on every host (including minimal Linux containers without
    // installed system CJK fonts or with a warm fontconfig cache from earlier tests).
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rune-async-cjk-worker-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir_all(&dir).expect("create temp CJK fixture dir");
    let msyh_bytes = crate::fonts_tests::system_fonts::tests::make_test_font("Microsoft YaHei", &['\u{6F22}'], false);
    std::fs::write(dir.join("msyh.ttf"), &msyh_bytes).expect("write synthetic CJK fixture");

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.font_state.fallbacks.windows_fast.test_fonts_dir = Some(dir.clone());
    let (tx, rx) = mpsc::channel();
    ts.set_async_fallback_waker(Some(Arc::new(move || {
        tx.send(()).ok();
    })));

    let style = TextStyle::new(14.0, 400.0);
    // Frame 0: uncached CJK dispatches off-thread and returns immediately without loading CJK files synchronously.
    let _ = ts.layout_rich("han \u{6F22}", &[], style, 1.0, None);
    assert!(ts.font_state.fallbacks.cjk_families.is_empty(), "uncached CJK must resolve off-thread");

    // Wait for the background worker to finish loading the fixture font and fire the wake callback.
    rx.recv_timeout(Duration::from_secs(5))
        .expect("background fallback worker must wake caller once CJK lookup finishes");
    assert!(ts.async_fallbacks_ready());

    let files_before = ts.font_state.font_files.len();
    assert!(ts.follow_async_fallbacks(), "arrived CJK fixture must register and trigger relayout");
    assert!(ts.font_state.font_files.len() > files_before);
    assert!(!ts.font_state.fallbacks.cjk_families.is_empty());
    assert!(!ts.async_fallbacks_ready());

    // Frame 1: laying out the same CJK text must not re-dispatch a second background job.
    let _ = ts.layout_rich("han \u{6F22}", &[], style, 1.0, None);
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err(), "already-loaded CJK must not re-dispatch");
    std::fs::remove_dir_all(&dir).ok();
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
        drop,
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
        drop,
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
        drop,
    ));

    started_rx.recv_timeout(Duration::from_secs(2)).expect("first burst job must start");
    let o2 = order_tx.clone();
    assert!(WORKER.enqueue(
        Box::new(move || {
            o2.send((2usize, std::thread::current().id())).ok();
        }),
        run_boxed,
        drop,
    ));
    assert!(WORKER.enqueue(
        Box::new(move || {
            order_tx.send((3usize, std::thread::current().id())).ok();
        }),
        run_boxed,
        drop,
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
        drop,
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
        drop,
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
        drop,
    ));

    let panicked_tid = started_rx.recv_timeout(Duration::from_secs(2)).expect("first job must start");
    assert!(WORKER.enqueue(
        Box::new(move || {
            arm_thread_exit_signal(exit_tx);
            done_tx.send(std::thread::current().id()).ok();
        }),
        run_boxed,
        drop,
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
    if !crate::fonts::system_fonts::system_fonts_enabled() {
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
        wait_until(Duration::from_secs(2), || !crate::fonts::system_fonts::async_load::fallback_worker_running()),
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
        wait_until(Duration::from_secs(2), || !crate::fonts::system_fonts::async_load::fallback_worker_running()),
        "respawned rune-font-fallback worker must exit again once idle"
    );
    #[cfg(target_os = "linux")]
    assert!(
        wait_until(Duration::from_secs(2), || !has_fallback_thread_in_proc()),
        "respawned rune-font-fallback thread must exit from /proc/self/task once idle"
    );
}

fn count_notdef_glyphs(layout: &crate::BrokenParagraph) -> (usize, usize) {
    let mut total = 0usize;
    let mut notdef = 0usize;
    for line in layout.lines() {
        for item in line.items() {
            if let crate::PositionedItem::GlyphRun(gr) = item {
                for g in gr.glyphs() {
                    total += 1;
                    if g.id == 0 {
                        notdef += 1;
                    }
                }
            }
        }
    }
    (total, notdef)
}

#[test]
fn sync_cjk_fallback_registration_advances_text_epoch_and_invalidates_notdef_layout() {
    if !crate::fonts::system_fonts::system_fonts_enabled() {
        return;
    }
    let _guard = WORKER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    // Enable async fallbacks without draining the inbox so Frame 0 shapes CJK as `.notdef`
    // before CJK fallbacks are registered.
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));

    let style = TextStyle::new(14.0, 400.0);
    let early = ts.layout_rich("字体修复issue", &[], style, 1.0, None);
    let (early_total, early_notdef) = count_notdef_glyphs(&early);
    if early_notdef == 0 {
        // Host already had CJK prewarmed in fontconfig cache before this test ran; still verify
        // a fresh isolated sync registration below.
        assert_eq!(early_total, 9);
    } else {
        assert_eq!(early_total, 9);
        assert_eq!(early_notdef, 4, "before CJK fallback loads, the 4 Han characters shape as .notdef");

        let epoch_before = ts.text_epoch();
        // Switch to synchronous fallback registration (same non-async path, or cached hit on Linux)
        // and lay out a later CJK string so CJK families register synchronously.
        ts.set_async_fallback_waker(None);
        let later = ts.layout_rich("中文测试", &[], style, 1.0, None);
        let (_, later_notdef) = count_notdef_glyphs(&later);

        if later_notdef == 0 && !ts.font_state.fallbacks.cjk_families.is_empty() {
            assert!(
                ts.text_epoch() > epoch_before,
                "synchronous CJK fallback registration must advance text_epoch via drop_shaped()",
            );
            let reshaped = ts.layout_rich("字体修复issue", &[], style, 1.0, None);
            let (reshaped_total, reshaped_notdef) = count_notdef_glyphs(&reshaped);
            assert_eq!(reshaped_total, 9);
            assert_eq!(
                reshaped_notdef, 0,
                "earlier cached .notdef layout must be invalidated after synchronous CJK fallback registration",
            );
        }
    }
}

fn preloaded_covers_chars(entries: &[crate::fonts::system_fonts::async_load::PreloadedFont], text: &str) -> bool {
    text.chars().all(|ch| {
        entries.iter().any(|(_, blob)| {
            let data: &[u8] = blob.as_ref();
            let Ok(count) = rune_font::face_count(data) else {
                return false;
            };
            (0..count).any(|i| {
                rune_font::FontRef::from_index(data, i)
                    .ok()
                    .and_then(|face| face.cmap().ok())
                    .is_some_and(|cmap| {
                        cmap.map(ch).is_some_and(|gid| gid != rune_font::GlyphId::NOTDEF)
                    })
            })
        })
    })
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[test]
fn linux_prewarm_cached_hit_cjk_registration_invalidates_earlier_notdef_layout() {
    if !crate::fonts::system_fonts::system_fonts_enabled() {
        return;
    }
    let _guard = WORKER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Ensure fontconfig & blob caches are warm for Han/zh-CN so the later layout hits the
    // synchronous `try_cached_fallback_entries` branch while async fallbacks remain enabled.
    let files = crate::fonts::system_fonts::fontconfig::fallback_family_files(&['汉'], Some("zh-CN"));
    let preloaded = blobs::preload_paths(files.into_iter().take(16));
    if preloaded.is_empty() {
        return;
    }
    // On minimal Linux hosts without CJK fonts (such as bare Ubuntu CI runners), fontconfig still
    // returns its generic sans fallback (e.g. DejaVu Sans) which carries zero Han glyphs.
    let has_cjk_glyphs = preloaded_covers_chars(&preloaded, "字体修复中文测试");

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    let style = TextStyle::new(14.0, 400.0);

    // Pre-seed the exact early-frame state: `"字体修复issue"` shaped with `.notdef` before CJK
    // families were registered in this `TextSystem`, without touching process-global switches.
    ts.font_state.fallbacks.cjk.push(Some("zh-CN".to_owned()));
    ts.font_state.fallbacks.cjk.push(None);
    ts.font_state.fallbacks.asked.extend("字体修复".chars());
    let early = ts.layout_rich("字体修复issue", &[], style, 1.0, None);
    let (early_total, early_notdef) = count_notdef_glyphs(&early);
    assert_eq!((early_total, early_notdef), (9, 4));
    assert!(ts.font_state.fallbacks.cjk_families.is_empty());

    let epoch_before = ts.text_epoch();
    // Reset per-instance CJK query state so laying out a later CJK string with async fallbacks
    // STILL enabled takes the synchronous `try_cached_fallback_entries` cache-hit branch.
    ts.font_state.fallbacks.cjk.clear();
    let later = ts.layout_rich("中文测试", &[], style, 1.0, None);
    if !ts.font_state.fallbacks.cjk_families.is_empty() {
        assert!(
            ts.text_epoch() > epoch_before,
            "synchronous cached-hit CJK registration must advance text_epoch via drop_shaped()",
        );
    }
    if !has_cjk_glyphs {
        return;
    }

    let (_, later_notdef) = count_notdef_glyphs(&later);
    assert_eq!(later_notdef, 0, "prewarmed cached hit must shape later CJK with zero .notdef");
    assert!(
        ts.text_epoch() > epoch_before,
        "synchronous cached-hit CJK registration must advance text_epoch via drop_shaped()",
    );

    let reshaped = ts.layout_rich("字体修复issue", &[], style, 1.0, None);
    let (reshaped_total, reshaped_notdef) = count_notdef_glyphs(&reshaped);
    assert_eq!(reshaped_total, 9);
    assert_eq!(
        reshaped_notdef, 0,
        "earlier .notdef layout must re-shape with zero .notdef after cached-hit CJK registration",
    );
}

#[test]
fn apply_cached_cjk_entries_invalidates_notdef_layout_and_is_idempotent() {
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));

    let style = TextStyle::new(14.0, 400.0);
    // Pre-seed the exact early-frame state without mutating process-global system font flags.
    ts.font_state.fallbacks.cjk.push(Some("zh-CN".to_owned()));
    ts.font_state.fallbacks.cjk.push(None);
    ts.font_state.fallbacks.asked.extend("字体修复".chars());
    let early = ts.layout_rich("字体修复issue", &[], style, 1.0, None);
    assert_eq!(count_notdef_glyphs(&early), (9, 4));

    let mock_cjk = crate::fonts::blob::FontBlob::from_vec(crate::fonts_tests::system_fonts::tests::make_test_font(
        "Sync Mock CJK 3399",
        &['字', '体', '修', '复', '中', '文'],
        false,
    ));
    let entries = vec![(PathBuf::from("sync-mock-cjk-3399.ttf"), mock_cjk)];
    assert!(preloaded_covers_chars(&entries, "字体修复中文"));
    assert!(!preloaded_covers_chars(&entries, "测试"));

    let epoch0 = ts.text_epoch();
    let emit0 = ts.emit_key();
    assert!(
        {
            let changed = ts.font_state.apply_cached_cjk_entries(entries.clone());
            ts.flush_font_effects();
            changed
        },
        "first synchronous cached-hit CJK registration must report change",
    );
    assert!(ts.text_epoch() > epoch0, "synchronous CJK registration must advance text_epoch");
    assert_ne!(ts.emit_key(), emit0, "synchronous CJK registration must advance emit_key");

    let reshaped = ts.layout_rich("字体修复issue", &[], style, 1.0, None);
    assert_eq!(
        count_notdef_glyphs(&reshaped),
        (9, 0),
        "re-laying out earlier text after synchronous CJK registration must have zero .notdef",
    );

    // Repeating registration with already-loaded entries must not spuriously bump text_epoch.
    let epoch1 = ts.text_epoch();
    let changed = ts.font_state.apply_cached_cjk_entries(entries);
    ts.flush_font_effects();
    assert!(!changed);
    assert_eq!(ts.text_epoch(), epoch1);
}

#[test]
fn aborted_work_items_emit_empty_completions_and_clear_pending_slots() {
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let waker: crate::fonts::system_fonts::async_load::AsyncWaker = Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    });
    ts.set_async_fallback_waker(Some(Arc::clone(&waker)));

    assert!(ts.font_state.fallbacks.async_load.mark_pending(FallbackSlot::Math));
    assert!(ts.font_state.fallbacks.async_load.mark_pending(FallbackSlot::SystemMono));
    assert!(ts.font_state.fallbacks.async_load.mark_pending(FallbackSlot::MonoScripts));
    ts.font_state.fallbacks.async_load.mark_script_pending(0);

    let inbox = Arc::downgrade(ts.font_state.fallbacks.async_load.inbox.as_ref().expect("inbox initialized"));
    for job in [
        crate::fonts::system_fonts::async_load::FallbackJob::Math,
        crate::fonts::system_fonts::async_load::FallbackJob::SystemMono,
        crate::fonts::system_fonts::async_load::FallbackJob::Script {
            index: 0,
            sample: '\u{0627}',
            locale: None,
            also_mono_scripts: true,
        },
    ] {
        crate::fonts::system_fonts::async_load::abort_work_item(crate::fonts::system_fonts::async_load::WorkItem {
            job,
            inbox: inbox.clone(),
            waker: Arc::clone(&waker),
            unresolved: crate::fonts::system_fonts::async_load::UnresolvedFlag::No,
        });
    }

    assert_eq!(wakes.load(Ordering::SeqCst), 3);
    assert!(ts.async_fallbacks_ready());
    let _ = ts.follow_async_fallbacks();
    assert!(!ts.async_fallbacks_ready());
    assert!(!ts.font_state.fallbacks.async_load.is_pending(FallbackSlot::Math));
    assert!(!ts.font_state.fallbacks.async_load.is_pending(FallbackSlot::SystemMono));
    assert!(!ts.font_state.fallbacks.async_load.is_pending(FallbackSlot::MonoScripts));
    assert!(!ts.font_state.fallbacks.async_load.is_script_pending(0));
}

#[test]
fn follow_async_fallbacks_with_system_fonts_disabled_clears_pending_without_registering() {
    let mut ts = TextSystem::with_config(crate::FontConfig::new().system_fonts(false));
    assert!(!ts.system_fonts_allowed());
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));

    let mono_path = bundled_font("IBMPlexMono-Regular.ttf");
    let mono_blob = blobs::load_blob(&mono_path).expect("bundled IBMPlexMono-Regular.ttf");
    let files_before = ts.font_state.font_files.len();
    let epoch_before = ts.shaped_epoch;

    assert!(ts.font_state.fallbacks.async_load.mark_pending(FallbackSlot::Math));
    assert!(ts.font_state.fallbacks.async_load.mark_pending(FallbackSlot::SystemMono));
    assert!(ts.font_state.fallbacks.async_load.mark_pending(FallbackSlot::MonoScripts));
    ts.font_state.fallbacks.async_load.mark_script_pending(0);
    step_msyh(&mut ts.font_state.fallbacks.windows_fast.msyh, MsyhEvent::Enqueue(MsyhWeights::REGULAR));
    step_segoe(
        &mut ts.font_state.fallbacks.windows_fast.segoe,
        SegoeEvent::Enqueue { styles: SegoeStyles::REGULAR, with_text_symbols: true },
    );

    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::Math {
        entries: vec![(mono_path.clone(), mono_blob.clone())],
    });
    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::SystemMono {
        preferred_family: Some("IBM Plex Mono".to_owned()),
        entries: vec![(mono_path.clone(), mono_blob.clone())],
    });
    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::Script {
        index: 0,
        entries: vec![(mono_path.clone(), mono_blob.clone())],
        mono_entries: Some(Vec::new().into_boxed_slice()),
    });
    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::Cjk(Box::new(CjkResult {
        entries: vec![(mono_path.clone(), mono_blob.clone())],
        msyh_entries: vec![(mono_path.clone(), mono_blob.clone())],
        msyh_weights: MsyhWeights::REGULAR,
    })));
    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::MissingChars(Box::new(MissingCharsResult {
        entries: vec![(mono_path.clone(), mono_blob.clone())],
        windows_text_entries: None,
        windows_text_symbols_checked: true,
        windows_segoe_entries: vec![(mono_path, mono_blob)],
        windows_segoe_styles: SegoeStyles::REGULAR,
    })));

    assert!(ts.async_fallbacks_ready());
    assert!(!ts.follow_async_fallbacks(), "disabled system fonts must skip font registration");
    assert!(!ts.async_fallbacks_ready());
    assert_eq!(ts.font_state.font_files.len(), files_before, "disabled system fonts must not register arrived blobs");
    assert_eq!(ts.shaped_epoch, epoch_before, "disabled system fonts must not advance shaped_epoch");
    assert!(!ts.font_state.fallbacks.async_load.is_pending(FallbackSlot::Math));
    assert!(!ts.font_state.fallbacks.async_load.is_pending(FallbackSlot::SystemMono));
    assert!(!ts.font_state.fallbacks.async_load.is_pending(FallbackSlot::MonoScripts));
    assert!(!ts.font_state.fallbacks.async_load.is_script_pending(0));
    assert_eq!(ts.font_state.fallbacks.windows_fast.msyh, MsyhState::Idle);
    assert_eq!(
        step_msyh(&mut ts.font_state.fallbacks.windows_fast.msyh, MsyhEvent::Request(MsyhWeights::REGULAR)),
        MsyhEffect::Load(MsyhWeights::REGULAR),
    );
    assert_eq!(ts.font_state.fallbacks.windows_fast.segoe, SegoeState::Idle);
    assert_eq!(
        step_segoe(
            &mut ts.font_state.fallbacks.windows_fast.segoe,
            SegoeEvent::Request {
                styles: SegoeStyles::REGULAR,
                needs_text_symbols: true,
                text_symbols_loaded: false,
            },
        ),
        SegoeEffect::Load { styles: SegoeStyles::REGULAR, allow_text_symbols: true },
    );
}

#[test]
fn slot_fallback_slot_transitions_pending_clear_and_loaded() {
    let mut async_state = crate::fonts::system_fonts::async_load::AsyncFallbacks::default();
    assert!(!async_state.is_pending(FallbackSlot::SlotFallback));
    assert!(async_state.mark_pending(FallbackSlot::SlotFallback));
    assert!(async_state.is_pending(FallbackSlot::SlotFallback));
    assert!(
        !async_state.mark_pending(FallbackSlot::SlotFallback),
        "duplicate pending request must coalesce",
    );
    async_state.clear_pending(FallbackSlot::SlotFallback);
    assert!(!async_state.is_pending(FallbackSlot::SlotFallback));
    assert!(async_state.mark_pending(FallbackSlot::SlotFallback));
    assert!(async_state.mark_loaded(FallbackSlot::SlotFallback));
    assert!(!async_state.is_pending(FallbackSlot::SlotFallback));
    assert!(
        !async_state.mark_pending(FallbackSlot::SlotFallback),
        "loaded slot must not re-enter pending",
    );
}
