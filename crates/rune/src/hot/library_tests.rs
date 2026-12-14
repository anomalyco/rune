use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::hot::{
    HOT_ABI_VERSION, HotAbiDescriptor, HotAbiMismatch, HotViewSlot, HotViewTable, Hub,
    ReloadOutcome, Session,
};
use crate::runtime::Env;
use crate::{Cx, El, Key, KeyEvent, Tx, col, el};

use super::{
    KEEP_GENERATIONS, StagedCdylib, cdylib_extension, cleanup_stale_generations, parse_reload_line,
    parse_shadow_generation, read_staged_manifest, shadow_filename, shadow_filename_for,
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
    assert_eq!(
        shadow_filename(5),
        format!("gen-5.{}", cdylib_extension())
    );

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

fn poll_fallback(s: &mut DemoState, _tx: &mut Tx) {
    s.fallback_polls += 1;
}

fn poll_panics(_s: &mut DemoState, _tx: &mut Tx) {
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
    slot.poll(&mut state, &mut tx);
    assert_eq!(state.fallback_polls, 1);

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