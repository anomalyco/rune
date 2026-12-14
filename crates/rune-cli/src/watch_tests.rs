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

    // ProjectLayout::watch_roots produces the same non-recursive root + child-dir split.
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

    // Modify only view.rs; incremental diff inspects only view.rs and keeps main.rs Arc untouched.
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

    // Re-scanning unchanged file produces an empty diff.
    let noop = scan_incremental_paths(
        &mut cache,
        &mut baseline,
        &[("external/src/view.rs".to_string(), view_rs.clone())],
    )
    .unwrap();
    assert!(noop.is_empty());

    // Adding a new file reports added; deleting it reports removed.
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

    // Transient need_rescan() returns FullRescan ONCE and preserves event-driven mode.
    tx.send(WatchSignal::Rescan).unwrap();
    assert_eq!(
        watcher.wait_for_events(Duration::from_millis(100)),
        WatchEvent::FullRescan
    );
    assert!(
        watcher.is_event_driven(),
        "transient need_rescan() must not permanently latch fallback_polling"
    );

    // Next edit still arrives via the fast incremental Paths signal.
    let lib = PathBuf::from("/ws/src/lib.rs");
    tx.send(WatchSignal::Paths(vec![lib.clone()])).unwrap();
    assert_eq!(
        watcher.wait_for_events(Duration::from_millis(100)),
        WatchEvent::Paths(vec![lib])
    );
    assert!(watcher.is_event_driven());

    // Only a fatal watcher error latches polling fallback.
    tx.send(WatchSignal::FallbackToPoll).unwrap();
    assert_eq!(
        watcher.wait_for_events(Duration::from_millis(100)),
        WatchEvent::FullRescan
    );
    assert!(!watcher.is_event_driven());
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
    // Drain any initial FSEvents startup burst on macOS before checking idle timeout.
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
        // Rapid second write within the settle window should coalesce.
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
