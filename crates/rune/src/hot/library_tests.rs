use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::hot::{Hub, Session};
use crate::runtime::Env;
use crate::{Cx, El, col, el};

use crate::hot::{HotSwapOutcome, HotViewSlot, HotViewTable};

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
    label: String,
    rebuilt_from_init: bool,
}

impl DemoState {
    fn init_v2() -> Self {
        Self {
            count: 0,
            label: "v2-default".to_string(),
            rebuilt_from_init: true,
        }
    }
}

static MEMO_BUILDS: AtomicUsize = AtomicUsize::new(0);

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

#[test]
fn hot_view_slot_same_schema_swaps_in_place_and_wakes_hub_without_migration() {
    let hub: &'static Hub = Box::leak(Box::default());
    let wakes = Arc::new(AtomicU64::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let mut session = Session::join(
        hub,
        Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::Relaxed);
        }),
    );

    let save_calls = Arc::new(AtomicUsize::new(0));
    let restore_calls = Arc::new(AtomicUsize::new(0));
    let save_c = Arc::clone(&save_calls);
    let restore_c = Arc::clone(&restore_calls);

    let mut slot = HotViewSlot::with_hub(HotViewTable::new(0xAAAA_1111, 1, view_v1), hub)
        .with_dev_state(
            move |s: &DemoState| {
                save_c.fetch_add(1, Ordering::Relaxed);
                format!("{}:{}", s.count, s.label).into_bytes()
            },
            move |s: &mut DemoState, bytes| {
                restore_c.fetch_add(1, Ordering::Relaxed);
                if let Ok(text) = String::from_utf8(bytes)
                    && let Some((c, l)) = text.split_once(':')
                {
                    s.count = c.parse().unwrap_or(0);
                    s.label = l.to_string();
                }
            },
        );

    let mut state = DemoState {
        count: 42,
        label: "live-scroll-preserved".to_string(),
        rebuilt_from_init: false,
    };

    assert!(!session.pending());
    let outcome = slot.swap(
        HotViewTable::new(0xAAAA_1111, 2, view_v2).with_init(DemoState::init_v2),
        None,
        &mut state,
    );

    assert_eq!(
        outcome,
        HotSwapOutcome::InPlace {
            generation: 2,
            schema_hash: 0xAAAA_1111,
        }
    );
    assert_eq!(slot.generation(), 2);
    assert_eq!(slot.schema_hash(), 0xAAAA_1111);
    assert_eq!(
        state,
        DemoState {
            count: 42,
            label: "live-scroll-preserved".to_string(),
            rebuilt_from_init: false,
        },
        "same schema hash must preserve live state in-place with zero migration"
    );
    assert_eq!(save_calls.load(Ordering::Relaxed), 0);
    assert_eq!(restore_calls.load(Ordering::Relaxed), 0);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert!(session.pending());
    assert!(session.changed());
    assert!(!session.changed());
}

#[test]
fn hot_view_slot_changed_schema_runs_dev_state_migration_and_wakes_runtime_memos() {
    let hub: &'static Hub = Box::leak(Box::default());
    let wakes = Arc::new(AtomicU64::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let session = Session::join(
        hub,
        Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::Relaxed);
        }),
    );

    // Wire a real Runtime to `hub` so Hub::patched() empties memos and rebuilds on next frame.
    let before_builds = MEMO_BUILDS.load(Ordering::Relaxed);
    let mut rt = crate::Runtime::new(
        DemoState {
            count: 7,
            label: "draft".to_string(),
            rebuilt_from_init: false,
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

    let save_calls = Arc::new(AtomicUsize::new(0));
    let restore_calls = Arc::new(AtomicUsize::new(0));
    let save_c = Arc::clone(&save_calls);
    let restore_c = Arc::clone(&restore_calls);

    let mut slot = HotViewSlot::with_hub(HotViewTable::new(0x1111_0001, 1, view_v1), hub)
        .with_dev_state(
            move |s: &DemoState| {
                save_c.fetch_add(1, Ordering::Relaxed);
                format!("{}:{}", s.count, s.label).into_bytes()
            },
            move |s: &mut DemoState, bytes| {
                restore_c.fetch_add(1, Ordering::Relaxed);
                if let Ok(text) = String::from_utf8(bytes)
                    && let Some((c, l)) = text.split_once(':')
                {
                    s.count = c.parse().unwrap_or(0);
                    s.label = l.to_string();
                }
            },
        );

    let outcome = slot.swap(
        HotViewTable::new(0x2222_0002, 2, view_v2).with_init(DemoState::init_v2),
        None,
        &mut rt.state,
    );

    assert_eq!(
        outcome,
        HotSwapOutcome::MigratedState {
            generation: 2,
            previous_schema: 0x1111_0001,
            new_schema: 0x2222_0002,
            saved_bytes: "7:draft".len(),
        }
    );
    assert_eq!(save_calls.load(Ordering::Relaxed), 1);
    assert_eq!(restore_calls.load(Ordering::Relaxed), 1);
    assert!(
        rt.state.rebuilt_from_init,
        "schema change must initialize fresh state before running dev_state restore"
    );
    assert_eq!(rt.state.count, 7);
    assert_eq!(rt.state.label, "draft");
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    // Next frame observes Hub::patched(), empties memo cache, and re-runs memoized view!
    rt.frame(0.0);
    assert!(
        MEMO_BUILDS.load(Ordering::Relaxed) > builds_after_first,
        "Hub::patched() must empty memos so the next frame rebuilds"
    );

    // Without dev_state attached, schema change still swaps, runs init, and wakes Hub.
    let mut plain_slot = HotViewSlot::with_hub(HotViewTable::new(10, 1, view_v1), hub);
    let mut state = DemoState {
        count: 99,
        label: "old".to_string(),
        rebuilt_from_init: false,
    };
    let no_mig = plain_slot.swap(
        HotViewTable::new(20, 2, view_v2).with_init(DemoState::init_v2),
        None,
        &mut state,
    );
    assert_eq!(
        no_mig,
        HotSwapOutcome::SchemaChangedNoMigration {
            generation: 2,
            previous_schema: 10,
            new_schema: 20,
        }
    );
    assert!(state.rebuilt_from_init);
    assert_eq!(state.count, 0);
    assert_eq!(wakes.load(Ordering::Relaxed), 2);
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