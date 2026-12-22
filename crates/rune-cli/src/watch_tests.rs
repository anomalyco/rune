use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use crate::dev::mirror::discover_layout;

use super::{
    FileCache, FileWatcher, SETTLE_WINDOW, WatchEvent, WatchSignal, WatchWait, dedup_watch_roots,
    is_ignored_event_path, is_ignored_file, plan_watch_roots, scan_incremental_paths, scan_sources,
    scan_sources_arc, walk_files,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    #[allow(clippy::expect_used)]
    fn new(tag: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-watch-test-{tag}-{}-{id}",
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
fn is_ignored_file_skips_git_pointer_files_and_preserves_git_config_files() {
    assert!(is_ignored_file(Path::new(".git")));
    assert!(is_ignored_file(Path::new("submodules/vendor/.git")));
    assert!(is_ignored_file(Path::new(".env")));
    assert!(is_ignored_file(Path::new(".env.local")));
    assert!(is_ignored_file(Path::new("certs/dev.pem")));
    assert!(is_ignored_file(Path::new("certs/dev.key")));

    assert!(!is_ignored_file(Path::new(".gitignore")));
    assert!(!is_ignored_file(Path::new(".gitmodules")));
    assert!(!is_ignored_file(Path::new(".gitattributes")));
    assert!(!is_ignored_file(Path::new("src/main.rs")));
    assert!(!is_ignored_file(Path::new("notes.git")));
}

#[test]
fn is_ignored_file_filters_editor_swap_temp_and_backup_files() {
    for ignored in [
        ".view.rs.swp",
        "src/.view.rs.swp",
        "view.rs.swx",
        "view.rs.tmp",
        "view.rs.bak",
        "view.rs~",
        ".#view.rs",
        "src/.#view.rs",
        "#view.rs#",
        "src/#view.rs#",
        "4913",
        "src/4913",
        "view.rs___jb_tmp___",
        "src/view.rs___jb_old___",
    ] {
        assert!(
            is_ignored_file(Path::new(ignored)),
            "expected editor noise file to be ignored: {ignored}"
        );
    }

    for kept in [
        "view.rs",
        "src/view.rs",
        "4913.rs",
        "src/jb_helper.rs",
        "#not_closed.rs",
    ] {
        assert!(
            !is_ignored_file(Path::new(kept)),
            "expected source file to be kept: {kept}"
        );
    }

    let tmp = TempDir::new("editor-swap-walk");
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("view.rs"), "pub fn view() {}\n").unwrap();
    fs::write(src.join(".view.rs.swp"), "swap").unwrap();
    fs::write(src.join("#view.rs#"), "autosave").unwrap();
    fs::write(src.join(".#view.rs"), "lock").unwrap();
    fs::write(src.join("4913"), "").unwrap();
    fs::write(src.join("view.rs~"), "backup").unwrap();
    fs::write(src.join("view.rs___jb_tmp___"), "jb").unwrap();

    assert_eq!(walk_files(tmp.path()), vec!["src/view.rs"]);
}

#[test]
fn walk_files_skips_root_and_nested_git_pointer_files_and_dirs() {
    let tmp = TempDir::new("worktree-and-submodules");
    let root = tmp.path();

    fs::write(root.join(".git"), "gitdir: ../.git/worktrees/demo\n").unwrap();
    fs::write(root.join(".gitignore"), "/target\n").unwrap();
    fs::write(root.join(".gitmodules"), "[submodule \"vendor/dep\"]\n").unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();

    let submod = root.join("vendor/dep");
    fs::create_dir_all(submod.join("src")).unwrap();
    fs::write(
        submod.join(".git"),
        "gitdir: ../../.git/modules/vendor/dep\n",
    )
    .unwrap();
    fs::write(submod.join("src/lib.rs"), "pub fn dep() {}\n").unwrap();

    let nested_repo = root.join("vendor/standalone");
    fs::create_dir_all(nested_repo.join(".git/objects")).unwrap();
    fs::write(nested_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(nested_repo.join("lib.rs"), "pub fn standalone() {}\n").unwrap();

    let files = walk_files(root);
    assert_eq!(
        files,
        vec![
            ".gitignore",
            ".gitmodules",
            "Cargo.toml",
            "src/main.rs",
            "vendor/dep/src/lib.rs",
            "vendor/standalone/lib.rs",
        ]
    );
}

#[test]
fn walk_files_skips_root_git_directory() {
    let tmp = TempDir::new("root-git-dir");
    let root = tmp.path();

    fs::create_dir_all(root.join(".git/refs/heads")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/dev\n").unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

    assert_eq!(walk_files(root), vec!["Cargo.toml"]);
}

#[test]
fn scan_sources_skips_direct_git_pointer_file_entries() {
    let tmp = TempDir::new("scan-git-file");
    let root = tmp.path();
    let git_file = root.join(".git");
    let main_file = root.join("src/main.rs");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(&git_file, "gitdir: ../.git/worktrees/demo\n").unwrap();
    fs::write(&main_file, "fn main() {}\n").unwrap();

    let mut cache = FileCache::default();
    let snap = scan_sources(
        &mut cache,
        &[
            ("external/.git".to_string(), git_file),
            ("external/src/main.rs".to_string(), main_file),
        ],
    )
    .unwrap();
    assert_eq!(
        snap.keys().cloned().collect::<Vec<_>>(),
        vec!["external/src/main.rs"]
    );
}

#[test]
fn is_ignored_event_path_skips_build_and_vcs_dirs_relative_to_roots() {
    let root = PathBuf::from("/tmp/target/my-app");
    let roots = vec![root.clone()];

    assert!(!is_ignored_event_path(&root.join("src/view.rs"), &roots));
    assert!(!is_ignored_event_path(&root.join("Cargo.toml"), &roots));

    assert!(is_ignored_event_path(
        &root.join("target/debug/my_app.dll"),
        &roots
    ));
    assert!(is_ignored_event_path(&root.join(".git/index"), &roots));
    assert!(is_ignored_event_path(
        &root.join("node_modules/pkg/index.js"),
        &roots
    ));
    assert!(is_ignored_event_path(&root.join(".env.local"), &roots));
    assert!(is_ignored_event_path(&root.join("certs/dev.key"), &roots));
    assert!(is_ignored_event_path(
        &root.join("src/.view.rs.swp"),
        &roots
    ));
}

#[test]
fn dedup_watch_roots_drops_nested_duplicates() {
    let roots = vec![
        PathBuf::from("/ws/crates/app"),
        PathBuf::from("/ws"),
        PathBuf::from("/ws/crates/app"),
        PathBuf::from("/other/dep"),
    ];
    let deduped = dedup_watch_roots(&roots);
    assert_eq!(
        deduped,
        vec![PathBuf::from("/ws"), PathBuf::from("/other/dep")]
    );
}

#[test]
fn non_recursive_root_and_child_dir_watch_skips_target_and_git() {
    let tmp = TempDir::new("split-watch-roots");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("assets")).unwrap();
    fs::create_dir_all(root.join("target/debug")).unwrap();
    fs::create_dir_all(root.join(".git/objects")).unwrap();
    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    fs::create_dir_all(root.join("__pycache__")).unwrap();

    let (rec, non_rec) = plan_watch_roots(&[root.to_path_buf()], &[]);
    assert_eq!(non_rec, vec![root.to_path_buf()]);
    assert_eq!(rec, vec![root.join("assets"), root.join("src")]);
    assert!(!rec.iter().any(|p| p.ends_with("target")));
    assert!(!rec.iter().any(|p| p.ends_with(".git")));
    assert!(!rec.iter().any(|p| p.ends_with("node_modules")));
    assert!(!rec.iter().any(|p| p.ends_with("__pycache__")));

    let layout = discover_layout(&root.join("Cargo.toml")).unwrap();
    let (layout_rec, layout_non_rec) = layout.watch_roots();
    assert!(layout_non_rec.iter().any(|p| p == &layout.base));
    assert!(layout_rec.iter().any(|p| p == &layout.base.join("src")));
    assert!(layout_rec.iter().any(|p| p == &layout.base.join("assets")));
    assert!(!layout_rec.iter().any(|p| p.ends_with("target")));
    assert!(!layout_rec.iter().any(|p| p.ends_with(".git")));

    let watcher = FileWatcher::from_roots(&layout_rec, &layout_non_rec);
    if watcher.is_event_driven() {
        let (reg_rec, reg_non_rec) = watcher.registered_roots();
        assert!(reg_non_rec.iter().any(|p| p == &layout.base));
        assert!(reg_rec.iter().any(|p| p == &layout.base.join("src")));
        assert!(!reg_rec.iter().any(|p| p.ends_with("target")));
        assert!(!reg_rec.iter().any(|p| p.ends_with(".git")));
    }
}

#[test]
fn incremental_single_path_diff_avoids_full_walk_and_shares_arc_buffers() {
    let tmp = TempDir::new("incremental-diff");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    let main_rs = root.join("src/main.rs");
    let view_rs = root.join("src/view.rs");
    let extra_rs = root.join("src/extra.rs");
    fs::write(&main_rs, "fn main() {}\n").unwrap();
    fs::write(&view_rs, "pub fn v() -> u32 { 1 }\n").unwrap();

    let mut cache = FileCache::default();
    let mut baseline = scan_sources_arc(
        &mut cache,
        &[
            ("external/src/main.rs".to_string(), main_rs.clone()),
            ("external/src/view.rs".to_string(), view_rs.clone()),
        ],
    )
    .unwrap();
    let main_arc_before = Arc::clone(&baseline["external/src/main.rs"]);

    fs::write(&view_rs, "pub fn v() -> u32 { 22 }\n").unwrap();
    let diff = scan_incremental_paths(
        &mut cache,
        &mut baseline,
        &[
            ("external/src/view.rs".to_string(), view_rs.clone()),
            (
                "external/src/.view.rs.swp".to_string(),
                root.join("src/.view.rs.swp"),
            ),
        ],
    )
    .unwrap();
    assert!(diff.added.is_empty());
    assert!(diff.removed.is_empty());
    assert_eq!(diff.modified, vec!["external/src/view.rs"]);
    assert!(Arc::ptr_eq(
        &main_arc_before,
        &baseline["external/src/main.rs"]
    ));

    let noop = scan_incremental_paths(
        &mut cache,
        &mut baseline,
        &[("external/src/view.rs".to_string(), view_rs.clone())],
    )
    .unwrap();
    assert!(noop.is_empty());

    fs::write(&extra_rs, "pub fn extra() {}\n").unwrap();
    let added = scan_incremental_paths(
        &mut cache,
        &mut baseline,
        &[("external/src/extra.rs".to_string(), extra_rs.clone())],
    )
    .unwrap();
    assert_eq!(added.added, vec!["external/src/extra.rs"]);
    assert!(baseline.contains_key("external/src/extra.rs"));

    fs::remove_file(&extra_rs).unwrap();
    let removed = scan_incremental_paths(
        &mut cache,
        &mut baseline,
        &[("external/src/extra.rs".to_string(), extra_rs)],
    )
    .unwrap();
    assert_eq!(removed.removed, vec!["external/src/extra.rs"]);
    assert!(!baseline.contains_key("external/src/extra.rs"));
}

#[test]
fn need_rescan_triggers_one_shot_rescan_without_latching_polling_fallback() {
    let (tx, rx) = mpsc::channel::<WatchSignal>();
    let watcher = FileWatcher::from_test_channel(rx);
    assert!(watcher.is_event_driven());

    let view = PathBuf::from("/ws/src/view.rs");
    tx.send(WatchSignal::Paths(vec![view.clone()])).unwrap();
    assert_eq!(
        watcher.wait_for_events(Duration::from_millis(100)),
        WatchEvent::Paths(vec![view.clone()])
    );
    assert!(watcher.is_event_driven());

    tx.send(WatchSignal::Rescan).unwrap();
    assert_eq!(
        watcher.wait_for_events(Duration::from_millis(100)),
        WatchEvent::FullRescan
    );
    assert!(
        watcher.is_event_driven(),
        "transient need_rescan() must not permanently latch fallback_polling"
    );

    let lib = PathBuf::from("/ws/src/lib.rs");
    tx.send(WatchSignal::Paths(vec![lib.clone()])).unwrap();
    assert_eq!(
        watcher.wait_for_events(Duration::from_millis(100)),
        WatchEvent::Paths(vec![lib])
    );
    assert!(watcher.is_event_driven());

    tx.send(WatchSignal::FallbackToPoll).unwrap();
    assert_eq!(
        watcher.wait_for_events(Duration::from_millis(100)),
        WatchEvent::FullRescan
    );
    assert!(!watcher.is_event_driven());
}

#[test]
fn reconcile_watches_adds_new_dirs_prunes_removed_dirs_and_drops_watcher_on_fallback() {
    let tmp = TempDir::new("reconcile-and-drop");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();

    let layout = discover_layout(&root.join("Cargo.toml")).unwrap();
    let (rec, non_rec) = layout.watch_roots();
    let watcher = FileWatcher::from_roots(&rec, &non_rec);
    if !watcher.is_event_driven() {
        return;
    }
    assert!(watcher.has_live_watcher());

    // Simulate directories appearing during a kernel overflow (`need_rescan()`): `assets/` must
    // be picked up while `target/` stays excluded.
    let assets = layout.base.join("assets");
    let target = layout.base.join("target");
    fs::create_dir_all(&assets).unwrap();
    fs::create_dir_all(&target).unwrap();
    watcher.force_reconcile_for_test();
    let (reg_rec, _) = watcher.registered_roots();
    assert!(reg_rec.contains(&assets));
    assert!(!reg_rec.contains(&target));

    // Removing `assets/` and reconciling prunes the stale watch entry.
    fs::remove_dir_all(&assets).unwrap();
    watcher.force_reconcile_for_test();
    let (reg_rec_after, _) = watcher.registered_roots();
    assert!(!reg_rec_after.contains(&assets));

    // Transitioning permanently to polling drops the live OS watcher handle.
    watcher.force_polling_fallback_for_test();
    assert!(!watcher.is_event_driven());
    assert!(!watcher.has_live_watcher());
}

#[test]
fn recreated_directory_is_rewatched_and_reports_subsequent_edits() {
    let tmp = TempDir::new("dir-recreate");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();
    let view = src.join("view.rs");
    fs::write(&view, "pub fn v() -> u32 { 1 }\n").unwrap();

    let layout = discover_layout(&root.join("Cargo.toml")).unwrap();
    let (rec, non_rec) = layout.watch_roots();
    let watcher = FileWatcher::from_roots(&rec, &non_rec);
    if watcher.is_event_driven() {
        let _ = watcher.wait_for_events(Duration::from_millis(25));
    }

    // Delete `src/` completely, recreate `src/`, and settle the structural watch update.
    fs::remove_dir_all(&src).unwrap();
    let _ = watcher.wait_for_events(Duration::from_millis(120));
    fs::create_dir_all(&src).unwrap();
    fs::write(&view, "pub fn v() -> u32 { 2 }\n").unwrap();
    let _ = watcher.wait_for_events(Duration::from_millis(200));

    // Subsequent edit inside the recreated `src/` must still be observed.
    let writer_path = view.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&writer_path, "pub fn v() -> u32 { 3 }\n").unwrap();
    });
    let ev = watcher.wait_for_events(Duration::from_secs(2));
    handle.join().unwrap();
    assert_ne!(ev, WatchEvent::Timeout);
    assert_eq!(
        fs::read_to_string(&view).unwrap(),
        "pub fn v() -> u32 { 3 }\n"
    );
}

#[test]
fn atomic_save_via_temp_rename_delivers_target_path_and_updates_incremental_diff() {
    let tmp = TempDir::new("atomic-rename-save");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    let view = root.join("src/view.rs");
    fs::write(&view, "pub fn v() -> u32 { 1 }\n").unwrap();

    let layout = discover_layout(&root.join("Cargo.toml")).unwrap();
    let (rec, non_rec) = layout.watch_roots();
    let watcher = FileWatcher::from_roots(&rec, &non_rec);
    let mut cache = FileCache::default();
    let mut baseline = scan_sources_arc(&mut cache, &layout.source_entries()).unwrap();

    if watcher.is_event_driven() {
        let _ = watcher.wait_for_events(Duration::from_millis(25));
    }

    let tmp_file = root.join("src/.view.rs.tmp");
    let target = view.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&tmp_file, "pub fn v() -> u32 { 42 }\n").unwrap();
        fs::rename(&tmp_file, &target).unwrap();
    });
    let ev = watcher.wait_for_events(Duration::from_secs(2));
    handle.join().unwrap();

    match ev {
        WatchEvent::Paths(paths) => {
            assert!(
                paths.iter().all(|p| !is_ignored_file(p)),
                "temp file must be filtered out: {paths:?}"
            );
            let candidates: Vec<(String, PathBuf)> = paths
                .iter()
                .filter_map(|p| layout.key_for_path(p).map(|k| (k, p.clone())))
                .collect();
            let diff = scan_incremental_paths(&mut cache, &mut baseline, &candidates).unwrap();
            assert_eq!(diff.modified, vec!["external/src/view.rs"]);
        }
        WatchEvent::FullRescan => {
            let next = scan_sources_arc(&mut cache, &layout.source_entries()).unwrap();
            assert_eq!(
                next["external/src/view.rs"].as_ref(),
                b"pub fn v() -> u32 { 42 }\n"
            );
        }
        WatchEvent::Timeout => panic!("expected filesystem event after atomic save-via-rename"),
    }
}

#[test]
fn file_watcher_coalesces_writes_without_120ms_poll_delay() {
    assert!(SETTLE_WINDOW >= Duration::from_millis(5));
    assert!(SETTLE_WINDOW <= Duration::from_millis(10));

    let tmp = TempDir::new("event-watch");
    let root = tmp.path().to_path_buf();
    fs::create_dir_all(root.join("src")).unwrap();
    let target_file = root.join("src/view.rs");
    fs::write(&target_file, "pub fn view() -> u32 { 1 }\n").unwrap();

    let watcher = FileWatcher::from_roots(&[root.clone()], &[]);
    if watcher.is_event_driven() {
        let _ = watcher.wait_for_change(Duration::from_millis(20));
        assert_eq!(
            watcher.wait_for_change(Duration::from_millis(25)),
            WatchWait::Timeout
        );
    }

    let writer_path = target_file.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&writer_path, "pub fn view() -> u32 { 2 }\n").unwrap();
        fs::write(&writer_path, "pub fn view() -> u32 { 3 }\n").unwrap();
    });

    let wait = watcher.wait_for_change(Duration::from_secs(2));
    handle.join().unwrap();
    assert_eq!(wait, WatchWait::Changed);
    assert_eq!(
        fs::read_to_string(&target_file).unwrap(),
        "pub fn view() -> u32 { 3 }\n"
    );
}

#[test]
fn scan_sources_arc_reuses_cached_keys_and_arcs_on_clean_scan() {
    let tmp = TempDir::new("arc-key-reuse");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    let main_rs = root.join("src/main.rs");
    let view_rs = root.join("src/view.rs");
    let drop_rs = root.join("src/drop_me.rs");
    fs::write(&main_rs, "fn main() {}\n").unwrap();
    fs::write(&view_rs, "pub fn view() -> u32 { 1 }\n").unwrap();
    fs::write(&drop_rs, "pub fn old() {}\n").unwrap();

    let mut cache = FileCache::default();
    let snap1 = scan_sources_arc(
        &mut cache,
        &[
            ("external/src/drop_me.rs".to_string(), drop_rs),
            ("external/src/main.rs".to_string(), main_rs.clone()),
            ("external/src/view.rs".to_string(), view_rs.clone()),
        ],
    )
    .unwrap();

    let (main_key, (_, main_arc)) = cache.entries.get_key_value("external/src/main.rs").unwrap();
    let main_key_ptr = main_key.as_ptr();
    let main_arc_before = Arc::clone(main_arc);
    assert!(Arc::ptr_eq(&main_arc_before, &snap1["external/src/main.rs"]));

    let (view_key, (_, view_arc)) = cache.entries.get_key_value("external/src/view.rs").unwrap();
    let view_key_ptr = view_key.as_ptr();
    let view_arc_before = Arc::clone(view_arc);

    // Change byte length so `FileStamp` advances even on coarse-mtime filesystems.
    fs::write(&view_rs, "pub fn view() -> u32 { 222 }\n").unwrap();

    let snap2 = scan_sources_arc(
        &mut cache,
        &[
            ("external/src/main.rs".to_string(), main_rs.clone()),
            ("external/src/view.rs".to_string(), view_rs.clone()),
        ],
    )
    .unwrap();

    let (main_key_after, (_, main_arc_after)) =
        cache.entries.get_key_value("external/src/main.rs").unwrap();
    assert_eq!(main_key_after.as_ptr(), main_key_ptr);
    assert!(Arc::ptr_eq(&main_arc_before, main_arc_after));
    assert!(Arc::ptr_eq(&main_arc_before, &snap2["external/src/main.rs"]));

    let (view_key_after, (_, view_arc_after)) =
        cache.entries.get_key_value("external/src/view.rs").unwrap();
    assert_eq!(view_key_after.as_ptr(), view_key_ptr);
    assert!(!Arc::ptr_eq(&view_arc_before, view_arc_after));
    assert_eq!(
        snap2["external/src/view.rs"].as_ref(),
        b"pub fn view() -> u32 { 222 }\n"
    );

    assert!(!cache.entries.contains_key("external/src/drop_me.rs"));
    assert!(!snap2.contains_key("external/src/drop_me.rs"));

    // Duplicate keys retain last-writer-wins semantics even when a changed entry precedes an
    // unchanged one matching the cache.
    let dup_reuse = scan_sources_arc(
        &mut cache,
        &[
            ("external/src/main.rs".to_string(), view_rs.clone()),
            ("external/src/main.rs".to_string(), main_rs.clone()),
        ],
    )
    .unwrap();
    assert!(Arc::ptr_eq(&main_arc_before, &dup_reuse["external/src/main.rs"]));
    let (dup_key_after, (_, dup_arc_after)) =
        cache.entries.get_key_value("external/src/main.rs").unwrap();
    assert_eq!(dup_key_after.as_ptr(), main_key_ptr);
    assert!(Arc::ptr_eq(&main_arc_before, dup_arc_after));

    let dup_replace = scan_sources_arc(
        &mut cache,
        &[
            ("external/src/main.rs".to_string(), main_rs),
            ("external/src/main.rs".to_string(), view_rs),
        ],
    )
    .unwrap();
    assert_eq!(
        dup_replace["external/src/main.rs"].as_ref(),
        b"pub fn view() -> u32 { 222 }\n"
    );
    let (rep_key_after, _) = cache.entries.get_key_value("external/src/main.rs").unwrap();
    assert_eq!(rep_key_after.as_ptr(), main_key_ptr);
}

#[test]
fn scan_sources_arc_leaves_cache_untouched_when_read_fails_mid_scan() {
    let tmp = TempDir::new("arc-err-atomic");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    let a_rs = root.join("src/a.rs");
    let b_rs = root.join("src/b.rs");
    let c_rs = root.join("src/c.rs");
    let new_rs = root.join("src/new.rs");
    let bad_dir = root.join("src/unreadable_dir");
    fs::write(&a_rs, "pub fn a() {}\n").unwrap();
    fs::write(&b_rs, "pub fn b() -> u32 { 1 }\n").unwrap();
    fs::write(&c_rs, "pub fn c() {}\n").unwrap();

    let mut cache = FileCache::default();
    let initial = scan_sources_arc(
        &mut cache,
        &[
            ("external/src/a.rs".to_string(), a_rs.clone()),
            ("external/src/b.rs".to_string(), b_rs.clone()),
            ("external/src/c.rs".to_string(), c_rs),
        ],
    );
    assert!(initial.is_ok());

    let (a_key, (_, a_arc)) = cache.entries.get_key_value("external/src/a.rs").unwrap();
    let a_key_ptr = a_key.as_ptr();
    let a_arc_before = Arc::clone(a_arc);
    let (b_key, (_, b_arc)) = cache.entries.get_key_value("external/src/b.rs").unwrap();
    let b_key_ptr = b_key.as_ptr();
    let b_arc_before = Arc::clone(b_arc);
    let (c_key, (_, c_arc)) = cache.entries.get_key_value("external/src/c.rs").unwrap();
    let c_key_ptr = c_key.as_ptr();
    let c_arc_before = Arc::clone(c_arc);

    // Modify `b.rs` (new length), add `new.rs`, omit `c.rs`, and pass a directory last so
    // `fs::metadata` succeeds while `fs::read` fails on Unix (including root) and Windows.
    fs::write(&b_rs, "pub fn b() -> u32 { 9999 }\n").unwrap();
    fs::write(&new_rs, "pub fn added() {}\n").unwrap();
    fs::create_dir(&bad_dir).unwrap();

    let failed = scan_sources_arc(
        &mut cache,
        &[
            ("external/src/a.rs".to_string(), a_rs),
            ("external/src/b.rs".to_string(), b_rs),
            ("external/src/new.rs".to_string(), new_rs),
            ("external/src/unreadable_dir".to_string(), bad_dir),
        ],
    );
    assert!(failed.is_err());

    assert_eq!(cache.entries.len(), 3);
    let (a_key_after, (_, a_arc_after)) = cache.entries.get_key_value("external/src/a.rs").unwrap();
    assert_eq!(a_key_after.as_ptr(), a_key_ptr);
    assert!(Arc::ptr_eq(&a_arc_before, a_arc_after));

    let (b_key_after, (_, b_arc_after)) = cache.entries.get_key_value("external/src/b.rs").unwrap();
    assert_eq!(b_key_after.as_ptr(), b_key_ptr);
    assert!(Arc::ptr_eq(&b_arc_before, b_arc_after));
    assert_eq!(b_arc_after.as_ref(), b"pub fn b() -> u32 { 1 }\n");

    let (c_key_after, (_, c_arc_after)) = cache.entries.get_key_value("external/src/c.rs").unwrap();
    assert_eq!(c_key_after.as_ptr(), c_key_ptr);
    assert!(Arc::ptr_eq(&c_arc_before, c_arc_after));

    assert!(!cache.entries.contains_key("external/src/new.rs"));
    assert!(!cache.entries.contains_key("external/src/unreadable_dir"));
}

#[test]
fn scan_incremental_paths_removes_child_when_parent_becomes_file() {
    let tmp = TempDir::new("parent-to-file");
    let root = tmp.path();
    let sub = root.join("src/sub");
    fs::create_dir_all(&sub).unwrap();
    let leaf = sub.join("leaf.rs");
    fs::write(&leaf, "pub fn leaf() {}\n").unwrap();

    let mut cache = FileCache::default();
    let mut baseline = scan_sources_arc(
        &mut cache,
        &[("external/src/sub/leaf.rs".to_string(), leaf.clone())],
    )
    .unwrap();

    fs::remove_dir_all(&sub).unwrap();
    fs::write(&sub, "pub fn file() {}\n").unwrap();

    let diff = scan_incremental_paths(
        &mut cache,
        &mut baseline,
        &[("external/src/sub/leaf.rs".to_string(), leaf)],
    )
    .unwrap();
    assert!(diff.added.is_empty());
    assert!(diff.modified.is_empty());
    assert_eq!(diff.removed, vec!["external/src/sub/leaf.rs"]);
    assert!(!baseline.contains_key("external/src/sub/leaf.rs"));
    assert!(!cache.entries.contains_key("external/src/sub/leaf.rs"));
}

#[cfg(unix)]
#[test]
fn scan_incremental_paths_removes_tracked_file_replaced_by_symlink() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("file-to-symlink");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    let main_rs = root.join("src/main.rs");
    let view_rs = root.join("src/view.rs");
    let dangling_rs = root.join("src/dangling.rs");
    let target_rs = root.join("src/target.rs");
    fs::write(&main_rs, "fn main() {}\n").unwrap();
    fs::write(&view_rs, "pub fn v() -> u32 { 1 }\n").unwrap();
    fs::write(&dangling_rs, "pub fn d() {}\n").unwrap();
    fs::write(&target_rs, "pub fn v() -> u32 { 2 }\n").unwrap();

    let mut cache = FileCache::default();
    let mut baseline = scan_sources_arc(
        &mut cache,
        &[
            ("external/src/dangling.rs".to_string(), dangling_rs.clone()),
            ("external/src/main.rs".to_string(), main_rs),
            ("external/src/view.rs".to_string(), view_rs.clone()),
        ],
    )
    .unwrap();

    fs::remove_file(&view_rs).unwrap();
    symlink(&target_rs, &view_rs).unwrap();
    fs::remove_file(&dangling_rs).unwrap();
    symlink(root.join("src/missing_target.rs"), &dangling_rs).unwrap();
    let untracked_link = root.join("src/untracked_link.rs");
    symlink(&target_rs, &untracked_link).unwrap();

    let diff = scan_incremental_paths(
        &mut cache,
        &mut baseline,
        &[
            ("external/src/view.rs".to_string(), view_rs),
            ("external/src/dangling.rs".to_string(), dangling_rs),
            ("external/src/untracked_link.rs".to_string(), untracked_link),
        ],
    )
    .unwrap();
    assert!(diff.added.is_empty());
    assert!(diff.modified.is_empty());
    assert_eq!(
        diff.removed,
        vec!["external/src/view.rs", "external/src/dangling.rs"]
    );
    assert!(!baseline.contains_key("external/src/view.rs"));
    assert!(!cache.entries.contains_key("external/src/view.rs"));
    assert!(!baseline.contains_key("external/src/dangling.rs"));
    assert!(!cache.entries.contains_key("external/src/dangling.rs"));
    assert!(!baseline.contains_key("external/src/untracked_link.rs"));
    assert!(baseline.contains_key("external/src/main.rs"));
    assert!(cache.entries.contains_key("external/src/main.rs"));
}
