use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{FileCache, is_ignored_file, scan_sources, walk_files};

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
