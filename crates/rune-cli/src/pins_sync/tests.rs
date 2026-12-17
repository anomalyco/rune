use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_toml::DocumentMut;

use super::members::{fallback_member_manifests, parse_metadata_members};
use super::{ManifestUpdate, SyncPlan, apply_plan_with_cargo};
use crate::DEFAULT_REPO_URL;
use crate::pins::{
    RUNE_PIN_FILE, RunePin, UnusedPatchLeak, check_pins, find_unused_patch_leaks,
};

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

const TEST_REV: &str = "2222222222222222222222222222222222222222";

fn rune_urls() -> BTreeSet<String> {
    BTreeSet::from([DEFAULT_REPO_URL.to_string()])
}

fn lock_header() -> String {
    format!(
        r#"version = 4

[[package]]
name = "rune"
version = "0.0.1"
source = "git+{DEFAULT_REPO_URL}?rev={TEST_REV}#{TEST_REV}"
"#
    )
}

fn crates_io_pkg(name: &str, version: &str) -> String {
    format!(
        "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
    )
}

fn rune_git_pkg(name: &str, version: &str) -> String {
    format!(
        "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"git+{DEFAULT_REPO_URL}?rev={TEST_REV}#{TEST_REV}\"\n"
    )
}

fn unused_patch_table(name: &str, version: &str) -> String {
    format!(
        "\n[[patch.unused]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"git+{DEFAULT_REPO_URL}?rev={TEST_REV}#{TEST_REV}\"\n"
    )
}

#[test]
fn find_unused_patch_leaks_detects_single_compatible_registry_leak() {
    let lock = format!(
        "{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "30.0.2"),
        unused_patch_table("wgpu", "30.0.1")
    );
    let required = BTreeSet::from(["wgpu"]);
    let leaks = find_unused_patch_leaks(&lock, &rune_urls(), &required).unwrap();
    assert_eq!(
        leaks,
        vec![UnusedPatchLeak {
            name: "wgpu".to_string(),
            registry_versions: vec!["30.0.2".to_string()],
            patch_version: "30.0.1".to_string(),
        }]
    );
}

#[test]
fn find_unused_patch_leaks_respects_semver_major_boundaries() {
    // Disjoint major `0.20.0` stays untouched; only compatible `30.0.2` is reported.
    let mixed = format!(
        "{}{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "0.20.0"),
        crates_io_pkg("wgpu", "30.0.2"),
        unused_patch_table("wgpu", "30.0.1")
    );
    let required = BTreeSet::from(["wgpu"]);
    let leaks = find_unused_patch_leaks(&mixed, &rune_urls(), &required).unwrap();
    assert_eq!(
        leaks,
        vec![UnusedPatchLeak {
            name: "wgpu".to_string(),
            registry_versions: vec!["30.0.2".to_string()],
            patch_version: "30.0.1".to_string(),
        }]
    );

    // An incompatible crates.io copy alone produces zero leaks.
    let disjoint_only = format!(
        "{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "0.20.0"),
        unused_patch_table("wgpu", "30.0.1")
    );
    assert!(
        find_unused_patch_leaks(&disjoint_only, &rune_urls(), &required)
            .unwrap()
            .is_empty()
    );

    // Multiple fully-versioned unused patches that are all incompatible with the only
    // crates.io copy (`0.20.0` beside unused `30.0.1` + `30.0.2`) produce zero leaks.
    let disjoint_multi_unused = format!(
        "{}{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "0.20.0"),
        unused_patch_table("wgpu", "30.0.1"),
        unused_patch_table("wgpu", "30.0.2")
    );
    assert!(
        find_unused_patch_leaks(&disjoint_multi_unused, &rune_urls(), &required)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn find_unused_patch_leaks_handles_inline_unused_tables_and_already_applied_patches() {
    let inline = format!(
        "{}{}\n[patch]\nunused = [{{ name = \"wgpu\", version = \"30.0.1\", source = \"git+{DEFAULT_REPO_URL}?rev={TEST_REV}#{TEST_REV}\" }}]\n",
        lock_header(),
        crates_io_pkg("wgpu", "30.0.2")
    );
    let required = BTreeSet::from(["wgpu"]);
    let leaks = find_unused_patch_leaks(&inline, &rune_urls(), &required).unwrap();
    assert_eq!(
        leaks,
        vec![UnusedPatchLeak {
            name: "wgpu".to_string(),
            registry_versions: vec!["30.0.2".to_string()],
            patch_version: "30.0.1".to_string(),
        }]
    );

    let applied = format!("{}{}", lock_header(), rune_git_pkg("wgpu", "30.0.1"));
    assert!(
        find_unused_patch_leaks(&applied, &rune_urls(), &required)
            .unwrap()
            .is_empty()
    );

    // Multiple distinct unused patch versions surface an actionable diagnostic instead of guessing.
    let ambiguous = format!(
        "{}{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "30.0.2"),
        unused_patch_table("wgpu", "30.0.0"),
        unused_patch_table("wgpu", "30.0.1")
    );
    let err = find_unused_patch_leaks(&ambiguous, &rune_urls(), &required).unwrap_err();
    assert!(err.contains("wgpu"), "unexpected error: {err}");
    assert!(err.contains("30.0.0"), "unexpected error: {err}");
    assert!(err.contains("30.0.1"), "unexpected error: {err}");
}

fn make_fake_cargo_reconciler(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let p = dir.join("fake-cargo.cmd");
        let script = "@echo off\r\n\
            setlocal\r\n\
            set \"CMD=%~1\"\r\n\
            :loop\r\n\
            if \"%~1\"==\"\" goto done\r\n\
            >> cargo-calls.log echo(%~1\r\n\
            shift\r\n\
            goto loop\r\n\
            :done\r\n\
            >> cargo-calls.log echo(---\r\n\
            if \"%CMD%\"==\"metadata\" copy /y lock-after-metadata.toml Cargo.lock >nul\r\n\
            if \"%CMD%\"==\"update\" copy /y lock-after-update.toml Cargo.lock >nul\r\n\
            exit /b 0\r\n";
        fs::write(&p, script).unwrap();
        p
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("fake-cargo");
        let script = "#!/bin/sh\n\
            cmd=\"$1\"\n\
            for arg in \"$@\"; do\n\
              printf '%s\\n' \"$arg\" >> cargo-calls.log\n\
            done\n\
            printf '%s\\n' \"---\" >> cargo-calls.log\n\
            if [ \"$cmd\" = \"metadata\" ]; then\n\
              cp lock-after-metadata.toml Cargo.lock\n\
            elif [ \"$cmd\" = \"update\" ]; then\n\
              cp lock-after-update.toml Cargo.lock\n\
            fi\n\
            exit 0\n";
        fs::write(&p, script).unwrap();
        let mut perms = fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&p, perms).unwrap();
        p
    }
}

fn parse_cargo_calls(log_path: &Path) -> Vec<Vec<String>> {
    let Ok(text) = fs::read_to_string(log_path) else {
        return Vec::new();
    };
    let mut calls = Vec::new();
    let mut current = Vec::new();
    for line in text.lines() {
        if line == "---" {
            calls.push(std::mem::take(&mut current));
        } else {
            current.push(line.to_string());
        }
    }
    calls
}

#[test]
fn apply_plan_reconciles_unused_patch_leaks_and_skips_cargo_on_dry_run_and_no_lock() {
    let tmp = TempDir::new("reconcile-unused");
    let ws = tmp.0.join("app");
    let bin_dir = tmp.0.join("bin");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();

    let manifest_path = ws.join("Cargo.toml");
    let manifest_text = format!(
        r#"[package]
name = "demo"
version = "0.1.0"
edition = "2024"

[dependencies]
rune = {{ git = "{DEFAULT_REPO_URL}", rev = "{TEST_REV}" }}

[patch.crates-io]
wgpu = {{ git = "{DEFAULT_REPO_URL}", rev = "{TEST_REV}" }}
"#
    );
    fs::write(&manifest_path, &manifest_text).unwrap();

    let lock_after_metadata = format!(
        "{}{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "0.20.0"),
        crates_io_pkg("wgpu", "30.0.2"),
        unused_patch_table("wgpu", "30.0.1")
    );
    let lock_after_update = format!(
        "{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "0.20.0"),
        rune_git_pkg("wgpu", "30.0.1")
    );
    fs::write(ws.join("lock-after-metadata.toml"), &lock_after_metadata).unwrap();
    fs::write(ws.join("lock-after-update.toml"), &lock_after_update).unwrap();

    let fake_cargo = make_fake_cargo_reconciler(&bin_dir);
    let required = vec!["wgpu".to_string()];
    let plan = SyncPlan {
        workspace_root: ws.clone(),
        rev: TEST_REV.to_string(),
        required_patches: required.clone(),
        manifests: vec![ManifestUpdate {
            path: manifest_path.clone(),
            text: manifest_text.clone(),
        }],
        pin_path: ws.join(RUNE_PIN_FILE),
        pin_text: RunePin::new(TEST_REV, &required).render(),
        peer: None,
    };
    let log_path = ws.join("cargo-calls.log");

    // `--dry-run` and `--no-lock` must invoke zero `cargo` calls.
    apply_plan_with_cargo(&plan, true, false, fake_cargo.as_os_str()).unwrap();
    assert!(parse_cargo_calls(&log_path).is_empty());
    apply_plan_with_cargo(&plan, false, true, fake_cargo.as_os_str()).unwrap();
    assert!(parse_cargo_calls(&log_path).is_empty());

    // Normal sync runs `cargo metadata`, sees leaked `wgpu 30.0.2` beside unused `30.0.1`,
    // and runs `cargo update --manifest-path <manifest> -p wgpu@30.0.2 --precise 30.0.1`.
    apply_plan_with_cargo(&plan, false, false, fake_cargo.as_os_str()).unwrap();
    let manifest_str = manifest_path.to_string_lossy().into_owned();
    assert_eq!(
        parse_cargo_calls(&log_path),
        vec![
            vec![
                "metadata".to_string(),
                "--format-version".to_string(),
                "1".to_string(),
                "--manifest-path".to_string(),
                manifest_str.clone(),
            ],
            vec![
                "update".to_string(),
                "--manifest-path".to_string(),
                manifest_str,
                "-p".to_string(),
                "wgpu@30.0.2".to_string(),
                "--precise".to_string(),
                "30.0.1".to_string(),
            ],
        ]
    );

    let final_lock = fs::read_to_string(ws.join("Cargo.lock")).unwrap();
    let problems = check_pins(&manifest_text, &required, Some(&final_lock), None).unwrap();
    assert!(
        problems.is_empty(),
        "expected 0 pin issues after sync, got: {problems:?}"
    );
}

#[test]
fn apply_plan_errors_when_cargo_update_leaves_unused_patch_unresolved() {
    let tmp = TempDir::new("reconcile-no-progress");
    let ws = tmp.0.join("app");
    let bin_dir = tmp.0.join("bin");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();

    let manifest_path = ws.join("Cargo.toml");
    let manifest_text = format!(
        r#"[package]
name = "demo"
version = "0.1.0"
edition = "2024"

[dependencies]
rune = {{ git = "{DEFAULT_REPO_URL}", rev = "{TEST_REV}" }}

[patch.crates-io]
wgpu = {{ git = "{DEFAULT_REPO_URL}", rev = "{TEST_REV}" }}
"#
    );
    fs::write(&manifest_path, &manifest_text).unwrap();

    // Fake `cargo update` exits 0 without changing `Cargo.lock`.
    let unresolved_lock = format!(
        "{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "30.0.2"),
        unused_patch_table("wgpu", "30.0.1")
    );
    fs::write(ws.join("lock-after-metadata.toml"), &unresolved_lock).unwrap();
    fs::write(ws.join("lock-after-update.toml"), &unresolved_lock).unwrap();

    let fake_cargo = make_fake_cargo_reconciler(&bin_dir);
    let required = vec!["wgpu".to_string()];
    let plan = SyncPlan {
        workspace_root: ws.clone(),
        rev: TEST_REV.to_string(),
        required_patches: required.clone(),
        manifests: vec![ManifestUpdate {
            path: manifest_path,
            text: manifest_text,
        }],
        pin_path: ws.join(RUNE_PIN_FILE),
        pin_text: RunePin::new(TEST_REV, &required).render(),
        peer: None,
    };

    let err = apply_plan_with_cargo(&plan, false, false, fake_cargo.as_os_str()).unwrap_err();
    assert!(
        err.message.contains("unresolved")
            && err.message.contains("wgpu@30.0.2")
            && err.message.contains("30.0.1"),
        "expected unresolved-leak diagnostic, got: {}",
        err.message
    );
    // Attempts `metadata` once and `update` once, then fails instead of looping or returning Ok.
    assert_eq!(parse_cargo_calls(&ws.join("cargo-calls.log")).len(), 2);
}

#[test]
fn find_unused_patch_leaks_rejects_unversioned_unused_entries_even_beside_disjoint_majors() {
    let unversioned_unused = format!(
        "\n[[patch.unused]]\nname = \"wgpu\"\nsource = \"git+{DEFAULT_REPO_URL}?rev={TEST_REV}#{TEST_REV}\"\n"
    );
    let required = BTreeSet::from(["wgpu"]);

    // Mixed unversioned + versioned unused entries beside a disjoint major (`0.20.0`) must
    // surface an ambiguity error and never emit a `--precise 30.0.1` target for `wgpu@0.20.0`.
    let mixed_unversioned = format!(
        "{}{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "0.20.0"),
        unversioned_unused,
        unused_patch_table("wgpu", "30.0.1")
    );
    let err = find_unused_patch_leaks(&mixed_unversioned, &rune_urls(), &required).unwrap_err();
    assert!(
        err.contains("wgpu") && err.contains("without a version"),
        "unexpected error: {err}"
    );

    // Unversioned unused entry alone beside a registry copy also fails as ambiguous.
    let unversioned_only = format!(
        "{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "0.20.0"),
        unversioned_unused
    );
    let err = find_unused_patch_leaks(&unversioned_only, &rune_urls(), &required).unwrap_err();
    assert!(
        err.contains("wgpu") && err.contains("without a version"),
        "unexpected error: {err}"
    );
}

#[test]
fn check_pins_skips_precise_hint_when_unused_patch_major_is_incompatible() {
    let manifest_text = format!(
        r#"[package]
name = "demo"
version = "0.1.0"
edition = "2024"

[dependencies]
rune = {{ git = "{DEFAULT_REPO_URL}", rev = "{TEST_REV}" }}

[patch.crates-io]
wgpu = {{ git = "{DEFAULT_REPO_URL}", rev = "{TEST_REV}" }}
"#
    );
    let required = vec!["wgpu".to_string()];

    // `wgpu 30.0.2` leaks beside active patched `30.0.1`, while the only unused patch is an
    // incompatible `29.0.1`: `check_pins` must flag the leak without suggesting `--precise 29.0.1`.
    let incompatible_unused = format!(
        "{}{}{}{}",
        lock_header(),
        rune_git_pkg("wgpu", "30.0.1"),
        crates_io_pkg("wgpu", "30.0.2"),
        unused_patch_table("wgpu", "29.0.1")
    );
    let problems =
        check_pins(&manifest_text, &required, Some(&incompatible_unused), None).unwrap();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("wgpu 30.0.2 resolves from crates.io"));
    assert!(
        !problems[0].contains("--precise"),
        "must not suggest incompatible --precise target: {problems:?}"
    );

    // Compatible unused patch (`30.0.1`) still emits the disambiguated `@<ver>` repair hint.
    let compatible_unused = format!(
        "{}{}{}",
        lock_header(),
        crates_io_pkg("wgpu", "30.0.2"),
        unused_patch_table("wgpu", "30.0.1")
    );
    let problems =
        check_pins(&manifest_text, &required, Some(&compatible_unused), None).unwrap();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains("cargo update -p wgpu@30.0.2 --precise 30.0.1"),
        "{problems:?}"
    );
}
