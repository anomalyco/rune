use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use toml_edit::DocumentMut;

use super::members::{fallback_member_manifests, parse_metadata_members};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "rune-pins-sync-unit-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn package(root: &Path, relative: &str) {
    let dir = root.join(relative);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
}

fn relative_members(root: &Path, manifest: &str) -> Vec<String> {
    let doc: DocumentMut = manifest.parse().unwrap();
    let mut found: Vec<String> = fallback_member_manifests(root, &doc)
        .unwrap()
        .iter()
        .map(|path| {
            path.parent()
                .unwrap()
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    found.sort();
    found
}

#[test]
fn fallback_excludes_by_path_prefix_but_keeps_literal_members() {
    let tmp = TempDir::new("exclude");
    let root = &tmp.0;
    for member in [
        "apps/demo",
        "apps/old",
        "vendor/fork",
        "vendor/kept",
        "tools/gen",
    ] {
        package(root, member);
    }
    fs::create_dir_all(root.join("apps/notes")).unwrap();

    let found = relative_members(
        root,
        r#"[workspace]
members = ["apps/*", "vendor/*", "vendor/kept", "tools/gen"]
exclude = ["vendor", "./apps/old/", "tools"]
"#,
    );
    // `vendor` and `apps/old/` cover the glob-expanded folders beneath them; the literal
    // `vendor/kept` and `tools/gen` members win over their excluded parents, as Cargo's
    // `is_excluded` decides; `apps/notes` has no manifest.
    assert_eq!(found, vec!["apps/demo", "tools/gen", "vendor/kept"]);
}

#[test]
fn fallback_double_star_matches_any_depth_and_skips_target() {
    let tmp = TempDir::new("double-star");
    let root = &tmp.0;
    for member in ["crates/a", "crates/group/b", "crates/target/c"] {
        package(root, member);
    }

    let found = relative_members(root, "[workspace]\nmembers = [\"crates/**\"]\n");
    assert_eq!(found, vec!["crates/a", "crates/group/b"]);
}

#[test]
fn metadata_members_keep_only_workspace_packages() {
    let json = br#"{
        "packages": [
            {"id": "path+file:///w/app#0.1.0", "manifest_path": "/w/app/Cargo.toml"},
            {"id": "path+file:///w/helper#0.1.0", "manifest_path": "/w/helper/Cargo.toml"},
            {"id": "path+file:///elsewhere#0.1.0", "manifest_path": "/elsewhere/Cargo.toml"}
        ],
        "workspace_members": ["path+file:///w/app#0.1.0", "path+file:///w/helper#0.1.0"]
    }"#;
    assert_eq!(
        parse_metadata_members(json).unwrap(),
        vec![
            PathBuf::from("/w/app/Cargo.toml"),
            PathBuf::from("/w/helper/Cargo.toml")
        ]
    );
    assert!(parse_metadata_members(b"not json").is_err());
}
