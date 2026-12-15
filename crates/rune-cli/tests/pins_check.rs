#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_cli::pins::{RUNE_PIN_FILE, RunePin, check_pinned_rev, check_pins, read_rune_pin};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

const RUNE_URL: &str = "https://github.com/anomalyco/rune";
const NEW_REV: &str = "2222222222222222222222222222222222222222";
const OTHER_REV: &str = "6666666666666666666666666666666666666666";
const PATCHES: [&str; 3] = ["naga", "wgpu-hal", "winit"];

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-pins-check-test-{tag}-{}-{id}",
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

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

/// An app manifest pinned to `rev` with Rune's three test patches.
fn pinned_manifest(rev: &str) -> String {
    let mut text = format!(
        r#"[package]
name = "pin-app"
version = "0.1.0"
edition = "2024"

[dependencies]
rune = {{ git = "{RUNE_URL}", rev = "{rev}" }}

[patch.crates-io]
"#
    );
    for patch in PATCHES {
        text.push_str(&format!(
            "{patch} = {{ git = \"{RUNE_URL}\", rev = \"{rev}\" }}\n"
        ));
    }
    text
}

fn required() -> Vec<String> {
    PATCHES.map(str::to_string).to_vec()
}

/// A lockfile with Rune and `winit` from the git patch, plus `extra` packages.
fn lock_with(extra: &str) -> String {
    format!(
        r#"version = 4

[[package]]
name = "rune"
version = "0.0.1"
source = "git+{RUNE_URL}?rev={NEW_REV}#{NEW_REV}"

[[package]]
name = "winit"
version = "0.30.13"
source = "git+{RUNE_URL}?rev={NEW_REV}#{NEW_REV}"
{extra}"#
    )
}

fn registry_package(name: &str, version: &str) -> String {
    format!(
        "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
    )
}

#[test]
fn pin_file_checks_rev_mismatch_and_offline_cli_paths() {
    let tmp = TempDir::new("pin-check");
    let app = tmp.path().join("app");
    let manifest = app.join("Cargo.toml");
    let text = pinned_manifest(NEW_REV);
    write(&manifest, &text);
    write(&app.join("src/lib.rs"), "");

    let pin = RunePin::new(NEW_REV, &required());
    write(&app.join(RUNE_PIN_FILE), &pin.render());

    let loaded = read_rune_pin(&app.join(RUNE_PIN_FILE)).unwrap().unwrap();
    assert_eq!(loaded, pin);
    assert!(check_pinned_rev(&text, &pin.rev).unwrap().is_empty());
    assert!(
        check_pins(&text, &pin.required_patches, None, None)
            .unwrap()
            .is_empty()
    );

    let mismatched = text.replace(NEW_REV, OTHER_REV);
    let problems = check_pinned_rev(&mismatched, &pin.rev).unwrap();
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("does not match .rune-pin.json")),
        "unexpected problems: {problems:?}"
    );

    // The binary uses .rune-pin.json for a fully offline check, with no --rune-manifest.
    let exe = env!("CARGO_BIN_EXE_rune");
    let manifest_arg = manifest.to_str().unwrap();
    for command in [["check", "--pins-only"], ["pins", "check"]] {
        let output = Command::new(exe)
            .args(command)
            .args(["--manifest-path", manifest_arg])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{command:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // A stale pin fails without network access and names the fix.
    write(
        &app.join(RUNE_PIN_FILE),
        &RunePin::new(OTHER_REV, &pin.required_patches).render(),
    );
    let output = Command::new(exe)
        .args(["pins", "check", "--manifest-path", manifest_arg])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("rune pins sync"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn pinned_rev_comparison_ignores_hex_case_and_accepts_abbreviations() {
    let upper = pinned_manifest(&NEW_REV.to_ascii_uppercase().replace('2', "A"));
    let pin = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    assert!(check_pinned_rev(&upper, pin).unwrap().is_empty());
    assert!(
        check_pinned_rev(&pinned_manifest("AAAAAAA"), pin)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        check_pinned_rev(&pinned_manifest("bbbbbbb"), pin)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn registry_leak_check_allows_other_majors_but_flags_compatible_or_unpatched_copies() {
    let text = pinned_manifest(NEW_REV);
    let leak_problems = |lock: &str| -> Vec<String> {
        check_pins(&text, &required(), Some(lock), None)
            .unwrap()
            .into_iter()
            .filter(|problem| problem.contains("resolves from crates.io"))
            .collect()
    };

    // The patch applied: winit 0.30 comes from git, and nothing else of a patched name is locked.
    assert!(leak_problems(&lock_with("")).is_empty());

    // Another crate pulls an older, incompatible winit from crates.io: patches don't cover it.
    assert!(leak_problems(&lock_with(&registry_package("winit", "0.29.15"))).is_empty());

    // A compatible crates.io winit beside the patched one means the patch missed it.
    let problems = leak_problems(&lock_with(&registry_package("winit", "0.30.5")));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("winit 0.30.5 resolves from crates.io"));

    // A patched name that resolved only from crates.io means the patch never applied.
    let problems = leak_problems(&lock_with(&registry_package("naga", "27.0.3")));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("naga 27.0.3 resolves from crates.io"));

    // Sparse crates.io index leaks are flagged the same way.
    let sparse_naga = "\n[[package]]\nname = \"naga\"\nversion = \"27.0.3\"\nsource = \"sparse+https://index.crates.io/\"\n";
    let problems = leak_problems(&lock_with(sparse_naga));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("naga 27.0.3 resolves from crates.io"));

    // An unused patch with a newer compatible crates.io package suggests `--precise <patched>`.
    let unused_naga = format!(
        "{}\n[[patch.unused]]\nname = \"naga\"\nversion = \"27.0.1\"\nsource = \"git+{RUNE_URL}?rev={NEW_REV}#{NEW_REV}\"\n",
        registry_package("naga", "27.0.2")
    );
    let problems = leak_problems(&lock_with(&unused_naga));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("naga 27.0.2 resolves from crates.io"));
    assert!(
        problems[0].contains("cargo update -p naga@27.0.2 --precise 27.0.1"),
        "{problems:?}"
    );

    // Inline `[patch]\nunused = [{ ... }]` syntax is handled identically.
    let inline_unused = format!(
        "{}\n[patch]\nunused = [{{ name = \"naga\", version = \"27.0.1\", source = \"git+{RUNE_URL}?rev={NEW_REV}#{NEW_REV}\" }}]\n",
        registry_package("naga", "27.0.2")
    );
    let problems = leak_problems(&lock_with(&inline_unused));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains("cargo update -p naga@27.0.2 --precise 27.0.1"),
        "{problems:?}"
    );

    // An unused patch for another major version does not flag an incompatible crates.io copy.
    let other_major_unused = format!(
        "{}\n[[patch.unused]]\nname = \"naga\"\nversion = \"27.0.1\"\nsource = \"git+{RUNE_URL}?rev={NEW_REV}#{NEW_REV}\"\n",
        registry_package("naga", "26.0.0")
    );
    assert!(leak_problems(&lock_with(&other_major_unused)).is_empty());

    // An unused patch with no matching crates.io package in the graph is allowed.
    let unused_only = format!(
        "\n[[patch.unused]]\nname = \"naga\"\nversion = \"27.0.1\"\nsource = \"git+{RUNE_URL}?rev={NEW_REV}#{NEW_REV}\"\n"
    );
    assert!(leak_problems(&lock_with(&unused_only)).is_empty());

    // Malformed semver strings fail closed and are flagged beside a patched copy.
    for malformed in ["1.bad.0", "1.2.3.4", "1.2", "01.2.3", "18446744073709551616.0.0"] {
        let problems = leak_problems(&lock_with(&registry_package("winit", malformed)));
        assert_eq!(problems.len(), 1, "version={malformed}: {problems:?}");
        assert!(
            problems[0].contains(&format!("winit {malformed} resolves from crates.io")),
            "version={malformed}: {problems:?}"
        );
    }

    // Lookalike crates.io URLs are neither classified as crates.io nor trusted as Rune patches.
    let lookalike_naga = "\n[[package]]\nname = \"naga\"\nversion = \"27.0.1\"\nsource = \"sparse+https://index.crates.io.example.org/\"\n";
    assert!(leak_problems(&lock_with(lookalike_naga)).is_empty());
    let lookalike_plus_crates_io = format!("{}{}", registry_package("naga", "26.0.0"), lookalike_naga);
    let problems = leak_problems(&lock_with(&lookalike_plus_crates_io));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("naga 26.0.0 resolves from crates.io"));

    // Unrelated third-party git repos or private registries do not mask leaks or emit `--precise`.
    for foreign_source in [
        format!("git+https://github.com/example/other-naga?rev={OTHER_REV}#{OTHER_REV}"),
        "registry+https://registry.example.org/index".to_string(),
    ] {
        let foreign_active = format!(
            "{}\n[[package]]\nname = \"naga\"\nversion = \"27.0.1\"\nsource = \"{foreign_source}\"\n",
            registry_package("naga", "26.0.0")
        );
        let problems = leak_problems(&lock_with(&foreign_active));
        assert_eq!(problems.len(), 1, "source={foreign_source}: {problems:?}");
        assert!(problems[0].contains("naga 26.0.0 resolves from crates.io"));

        let foreign_unused = format!(
            "{}\n[[patch.unused]]\nname = \"naga\"\nversion = \"27.0.1\"\nsource = \"{foreign_source}\"\n",
            registry_package("naga", "27.0.2")
        );
        let problems = leak_problems(&lock_with(&foreign_unused));
        assert_eq!(problems.len(), 1, "source={foreign_source}: {problems:?}");
        assert!(problems[0].contains("naga 27.0.2 resolves from crates.io"));
        assert!(!problems[0].contains("--precise"), "source={foreign_source}: {problems:?}");
    }

    // Local path patches (absent `source`) still count as valid Rune patches.
    let path_unused = format!(
        "{}\n[[patch.unused]]\nname = \"naga\"\nversion = \"27.0.1\"\n",
        registry_package("naga", "27.0.2")
    );
    let problems = leak_problems(&lock_with(&path_unused));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains("cargo update -p naga@27.0.2 --precise 27.0.1"),
        "{problems:?}"
    );
}
