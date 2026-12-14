use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    FileCache, dedup_watch_roots, is_ignored_event_path, is_ignored_file, scan_sources,
    walk_files,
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
fn walk_files_skips_root_and_nested_git_pointer_files_and_dirs() {
    let tmp = TempDir::new("worktree-and-submodules");
    let root = tmp.path();

    // Linked worktree / submodule root .git regular pointer file.
    fs::write(root.join(".git"), "gitdir: ../.git/worktrees/demo\n").unwrap();
    fs::write(root.join(".gitignore"), "/target\n").unwrap();
    fs::write(root.join(".gitmodules"), "[submodule \"vendor/dep\"]\n").unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

    // Regular project source files.
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();

    // Nested git submodule with a .git regular pointer file.
    let submod = root.join("vendor/dep");
    fs::create_dir_all(submod.join("src")).unwrap();
    fs::write(submod.join(".git"), "gitdir: ../../.git/modules/vendor/dep\n").unwrap();
    fs::write(submod.join("src/lib.rs"), "pub fn dep() {}\n").unwrap();

    // Nested repo with a .git directory.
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

    // A root that happens to sit under a `target` parent directory is NOT ignored.
    assert!(!is_ignored_event_path(&root.join("src/view.rs"), &roots));
    assert!(!is_ignored_event_path(&root.join("Cargo.toml"), &roots));

    // Nested skipped directories inside the root ARE ignored.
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
fn file_watcher_coalesces_writes_without_120ms_poll_delay() {
    use std::time::Duration;

    use super::{FileWatcher, SETTLE_WINDOW, WatchWait};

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
