use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Barrier, OnceLock, mpsc};
use std::time::Duration;

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection as Collection;

use crate::fonts::system_fonts::warm::WarmSlot;

#[test]
fn warm_slot_shares_single_instance_across_threads() {
    static SLOT: WarmSlot<usize> = WarmSlot::new();
    static INITS: AtomicUsize = AtomicUsize::new(0);

    fn init() -> usize {
        INITS.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(20));
        42
    }

    let barrier = std::sync::Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let b = barrier.clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            SLOT.with(init, |val| {
                *val += 1;
                *val
            })
        }));
    }

    let mut seen: Vec<usize> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    seen.sort_unstable();
    assert_eq!(INITS.load(Ordering::SeqCst), 1, "init must run exactly once across all threads");
    assert_eq!(seen, vec![43, 44, 45, 46], "all threads must observe mutations to the shared instance");
}

#[test]
fn warm_slot_prewarm_is_nonblocking_and_coalesces_with_caller() {
    static SLOT: WarmSlot<String> = WarmSlot::new();
    static INITS: AtomicUsize = AtomicUsize::new(0);
    static ENTERED: OnceLock<mpsc::Sender<String>> = OnceLock::new();
    static RELEASE: OnceLock<std::sync::Mutex<mpsc::Receiver<()>>> = OnceLock::new();

    let (enter_tx, enter_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    ENTERED.set(enter_tx).expect("set entered channel");
    RELEASE.set(std::sync::Mutex::new(release_rx)).expect("set release channel");

    fn init() -> String {
        INITS.fetch_add(1, Ordering::SeqCst);
        let thread_name = std::thread::current().name().unwrap_or("").to_owned();
        ENTERED.get().unwrap().send(thread_name.clone()).expect("signal worker entry");
        RELEASE.get().unwrap().lock().unwrap().recv().expect("wait for release");
        thread_name
    }

    let start = rune_core::time::now();
    SLOT.prewarm("rune-font-prewarm", || true, init);
    // Repeated prewarm while in-flight must return immediately without spawning a second init.
    SLOT.prewarm("rune-font-prewarm", || true, init);
    assert!(rune_core::time::now().duration_since(start) < Duration::from_secs(1), "prewarm must not block the calling thread");

    // Wait until the background worker has entered init.
    let worker_name = enter_rx.recv_timeout(Duration::from_secs(2)).expect("worker entered init");
    assert_eq!(worker_name, "rune-font-prewarm");

    // A layout caller arriving while prewarm is still running must wait for that exact build
    // rather than starting a second one.
    let caller = std::thread::spawn(|| SLOT.with(init, |val| val.clone()));
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(INITS.load(Ordering::SeqCst), 1, "concurrent caller must coalesce onto the in-flight prewarm");
    assert!(!SLOT.is_initialized(), "slot must stay uninitialized until init completes");

    release_tx.send(()).unwrap();
    let got = caller.join().unwrap();
    assert_eq!(got, "rune-font-prewarm");
    assert_eq!(INITS.load(Ordering::SeqCst), 1, "init must still have run exactly once");
    assert!(SLOT.is_initialized());

    // Calling prewarm again once initialized is a no-op.
    SLOT.prewarm("rune-font-prewarm", || true, init);
    assert_eq!(INITS.load(Ordering::SeqCst), 1);
}

#[test]
fn warm_slot_prewarm_respects_disabled_flag_and_retries_when_enabled() {
    static SLOT: WarmSlot<u32> = WarmSlot::new();
    static ENABLED: AtomicBool = AtomicBool::new(false);
    static INITS: AtomicUsize = AtomicUsize::new(0);
    static DONE: OnceLock<mpsc::Sender<()>> = OnceLock::new();

    let (done_tx, done_rx) = mpsc::channel();
    DONE.set(done_tx).expect("set done channel");

    fn enabled() -> bool {
        ENABLED.load(Ordering::Acquire)
    }

    fn init() -> u32 {
        INITS.fetch_add(1, Ordering::SeqCst);
        DONE.get().unwrap().send(()).expect("signal done");
        7
    }

    // Disabled: prewarm must not spawn or initialize.
    SLOT.prewarm("rune-font-prewarm-test", enabled, init);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(INITS.load(Ordering::SeqCst), 0, "disabled prewarm must not run init");
    assert!(!SLOT.is_initialized());

    // Re-enabled: a subsequent prewarm runs init on a background thread.
    ENABLED.store(true, Ordering::Release);
    SLOT.prewarm("rune-font-prewarm-test", enabled, init);
    done_rx.recv_timeout(Duration::from_secs(2)).expect("re-enabled prewarm should run init");
    assert_eq!(SLOT.with(init, |v| *v), 7);
    assert_eq!(INITS.load(Ordering::SeqCst), 1);
}

#[test]
fn warm_slot_prewarm_handles_collection_across_threads() {
    static SLOT: WarmSlot<Collection> = WarmSlot::new();
    static INITS: AtomicUsize = AtomicUsize::new(0);

    fn build() -> Collection {
        INITS.fetch_add(1, Ordering::SeqCst);
        let mut col = Collection::new();
        const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
        col.register_fonts(FontBlob::from_static(INTER), None);
        col
    }

    SLOT.prewarm("rune-font-prewarm-collection", || true, build);

    let has_inter = std::thread::spawn(|| SLOT.with(build, |col| col.family_id("Inter").is_some()))
        .join()
        .unwrap();
    assert!(has_inter, "shared collection prewarmed on one thread must serve other threads");
    assert_eq!(INITS.load(Ordering::SeqCst), 1);
}

#[test]
fn warm_slot_prewarm_and_then_runs_follow_up_on_same_worker_once() {
    static SLOT: WarmSlot<u32> = WarmSlot::new();
    static AFTER_RUNS: AtomicUsize = AtomicUsize::new(0);
    static THREAD_NAMES: OnceLock<mpsc::Sender<(String, String)>> = OnceLock::new();
    static INIT_THREAD: OnceLock<String> = OnceLock::new();

    let (tx, rx) = mpsc::channel();
    THREAD_NAMES.set(tx).expect("set channel");

    fn init() -> u32 {
        let name = std::thread::current().name().unwrap_or("").to_owned();
        drop(INIT_THREAD.set(name));
        99
    }

    fn after() {
        AFTER_RUNS.fetch_add(1, Ordering::SeqCst);
        let init_name = INIT_THREAD.get().cloned().unwrap_or_default();
        let after_name = std::thread::current().name().unwrap_or("").to_owned();
        THREAD_NAMES.get().unwrap().send((init_name, after_name)).unwrap();
    }

    SLOT.prewarm_and_then("rune-font-prewarm", || true, init, after, || {});
    SLOT.prewarm_and_then("rune-font-prewarm", || true, init, after, || {});

    let (init_name, after_name) = rx.recv_timeout(Duration::from_secs(2)).expect("after ran");
    assert_eq!(init_name, "rune-font-prewarm");
    assert_eq!(after_name, "rune-font-prewarm", "preloading must run on the same prewarm worker thread");
    assert_eq!(AFTER_RUNS.load(Ordering::SeqCst), 1, "after must run at most once");
    assert_eq!(SLOT.with(init, |v| *v), 99);
}

#[test]
fn prewarm_system_fonts_is_idempotent_and_nonblocking() {
    let start = rune_core::time::now();
    crate::prewarm_system_fonts();
    crate::prewarm_system_fonts();
    assert!(rune_core::time::now().duration_since(start) < Duration::from_secs(1));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn canonical_script_cache_key_groups_zh_variants_and_preserves_distinct_cjk_locales() {
    use crate::fonts::system_fonts::coverage::canonical_script_cache_key;

    let zh = canonical_script_cache_key(*b"Hani", Some("zh"));
    let zh_cn = canonical_script_cache_key(*b"Hani", Some("zh-CN"));
    let zh_hans = canonical_script_cache_key(*b"Hani", Some("zh-Hans"));
    let zh_hans_cn = canonical_script_cache_key(*b"Hani", Some("zh-Hans-CN"));
    assert_eq!(zh, zh_cn, "zh must share the zh-CN Han cache bucket");
    assert_eq!(zh_hans, zh_cn, "zh-Hans must share the zh-CN Han cache bucket");
    assert_eq!(zh_hans_cn, zh_cn, "zh-Hans-CN must share the zh-CN Han cache bucket");

    let zh_tw = canonical_script_cache_key(*b"Hani", Some("zh-TW"));
    let zh_hant = canonical_script_cache_key(*b"Hani", Some("zh-Hant"));
    let zh_hk = canonical_script_cache_key(*b"Hani", Some("zh-HK"));
    let ja = canonical_script_cache_key(*b"Hani", Some("ja"));
    let ja_jp = canonical_script_cache_key(*b"Hani", Some("ja-JP"));
    let ko = canonical_script_cache_key(*b"Hani", Some("ko"));
    let ko_kr = canonical_script_cache_key(*b"Hani", Some("ko-KR"));
    let none = canonical_script_cache_key(*b"Hani", None);

    assert_eq!(zh_tw, zh_hant, "zh-Hant must share the zh-TW Han cache bucket");
    assert_eq!(ja, ja_jp, "ja-JP must share the ja Han cache bucket");
    assert_eq!(ko, ko_kr, "ko-KR must share the ko Han cache bucket");

    assert_ne!(zh_cn, zh_tw, "Simplified and Traditional Chinese must stay distinct");
    assert_ne!(zh_cn, zh_hk, "Simplified and Hong Kong Chinese must stay distinct");
    assert_ne!(zh_tw, zh_hk, "Taiwan and Hong Kong Chinese must stay distinct");
    assert_ne!(zh_cn, ja, "Chinese and Japanese Han must stay distinct");
    assert_ne!(zh_cn, ko, "Chinese and Korean Han must stay distinct");
    assert_ne!(ja, ko, "Japanese and Korean Han must stay distinct");
    assert_ne!(zh_cn, none, "explicit zh-CN and untagged Han must stay distinct");

    assert_eq!(
        canonical_script_cache_key(*b"Hira", Some("ja")),
        canonical_script_cache_key(*b"Hira", None),
    );
    assert_eq!(
        canonical_script_cache_key(*b"Hang", Some("ko")),
        canonical_script_cache_key(*b"Hang", None),
    );
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[test]
fn fontconfig_empty_queries_do_not_initialize_or_fail() {
    assert!(crate::fonts::system_fonts::fontconfig::family_files(&[]).is_empty());
    // Common-script-only characters have no script-specific fontconfig fallback.
    assert!(crate::fonts::system_fonts::fontconfig::fallback_family_files(&['\u{2603}'], None).is_empty());
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[test]
fn fontconfig_missing_char_fallback_shapes_without_notdef_when_installed() {
    if !crate::fonts::system_fonts::system_fonts_enabled() {
        return;
    }
    use rune_core::tok::TextStyle;
    use crate::TextSystem;

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let style = TextStyle::new(20.0, 400.0);
    for ch in ['\u{2E1C}', '\u{2E1D}', '\u{1D25}', '\u{2192}', '\u{2605}'] {
        let paths = crate::fonts::system_fonts::fontconfig::missing_char_family_files(&[ch], None);
        let covered = paths.iter().any(|path| {
            let Ok(data) = std::fs::read(path) else {
                return false;
            };
            let Ok(count) = rune_font::face_count(&data) else {
                return false;
            };
            (0..count).any(|i| {
                rune_font::FontRef::from_index(&data, i)
                    .ok()
                    .and_then(|face| face.cmap().ok())
                    .is_some_and(|cmap| {
                        cmap.map(ch).is_some_and(|gid| gid != rune_font::GlyphId::NOTDEF)
                    })
            })
        });
        if !covered {
            continue;
        }
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        let layout = ts.layout_rich(s, &[], style, 1.0, None);
        let (mut total, mut notdef) = (0usize, 0usize);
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
        assert!(total >= 1 && notdef == 0, "U+{:04X} shaped with {notdef}/{total} .notdef glyphs", ch as u32);
    }
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[test]
fn fontconfig_zh_hits_prewarmed_cjk_synchronously_without_async_dispatch() {
    if !crate::fonts::system_fonts::system_fonts_enabled() {
        return;
    }
    use std::sync::Arc;
    use crate::fonts::locale::Language;
    use rune_core::tok::TextStyle;
    use crate::TextSystem;

    // Warm the zh-CN script cache and blob cache as preload_common_fallbacks does.
    let files = crate::fonts::system_fonts::fontconfig::fallback_family_files(&['\u{6F22}'], Some("zh-CN"));
    let _ = crate::fonts::system_fonts::blobs::preload_paths(files.iter().take(16).cloned());

    // zh and zh-Hans must hit the prewarmed zh-CN cache synchronously.
    assert_eq!(
        crate::fonts::system_fonts::fontconfig::try_cached_fallback_family_files(&['\u{6F22}'], Some("zh")),
        Some(files.clone()),
        "zh must hit prewarmed zh-CN script cache"
    );
    assert_eq!(
        crate::fonts::system_fonts::fontconfig::try_cached_fallback_family_files(&['\u{6F22}'], Some("zh-Hans")),
        Some(files),
        "zh-Hans must hit prewarmed zh-CN script cache"
    );

    // A live TextSystem with UI locale "zh" must register CJK synchronously without dispatching
    // an async fallback job.
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.set_language(Language::parse("zh").ok());
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    ts.set_async_fallback_waker(Some(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    })));
    let _ = ts.layout_rich("\u{8BBE}\u{7F6E} \u{6F22}", &[], TextStyle::new(14.0, 400.0), 1.0, None);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "prewarmed zh CJK must not dispatch an async job");
    assert!(!ts.async_fallbacks_ready());
}

#[test]
fn warm_slot_evict_drops_idle_value_and_rebuilds_lazily() {
    static SLOT: WarmSlot<usize> = WarmSlot::new();
    static INITS: AtomicUsize = AtomicUsize::new(0);

    fn init() -> usize {
        INITS.fetch_add(1, Ordering::SeqCst) + 1
    }

    let mut evicted_cb = 0usize;
    assert!(!SLOT.evict(|| evicted_cb += 1), "evicting an empty slot returns false");
    assert_eq!(evicted_cb, 0);
    assert_eq!(SLOT.with(init, |v| *v), 1);
    assert!(SLOT.is_initialized());

    assert!(SLOT.evict(|| evicted_cb += 1), "evicting an idle initialized slot drops the value");
    assert_eq!(evicted_cb, 1, "on_evict callback must run under lock when value drops");
    assert!(!SLOT.is_initialized());
    assert!(!SLOT.evict(|| evicted_cb += 1), "second evict on already-empty slot returns false");
    assert_eq!(evicted_cb, 1);

    // A later uncached query lazily rebuilds the slot.
    assert_eq!(SLOT.with(init, |v| *v), 2);
    assert!(SLOT.is_initialized());
    assert_eq!(INITS.load(Ordering::SeqCst), 2);
}

#[test]
fn warm_slot_evict_defers_while_prewarm_worker_is_active_and_evicts_on_finish() {
    static SLOT: WarmSlot<u32> = WarmSlot::new();
    static EVICTS: AtomicUsize = AtomicUsize::new(0);
    static ENTERED: OnceLock<mpsc::Sender<()>> = OnceLock::new();
    static RELEASE: OnceLock<std::sync::Mutex<mpsc::Receiver<()>>> = OnceLock::new();
    static DONE: OnceLock<mpsc::Sender<()>> = OnceLock::new();

    let (enter_tx, enter_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    ENTERED.set(enter_tx).unwrap();
    RELEASE.set(std::sync::Mutex::new(release_rx)).unwrap();
    DONE.set(done_tx).unwrap();

    fn init() -> u32 {
        42
    }
    fn after() {
        ENTERED.get().unwrap().send(()).unwrap();
        RELEASE.get().unwrap().lock().unwrap().recv().unwrap();
        DONE.get().unwrap().send(()).unwrap();
    }
    fn on_evict() {
        EVICTS.fetch_add(1, Ordering::SeqCst);
    }

    SLOT.prewarm_and_then("rune-warm-evict-guard", || true, init, after, on_evict);
    enter_rx.recv_timeout(Duration::from_secs(2)).expect("prewarm reached after()");
    assert!(SLOT.is_initialized());

    // While `after()` is running, `evict()` must not drop yet, and must arm deferred eviction.
    assert!(!SLOT.evict(on_evict), "evict must defer while prewarm worker is active");
    assert!(SLOT.is_initialized());
    assert_eq!(EVICTS.load(Ordering::SeqCst), 0);

    release_tx.send(()).unwrap();
    done_rx.recv_timeout(Duration::from_secs(2)).expect("prewarm finished");
    // Once the prewarm worker exits, deferred eviction drops the slot automatically with no
    // second `evict()` call required.
    let deadline = rune_core::time::now() + Duration::from_secs(2);
    while rune_core::time::now() < deadline && SLOT.is_initialized() {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!SLOT.is_initialized(), "deferred eviction must drop slot automatically when prewarm exits");
    assert_eq!(EVICTS.load(Ordering::SeqCst), 1, "deferred eviction must invoke on_evict once");
}
