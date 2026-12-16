use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use rune_present::pacing::frame_cap::{FrameCap, FrameCapDecision};

use super::super::{
    HOT_ABI_VERSION, HotAbiDescriptor, HotAbiMismatch, HotViewSlot, HotViewTable, Hub,
    RUNE_DYLIB_ABI_FINGERPRINT, RUNE_DYLIB_ABI_HASH, ReloadOutcome, Session, dylib_abi_hash,
};
use crate::runtime::Env;
use crate::{Cx, El, Key, KeyEvent, Tx, Waker, col, el};

use super::{
    KEEP_GENERATIONS, StagedCdylib, cdylib_extension, cleanup_stale_generations, parse_reload_line,
    parse_restart_required_line, parse_shadow_generation, read_staged_manifest, set_control_writer,
    shadow_filename, shadow_filename_for,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-hot-lib-test-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn shadow_filenames_and_stale_generation_cleanup_keep_last_two() {
    assert_eq!(shadow_filename_for(1, "dll"), "gen-1.dll");
    assert_eq!(shadow_filename_for(9, "dylib"), "gen-9.dylib");
    assert_eq!(shadow_filename_for(12, "so"), "gen-12.so");
    assert_eq!(shadow_filename(5), format!("gen-5.{}", cdylib_extension()));

    assert_eq!(parse_shadow_generation("gen-1.dll"), Some(1));
    assert_eq!(parse_shadow_generation("gen-9.dylib"), Some(9));
    assert_eq!(parse_shadow_generation("gen-12.so"), Some(12));
    assert_eq!(parse_shadow_generation("gen-12.pdb"), None);
    assert_eq!(parse_shadow_generation("current.json"), None);
    assert_eq!(parse_shadow_generation("gen-.dll"), None);

    let tmp = TempDir::new("cleanup");
    let dir = tmp.path();
    for generation in 1..=5u64 {
        fs::write(dir.join(format!("gen-{generation}.dll")), b"bin").unwrap();
    }
    fs::write(dir.join("current.json"), b"{}").unwrap();

    let removed = cleanup_stale_generations(dir, KEEP_GENERATIONS);
    assert_eq!(removed, 3);
    assert!(!dir.join("gen-1.dll").exists());
    assert!(!dir.join("gen-2.dll").exists());
    assert!(!dir.join("gen-3.dll").exists());
    assert!(dir.join("gen-4.dll").exists());
    assert!(dir.join("gen-5.dll").exists());
    assert!(dir.join("current.json").exists());
}

#[derive(Debug, PartialEq, Eq)]
struct DemoState {
    count: u32,
    fallback_polls: u32,
    fallback_keys: u32,
}

static MEMO_BUILDS: AtomicUsize = AtomicUsize::new(0);
const HOST_ABI: u64 = 0xCAFE_BABE_1234_5678;

fn view_v1(s: &DemoState, _cx: &mut Cx<DemoState>) -> El {
    col().child(crate::memo("card", s.count, || {
        MEMO_BUILDS.fetch_add(1, Ordering::Relaxed);
        el().key("v1-card").size(40.0, 40.0)
    }))
}

fn view_v2(s: &DemoState, _cx: &mut Cx<DemoState>) -> El {
    col().child(crate::memo("card", s.count, || {
        MEMO_BUILDS.fetch_add(1, Ordering::Relaxed);
        el().key("v2-card").size(60.0, 40.0)
    }))
}

fn view_panics(_s: &DemoState, _cx: &mut Cx<DemoState>) -> El {
    panic!("broken hot view")
}

fn poll_fallback(s: &mut DemoState, _clock: f64, _tx: &mut Tx) -> bool {
    s.fallback_polls += 1;
    true
}

fn poll_panics(_s: &mut DemoState, _clock: f64, _tx: &mut Tx) -> bool {
    panic!("broken hot poll")
}

fn key_fallback(s: &mut DemoState, _ev: KeyEvent, _tx: &mut Tx) -> bool {
    s.fallback_keys += 1;
    true
}

fn key_panics(_s: &mut DemoState, _ev: KeyEvent, _tx: &mut Tx) -> bool {
    panic!("broken hot on_key")
}

#[test]
fn hot_view_slot_same_schema_swaps_in_place_and_wakes_runtime_memos() {
    let hub: &'static Hub = Box::leak(Box::default());
    let wakes = Arc::new(AtomicU64::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let session = Session::join(
        hub,
        Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::Relaxed);
        }),
    );

    let before_builds = MEMO_BUILDS.load(Ordering::Relaxed);
    let mut rt = crate::Runtime::new(
        DemoState {
            count: 42,
            fallback_polls: 0,
            fallback_keys: 0,
        },
        view_v1,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame.set_hot(session);
    rt.frame(0.0);
    assert!(rt.find("v1-card").is_some());
    let builds_after_first = MEMO_BUILDS.load(Ordering::Relaxed);
    assert!(builds_after_first > before_builds);

    let mut slot = HotViewSlot::with_hub(HOST_ABI, HotViewTable::new(0xAAAA_1111, 1, view_v1), hub);
    let desc = HotAbiDescriptor::new(HOST_ABI, 0xAAAA_1111, 2);
    let outcome = slot.try_swap(desc, || HotViewTable::new(0xAAAA_1111, 2, view_v2));

    assert_eq!(
        outcome,
        ReloadOutcome::InPlace {
            generation: 2,
            schema_hash: 0xAAAA_1111,
        }
    );
    assert_eq!(slot.generation(), 2);
    assert_eq!(slot.schema_hash(), 0xAAAA_1111);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    // Next frame observes Hub::patched(), clears memos, and rebuilds without touching live state.
    rt.frame(0.0);
    assert_eq!(rt.state.count, 42);
    assert!(
        MEMO_BUILDS.load(Ordering::Relaxed) > builds_after_first,
        "Hub::patched() must empty memos so the next frame rebuilds"
    );
}

#[test]
fn hot_view_slot_rejects_abi_and_schema_mismatches_before_calling_entry() {
    let hub: &'static Hub = Box::leak(Box::default());
    let wakes = Arc::new(AtomicU64::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let _session = Session::join(
        hub,
        Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::Relaxed);
        }),
    );

    let mut slot = HotViewSlot::with_hub(HOST_ABI, HotViewTable::new(0x1111_0001, 1, view_v1), hub);
    let entry_calls = Arc::new(AtomicUsize::new(0));

    // Wrong ABI version: entry must NOT be invoked and active table stays at gen 1.
    let mut bad_ver = HotAbiDescriptor::new(HOST_ABI, 0x1111_0001, 2);
    bad_ver.abi_version = HOT_ABI_VERSION + 1;
    let c = Arc::clone(&entry_calls);
    assert_eq!(
        slot.try_swap(bad_ver, move || {
            c.fetch_add(1, Ordering::Relaxed);
            HotViewTable::new(0x1111_0001, 2, view_v2)
        }),
        ReloadOutcome::AbiMismatch {
            generation: 2,
            mismatch: HotAbiMismatch::UnsupportedAbiVersion {
                expected: HOT_ABI_VERSION,
                found: HOT_ABI_VERSION + 1,
            },
        }
    );
    assert_eq!(entry_calls.load(Ordering::Relaxed), 0);
    assert_eq!(slot.generation(), 1);
    assert_eq!(wakes.load(Ordering::Relaxed), 0);

    // Wrong rustc ABI hash: rejected before calling entry.
    let bad_abi = HotAbiDescriptor::new(HOST_ABI ^ 1, 0x1111_0001, 3);
    let c = Arc::clone(&entry_calls);
    assert_eq!(
        slot.try_swap(bad_abi, move || {
            c.fetch_add(1, Ordering::Relaxed);
            HotViewTable::new(0x1111_0001, 3, view_v2)
        }),
        ReloadOutcome::AbiMismatch {
            generation: 3,
            mismatch: HotAbiMismatch::RustcAbiMismatch {
                expected: HOST_ABI,
                found: HOST_ABI ^ 1,
            },
        }
    );
    assert_eq!(entry_calls.load(Ordering::Relaxed), 0);
    assert_eq!(slot.generation(), 1);

    // Changed schema_hash: returns RestartRequired without calling entry or casting S'.
    let changed_schema = HotAbiDescriptor::new(HOST_ABI, 0x2222_0002, 4);
    let c = Arc::clone(&entry_calls);
    assert_eq!(
        slot.try_swap(changed_schema, move || {
            c.fetch_add(1, Ordering::Relaxed);
            HotViewTable::new(0x2222_0002, 4, view_v2)
        }),
        ReloadOutcome::RestartRequired {
            generation: 4,
            previous_schema: 0x1111_0001,
            new_schema: 0x2222_0002,
        }
    );
    assert_eq!(entry_calls.load(Ordering::Relaxed), 0);
    assert_eq!(slot.generation(), 1);
    assert_eq!(slot.schema_hash(), 0x1111_0001);
    assert_eq!(wakes.load(Ordering::Relaxed), 0);
}

#[test]
fn hot_view_slot_contains_panics_during_swap_and_callbacks() {
    let hub: &'static Hub = Box::leak(Box::default());
    let initial = HotViewTable::new(0x5555, 1, view_v1)
        .with_poll(poll_fallback)
        .with_on_key(key_fallback);
    let mut slot = HotViewSlot::with_hub(HOST_ABI, initial, hub);

    // Panic inside entry builder is contained and never publishes an unvalidated table.
    let desc = HotAbiDescriptor::new(HOST_ABI, 0x5555, 2);
    let panicked = slot.try_swap(desc, || -> HotViewTable<DemoState> {
        panic!("entry failed");
    });
    assert_eq!(panicked, ReloadOutcome::Panicked { generation: 2 });
    assert_eq!(slot.generation(), 1);

    // Swap in a table whose view/poll/on_key callbacks panic; slot falls back cleanly.
    let desc3 = HotAbiDescriptor::new(HOST_ABI, 0x5555, 3);
    let swapped = slot.try_swap(desc3, || {
        HotViewTable::new(0x5555, 3, view_panics)
            .with_poll(poll_panics)
            .with_on_key(key_panics)
    });
    assert_eq!(
        swapped,
        ReloadOutcome::InPlace {
            generation: 3,
            schema_hash: 0x5555,
        }
    );

    let mut state = DemoState {
        count: 3,
        fallback_polls: 0,
        fallback_keys: 0,
    };
    let mut tx = Tx::default();
    assert!(slot.poll(&mut state, 0.0, &mut tx));
    assert_eq!(state.fallback_polls, 1);

    // Panic-contained export helpers return sentinel / None instead of unwinding across extern "C".
    let sentinel = HotAbiDescriptor::export(|| panic!("descriptor panic"));
    assert!(sentinel.is_panicked_sentinel());
    assert_eq!(
        slot.try_swap_in_frame(sentinel, || {
            panic!("entry must never run for panicked descriptor sentinel")
        }),
        ReloadOutcome::Panicked { generation: 0 }
    );
    assert!(HotViewTable::<DemoState>::export(|| panic!("table panic")).is_none());

    let handled = slot.on_key(
        &mut state,
        KeyEvent {
            key: Key::Function(5),
            mods: Default::default(),
        },
        &mut tx,
    );
    assert!(handled);
    assert_eq!(state.fallback_keys, 1);
}

#[test]
fn staged_reload_line_and_manifest_parsing_round_trip() {
    assert_eq!(
        parse_reload_line("RELOAD 4 /tmp/staging/gen-4.so\n"),
        Some(StagedCdylib {
            generation: 4,
            path: PathBuf::from("/tmp/staging/gen-4.so"),
        })
    );
    assert_eq!(
        parse_reload_line("RELOAD 9 C:\\temp dir\\gen-9.dll\r\n"),
        Some(StagedCdylib {
            generation: 9,
            path: PathBuf::from("C:\\temp dir\\gen-9.dll"),
        })
    );
    assert_eq!(parse_reload_line("NOOP 1 /tmp/a.so"), None);
    assert_eq!(parse_reload_line("RELOAD nope /tmp/a.so"), None);
    assert_eq!(parse_reload_line("RELOAD 2   "), None);

    let tmp = TempDir::new("manifest");
    fs::write(
        tmp.path().join("current.json"),
        r#"{"generation":6,"path":"/tmp/staging/gen-6.dylib"}"#,
    )
    .unwrap();
    assert_eq!(
        read_staged_manifest(tmp.path()),
        Some(StagedCdylib {
            generation: 6,
            path: PathBuf::from("/tmp/staging/gen-6.dylib"),
        })
    );
}

#[derive(Default)]
struct SlotRuntimeState {
    count: u32,
    polls_v1: u32,
    polls_v2: u32,
    keys_v1: u32,
    keys_v2: u32,
    setups_v1: u32,
    setups_v2: u32,
}

static SLOT_MEMO_BUILDS: AtomicUsize = AtomicUsize::new(0);

fn slot_view_v1(s: &SlotRuntimeState, _cx: &mut Cx<SlotRuntimeState>) -> El {
    col().child(crate::memo("slot-card", s.count, || {
        SLOT_MEMO_BUILDS.fetch_add(1, Ordering::Relaxed);
        el().key("slot-v1").size(40.0, 40.0)
    }))
}

fn slot_view_v2(s: &SlotRuntimeState, _cx: &mut Cx<SlotRuntimeState>) -> El {
    col().child(crate::memo("slot-card", s.count, || {
        SLOT_MEMO_BUILDS.fetch_add(1, Ordering::Relaxed);
        el().key(format!("slot-v2-setup-{}", s.setups_v2))
            .size(60.0, 40.0)
    }))
}

fn slot_poll_v1(s: &mut SlotRuntimeState, _clock: f64, _tx: &mut Tx) -> bool {
    s.polls_v1 += 1;
    false
}

fn slot_poll_v2(s: &mut SlotRuntimeState, _clock: f64, _tx: &mut Tx) -> bool {
    s.polls_v2 += 1;
    false
}

fn slot_key_v1(s: &mut SlotRuntimeState, _ev: KeyEvent, _tx: &mut Tx) -> bool {
    s.keys_v1 += 1;
    true
}

fn slot_key_v2(s: &mut SlotRuntimeState, _ev: KeyEvent, _tx: &mut Tx) -> bool {
    s.keys_v2 += 1;
    true
}

fn slot_setup_v1(s: &mut SlotRuntimeState, wake: Waker) {
    s.setups_v1 += 1;
    wake();
}

fn slot_setup_v2(s: &mut SlotRuntimeState, wake: Waker) {
    s.setups_v2 += 1;
    wake();
}

fn slot_setup_panics(_s: &mut SlotRuntimeState, _wake: Waker) {
    panic!("broken hot setup")
}

#[test]
#[allow(unsafe_code)]
fn hot_view_slot_poll_staged_in_frame_swaps_in_single_frame_without_double_patch() {
    let hub: &'static Hub = Box::leak(Box::default());
    let wakes = Arc::new(AtomicU64::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let session = Session::join(
        hub,
        Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::Relaxed);
        }),
    );

    let setup_wakes = Arc::new(AtomicU64::new(0));
    let setup_wakes_clone = Arc::clone(&setup_wakes);
    let setup_waker: Waker = Arc::new(move || {
        setup_wakes_clone.fetch_add(1, Ordering::Relaxed);
    });

    let initial = HotViewTable::new(0xABCD_0001, 1, slot_view_v1)
        .with_poll(slot_poll_v1)
        .with_on_key(slot_key_v1)
        .with_setup(slot_setup_v1);
    let slot =
        HotViewSlot::with_hub(RUNE_DYLIB_ABI_HASH, initial, hub).with_setup_waker(setup_waker);

    let mut rt = crate::Runtime::new(
        SlotRuntimeState {
            count: 42,
            ..Default::default()
        },
        slot_view_v1,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame.set_hot(session);
    // SAFETY: unit test exercises in-process staged swaps only (no external OS cdylib is loaded).
    unsafe {
        rt.set_hot_view_slot(slot);
    }

    // Frame 1: renders v1 and dispatches poll_v1 through HotViewSlot.
    rt.frame(0.0);
    assert!(rt.find("slot-v1").is_some());
    assert!(rt.state.polls_v1 >= 1);
    assert_eq!(rt.state.setups_v1, 0);

    // A no-op frame whose HotViewSlot::poll returns false must NOT trigger a redundant commit.
    let commits_after_first = rt.commit.commits;
    rt.frame(0.0);
    assert_eq!(
        rt.commit.commits, commits_after_first,
        "no-op HotViewSlot::poll returning false must not trigger a commit"
    );

    // Queued key event dispatches on_key_v1 through HotViewSlot.
    rt.key(KeyEvent {
        key: Key::Function(2),
        mods: Default::default(),
    });
    rt.frame(0.0);
    assert_eq!(rt.state.keys_v1, 1);

    // Stage gen 2 (same schema hash) and simulate the single control-socket wake.
    let desc_v2 = HotAbiDescriptor::new(RUNE_DYLIB_ABI_HASH, 0xABCD_0001, 2);
    rt.hot_view_slot_mut()
        .unwrap()
        .stage_test_swap(desc_v2, || {
            HotViewTable::new(0xABCD_0001, 2, slot_view_v2)
                .with_poll(slot_poll_v2)
                .with_on_key(slot_key_v2)
                .with_setup(slot_setup_v2)
        });
    hub.patched();
    assert_eq!(
        wakes.load(Ordering::Relaxed),
        1,
        "control socket wakes once"
    );
    assert!(rt.patch_pending());

    // Single frame swaps table, runs setup_v2, clears memos, and commits slot_view_v2
    // exactly ONCE without double-patching Hub or triggering a second poll commit.
    let builds_before = SLOT_MEMO_BUILDS.load(Ordering::Relaxed);
    let commits_before_swap = rt.commit.commits;
    rt.frame(0.0);
    assert_eq!(
        rt.commit.commits,
        commits_before_swap + 1,
        "hot swap with no-op poll must perform exactly 1 commit, not 2"
    );
    assert_eq!(
        wakes.load(Ordering::Relaxed),
        1,
        "poll_staged_in_frame must not double-patch Hub"
    );
    assert!(
        !rt.patch_pending(),
        "single-frame swap leaves no second pending patch frame"
    );
    assert_eq!(rt.hot_view_slot().unwrap().generation(), 2);
    assert_eq!(rt.state.count, 42, "live state is preserved across swap");
    assert_eq!(
        rt.state.setups_v2, 1,
        "new setup ran once before view commit"
    );
    assert_eq!(setup_wakes.load(Ordering::Relaxed), 1);
    assert!(
        rt.find("slot-v2-setup-1").is_some(),
        "new view saw setup_v2 state in the very first frame"
    );
    assert!(rt.find("slot-v1").is_none());
    assert!(SLOT_MEMO_BUILDS.load(Ordering::Relaxed) > builds_before);
    assert!(
        rt.state.polls_v2 >= 1,
        "poll_v2 dispatched on the swapped frame"
    );

    // Subsequent no-op frame performs 0 commits; queued key dispatches on_key_v2 without re-running setup_v2.
    let commits_after_swap = rt.commit.commits;
    rt.frame(0.0);
    assert_eq!(rt.commit.commits, commits_after_swap);
    rt.key(KeyEvent {
        key: Key::Function(3),
        mods: Default::default(),
    });
    rt.frame(0.0);
    assert_eq!(rt.state.keys_v2, 1);
    assert_eq!(rt.state.setups_v2, 1);

    // Direct try_swap_in_frame also commits without touching Hub generation or wakers.
    let desc_v3 = HotAbiDescriptor::new(RUNE_DYLIB_ABI_HASH, 0xABCD_0001, 3);
    let outcome = rt
        .hot_view_slot_mut()
        .unwrap()
        .try_swap_in_frame(desc_v3, || HotViewTable::new(0xABCD_0001, 3, slot_view_v1));
    assert_eq!(
        outcome,
        ReloadOutcome::InPlace {
            generation: 3,
            schema_hash: 0xABCD_0001,
        }
    );
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert!(!rt.patch_pending());
}

#[test]
fn hot_view_slot_setup_panic_falls_back_to_startup_setup() {
    let hub: &'static Hub = Box::leak(Box::default());
    let initial = HotViewTable::new(0x7777, 1, slot_view_v1).with_setup(slot_setup_v1);
    let mut slot = HotViewSlot::with_hub(RUNE_DYLIB_ABI_HASH, initial, hub);

    let desc = HotAbiDescriptor::new(RUNE_DYLIB_ABI_HASH, 0x7777, 2);
    let outcome = slot.try_swap_in_frame(desc, || {
        HotViewTable::new(0x7777, 2, slot_view_v2).with_setup(slot_setup_panics)
    });
    assert_eq!(
        outcome,
        ReloadOutcome::InPlace {
            generation: 2,
            schema_hash: 0x7777,
        }
    );

    let woke = Arc::new(AtomicU64::new(0));
    let woke_clone = Arc::clone(&woke);
    let waker: Waker = Arc::new(move || {
        woke_clone.fetch_add(1, Ordering::Relaxed);
    });
    let mut state = SlotRuntimeState::default();
    slot.setup(&mut state, waker);
    assert_eq!(state.setups_v1, 1);
    assert_eq!(woke.load(Ordering::Relaxed), 1);
}

#[test]
fn hot_patch_pending_urgent_admits_unfocused_frame_cap_immediately() {
    let hub: &'static Hub = Box::leak(Box::default());
    let session = Session::join(hub, Arc::new(|| {}));
    let mut rt = crate::Runtime::new(
        SlotRuntimeState::default(),
        slot_view_v1,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame.set_hot(session);
    rt.frame(0.0);

    // Unfocused window capped at 1 Hz (1000 ms) while focused cap is 30 Hz.
    let p30 = Duration::from_millis(33);
    let p1 = Duration::from_secs(1);
    let mut cap = FrameCap::new(Some(p30), Some(p1), false);
    let t0 = crate::time::now();
    assert_eq!(cap.request_at(t0), FrameCapDecision::Allow);
    cap.note_presented(t0, t0 + Duration::from_millis(1));

    // Without a pending hot patch, an unfocused redraw at +10 ms stalls behind FrameCap.
    let t_patch = t0 + Duration::from_millis(10);
    assert!(!rt.patch_pending());
    assert_eq!(
        cap.request_at(t_patch),
        FrameCapDecision::Defer { until: t0 + p1 }
    );

    // Once a hot patch arrives, lifecycle.rs treats `patch_pending()` as urgent and calls
    // `admit_urgent_frame()` -> `FrameCap::admit_once()`, admitting the next frame immediately.
    hub.patched();
    let urgent = rt.core_mut().take_urgent_frame() || rt.patch_pending();
    assert!(urgent, "pending hot patch must mark unfocused wake urgent");
    assert!(cap.admit_once());
    assert_eq!(cap.request_at(t_patch), FrameCapDecision::Allow);
    cap.note_presented(t_patch, t_patch + Duration::from_millis(1));

    // After the single frame consumes the patch, unfocused pacing resumes normally.
    rt.frame(0.0);
    assert!(!rt.patch_pending());
    assert_eq!(
        cap.request_at(t_patch + Duration::from_millis(10)),
        FrameCapDecision::Defer {
            until: t_patch + p1
        }
    );
}

#[test]
#[allow(unsafe_code)]
fn hot_view_slot_restart_required_sends_control_line_and_abi_hash_is_deterministic() {
    struct ClearWriter;
    impl Drop for ClearWriter {
        fn drop(&mut self) {
            set_control_writer(None);
        }
    }

    assert_eq!(HOT_ABI_VERSION, 2);
    assert!(
        !RUNE_DYLIB_ABI_FINGERPRINT.is_empty(),
        "build.rs must stamp a non-empty compiler/target/profile fingerprint"
    );
    assert_ne!(RUNE_DYLIB_ABI_HASH, 0);
    assert_eq!(
        RUNE_DYLIB_ABI_HASH,
        dylib_abi_hash(RUNE_DYLIB_ABI_FINGERPRINT)
    );
    assert_ne!(RUNE_DYLIB_ABI_HASH, dylib_abi_hash(""));
    assert_eq!(
        dylib_abi_hash("rustc 1.90.0"),
        dylib_abi_hash("rustc 1.90.0")
    );
    assert_ne!(
        dylib_abi_hash("rustc 1.90.0"),
        dylib_abi_hash("rustc 1.91.0")
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line
    });

    let client = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    set_control_writer(Some(client));
    let _clear = ClearWriter;

    let hub: &'static Hub = Box::leak(Box::default());
    let session = Session::join(hub, Arc::new(|| {}));
    let slot = HotViewSlot::with_hub(
        RUNE_DYLIB_ABI_HASH,
        HotViewTable::new(0x1111_AAAA, 1, slot_view_v1).with_setup(slot_setup_v1),
        hub,
    );
    let mut rt = crate::Runtime::new(
        SlotRuntimeState::default(),
        slot_view_v1,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame.set_hot(session);
    // SAFETY: unit test exercises in-process staged swaps only (no external OS cdylib is loaded).
    unsafe {
        rt.set_hot_view_slot(slot);
    }
    rt.frame(0.0);
    let commits_before = rt.commit.commits;

    // Stage a changed schema hash -> frame_step calls poll_staged_in_frame(), skips stale setup
    // and rebuild before state persistence/restart, leaves gen 1 live, and writes
    // `RESTART_REQUIRED 7\n` back to the control server.
    let changed = HotAbiDescriptor::new(RUNE_DYLIB_ABI_HASH, 0x2222_BBBB, 7);
    rt.hot_view_slot_mut()
        .unwrap()
        .stage_test_swap(changed, || HotViewTable::new(0x2222_BBBB, 7, slot_view_v2));
    hub.patched();
    rt.frame(0.0);

    assert_eq!(rt.hot_view_slot().unwrap().generation(), 1);
    assert_eq!(rt.hot_view_slot().unwrap().schema_hash(), 0x1111_AAAA);
    assert_eq!(
        rt.state.setups_v1, 0,
        "RestartRequired must skip re-running stale setup before restart"
    );
    assert_eq!(
        rt.commit.commits, commits_before,
        "RestartRequired must skip hot-patch rebuild before state persistence"
    );
    let received = server.join().unwrap();
    assert_eq!(received, "RESTART_REQUIRED 7\n");
    assert_eq!(parse_restart_required_line(&received), Some(7));
}
