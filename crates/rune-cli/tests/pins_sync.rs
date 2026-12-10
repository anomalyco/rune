#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_cli::args::{Command as CliCommand, SyncArgs, parse};
use rune_cli::pins::{RUNE_PIN_FILE, RunePin};
use rune_cli::pins_sync::{
    PeerRewrite, apply_plan_with_cargo, fetch_manifest_at, plan_sync, refresh_lockfile,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

const RUNE_URL: &str = "https://github.com/anomalyco/rune";
const OLD_REV: &str = "1111111111111111111111111111111111111111";
const NEW_REV: &str = "2222222222222222222222222222222222222222";
const PEER_REV: &str = "3333333333333333333333333333333333333333";
const UI_OLD: &str = "4444444444444444444444444444444444444444";
const UI_NEW: &str = "5555555555555555555555555555555555555555";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-pins-sync-test-{tag}-{}-{id}",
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

/// A buildable package: Cargo refuses a manifest with no target.
fn package(dir: &Path, manifest: &str) {
    write(&dir.join("Cargo.toml"), manifest);
    write(&dir.join("src/lib.rs"), "");
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn rune_manifest(patches: &[&str]) -> String {
    let mut out = String::from("[workspace]\n\n[patch.crates-io]\n");
    for patch in patches {
        out.push_str(&format!("{patch} = {{ path = \"vendor/{patch}\" }}\n"));
    }
    out
}

fn sync_args(manifest: &Path, rune_manifest: &Path, rev: &str) -> SyncArgs {
    SyncArgs {
        manifest_path: Some(manifest.to_path_buf()),
        rev: Some(rev.to_string()),
        rune_manifest: Some(rune_manifest.to_path_buf()),
        from_peer: None,
        peer_rev: None,
        dry_run: false,
        no_lock: true,
    }
}

fn git_rev_in(table: Option<&dyn toml_edit::TableLike>, name: &str) -> Option<(String, String)> {
    let spec = table?.get(name)?.as_table_like()?;
    Some((
        spec.get("git")?.as_str()?.to_string(),
        spec.get("rev")?.as_str()?.to_string(),
    ))
}

fn dependency_git_rev(text: &str, name: &str) -> Option<(String, String)> {
    let doc: toml_edit::DocumentMut = text.parse().ok()?;
    let tables = [
        doc.get("dependencies")
            .and_then(toml_edit::Item::as_table_like),
        doc.get("dev-dependencies")
            .and_then(toml_edit::Item::as_table_like),
        doc.get("workspace")
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|workspace| workspace.get("dependencies"))
            .and_then(toml_edit::Item::as_table_like),
    ];
    tables.into_iter().find_map(|table| git_rev_in(table, name))
}

fn patch_git_rev(text: &str, source: &str, name: &str) -> Option<(String, String)> {
    let doc: toml_edit::DocumentMut = text.parse().ok()?;
    let table = doc
        .get("patch")?
        .as_table_like()?
        .get(source)?
        .as_table_like();
    git_rev_in(table, name)
}

fn rune_at(rev: &str) -> Option<(String, String)> {
    Some((RUNE_URL.to_string(), rev.to_string()))
}

#[test]
fn sync_rewrites_every_member_normalizes_git_urls_and_reconciles_patches() {
    let tmp = TempDir::new("multi-member");
    let rune_root = tmp.path().join("rune");
    write(
        &rune_root.join("Cargo.toml"),
        &rune_manifest(&["wgpu-hal", "naga", "winit"]),
    );

    let app = tmp.path().join("app");
    let root_manifest = app.join("Cargo.toml");
    write(
        &root_manifest,
        &format!(
            r#"[workspace]
members = ["apps/*", "crates/*"]
exclude = ["apps/ignored"]

[workspace.dependencies]
rune = {{ git = "https://github.com/anomalyco/rune.git", rev = "{OLD_REV}" }}

# App-owned comment that must survive.
[patch.crates-io]
wgpu-hal = {{ git = "https://github.com/anomalyco/rune", rev = "{OLD_REV}" }}
accesskit_macos = {{ git = "https://github.com/anomalyco/rune/", rev = "{OLD_REV}" }}
app-owned-sys = {{ path = "vendor/app-owned-sys" }}
forked-sys = {{ git = "https://github.com/example/forked-sys", rev = "abc1234" }}

[patch."https://github.com/example/lib"]
rune = {{ git = "https://github.com/anomalyco/rune", rev = "{OLD_REV}" }}
"#
        ),
    );
    package(
        &app.join("apps/demo"),
        &format!(
            r#"[package]
name = "demo"
version = "0.1.0"
edition = "2021"

[dependencies]
rune = {{ workspace = true }}
rune-ui = {{ git = "ssh://git@github.com/anomalyco/rune.git", rev = "{OLD_REV}" }}
"#
        ),
    );
    package(
        &app.join("crates/shared"),
        r#"[package]
name = "shared"
version = "0.1.0"
edition = "2021"

[dependencies]
rune-core = { git = "https://github.com/anomalyco/rune/", branch = "dev" }
"#,
    );
    package(
        &app.join("apps/ignored"),
        &format!(
            r#"[package]
name = "ignored"
version = "0.1.0"
edition = "2021"

[dependencies]
rune = {{ git = "https://github.com/anomalyco/rune", rev = "{OLD_REV}" }}
"#
        ),
    );

    let args = sync_args(&root_manifest, &rune_root.join("Cargo.toml"), NEW_REV);
    let plan = plan_sync(&args, tmp.path()).unwrap();
    assert_eq!(plan.rev, NEW_REV);
    assert_eq!(plan.required_patches, vec!["naga", "wgpu-hal", "winit"]);
    assert_eq!(plan.manifests.len(), 3, "root, demo, and shared change");

    apply_plan_with_cargo(&plan, false, true, OsStr::new("missing-cargo")).unwrap();

    let root_text = fs::read_to_string(&root_manifest).unwrap();
    assert!(root_text.contains("# App-owned comment that must survive."));
    assert_eq!(dependency_git_rev(&root_text, "rune"), rune_at(NEW_REV));
    let crates_io = |name| patch_git_rev(&root_text, "crates-io", name);
    assert_eq!(crates_io("wgpu-hal"), rune_at(NEW_REV));
    assert_eq!(crates_io("naga"), rune_at(NEW_REV));
    assert_eq!(crates_io("winit"), rune_at(NEW_REV));
    assert!(
        crates_io("accesskit_macos").is_none(),
        "stale Rune patch must be removed"
    );
    assert!(
        root_text.contains("app-owned-sys = { path = \"vendor/app-owned-sys\" }"),
        "app-owned path patch must survive"
    );
    assert_eq!(
        crates_io("forked-sys"),
        Some((
            "https://github.com/example/forked-sys".to_string(),
            "abc1234".to_string()
        )),
        "non-Rune git patches are preserved verbatim"
    );
    assert_eq!(
        patch_git_rev(&root_text, "https://github.com/example/lib", "rune"),
        rune_at(NEW_REV),
        "Rune entries in other [patch.*] tables move too"
    );

    let demo_text = fs::read_to_string(app.join("apps/demo/Cargo.toml")).unwrap();
    assert_eq!(dependency_git_rev(&demo_text, "rune-ui"), rune_at(NEW_REV));
    assert!(demo_text.contains("rune = { workspace = true }"));

    let shared_text = fs::read_to_string(app.join("crates/shared/Cargo.toml")).unwrap();
    assert_eq!(
        dependency_git_rev(&shared_text, "rune-core"),
        rune_at(NEW_REV)
    );
    assert!(!shared_text.contains("branch"));

    let ignored_text = fs::read_to_string(app.join("apps/ignored/Cargo.toml")).unwrap();
    assert!(
        ignored_text.contains(OLD_REV),
        "excluded members stay untouched"
    );

    let pin_text = fs::read_to_string(app.join(RUNE_PIN_FILE)).unwrap();
    let expected = format!(
        "{{\n  \"repo\": \"{RUNE_URL}\",\n  \"rev\": \"{NEW_REV}\",\n  \"required_patches\": [\n    \"naga\",\n    \"wgpu-hal\",\n    \"winit\"\n  ]\n}}\n"
    );
    assert_eq!(pin_text, expected);

    let pin = RunePin::parse(&pin_text).unwrap();
    assert_eq!(pin.rev, NEW_REV);
    assert_eq!(pin.required_patches, vec!["naga", "wgpu-hal", "winit"]);

    // A second sync at the same rev is a no-op.
    let again = plan_sync(&args, tmp.path()).unwrap();
    assert!(
        again.manifests.is_empty(),
        "second sync rewrote {:?}",
        again.manifests.iter().map(|m| &m.path).collect::<Vec<_>>()
    );
    assert!(!again.pin_changes());
}

#[test]
fn sync_finds_unlisted_path_dependency_members_through_cargo_metadata() {
    let tmp = TempDir::new("path-member");
    let rune_root = tmp.path().join("rune");
    write(&rune_root.join("Cargo.toml"), &rune_manifest(&["winit"]));

    let ws = tmp.path().join("ws");
    write(
        &ws.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"app\"]\n",
    );
    package(
        &ws.join("app"),
        &format!(
            r#"[package]
name = "app"
version = "0.1.0"
edition = "2021"

[dependencies]
helper = {{ path = "../helper" }}
rune = {{ git = "{RUNE_URL}", rev = "{OLD_REV}" }}
"#
        ),
    );
    // Not listed in `members`: Cargo makes it one because `app` depends on it by path.
    package(
        &ws.join("helper"),
        &format!(
            r#"[package]
name = "helper"
version = "0.1.0"
edition = "2021"

[dependencies]
rune = {{ git = "{RUNE_URL}", rev = "{OLD_REV}" }}
"#
        ),
    );

    let args = sync_args(
        &ws.join("Cargo.toml"),
        &rune_root.join("Cargo.toml"),
        NEW_REV,
    );
    let plan = plan_sync(&args, tmp.path()).unwrap();
    apply_plan_with_cargo(&plan, false, true, OsStr::new("missing-cargo")).unwrap();

    let helper_text = fs::read_to_string(ws.join("helper/Cargo.toml")).unwrap();
    assert_eq!(dependency_git_rev(&helper_text, "rune"), rune_at(NEW_REV));
}

#[test]
fn sync_fails_when_no_upstream_rune_dependency_is_found() {
    let tmp = TempDir::new("no-rune");
    let rune_root = tmp.path().join("rune");
    write(&rune_root.join("Cargo.toml"), &rune_manifest(&["winit"]));
    let app = tmp.path().join("app");
    package(
        &app,
        r#"[package]
name = "app"
version = "0.1.0"
edition = "2021"

[dependencies]
rune = { git = "https://mirror.example.com/rune", rev = "1111111" }
"#,
    );

    let args = sync_args(
        &app.join("Cargo.toml"),
        &rune_root.join("Cargo.toml"),
        NEW_REV,
    );
    let err = plan_sync(&args, tmp.path()).unwrap_err();
    assert!(
        err.message
            .contains("no https://github.com/anomalyco/rune git dependency"),
        "unexpected error: {}",
        err.message
    );
    assert!(!app.join(RUNE_PIN_FILE).exists());
}

#[test]
fn sync_reads_required_patches_from_the_rune_checkout_at_the_target_rev() {
    let tmp = TempDir::new("checkout-rev");
    let rune_root = tmp.path().join("rune");
    fs::create_dir_all(&rune_root).unwrap();
    git(&rune_root, &["init", "-q"]);
    write(
        &rune_root.join("Cargo.toml"),
        &rune_manifest(&["winit", "accesskit_macos"]),
    );
    git(&rune_root, &["add", "Cargo.toml"]);
    git(&rune_root, &["commit", "-q", "-m", "old"]);
    let old = git(&rune_root, &["rev-parse", "HEAD"]);
    write(&rune_root.join("Cargo.toml"), &rune_manifest(&["winit"]));
    git(&rune_root, &["commit", "-q", "-am", "new"]);
    let head = git(&rune_root, &["rev-parse", "HEAD"]);

    let app = tmp.path().join("app");
    package(
        &app,
        &format!(
            r#"[package]
name = "app"
version = "0.1.0"
edition = "2021"

[dependencies]
rune = {{ git = "{RUNE_URL}", rev = "{OLD_REV}" }}
"#
        ),
    );
    let manifest = app.join("Cargo.toml");
    let rune_toml = rune_root.join("Cargo.toml");

    // An older rev reads the manifest as committed there, not the checked-out one.
    let plan = plan_sync(&sync_args(&manifest, &rune_toml, &old), tmp.path()).unwrap();
    assert_eq!(plan.required_patches, vec!["accesskit_macos", "winit"]);

    // With no --rev, the checkout's HEAD is the target (it has no upstream remote to compare).
    let args = SyncArgs {
        rev: None,
        ..sync_args(&manifest, &rune_toml, &old)
    };
    let plan = plan_sync(&args, tmp.path()).unwrap();
    assert_eq!(plan.rev, head);
    assert_eq!(plan.required_patches, vec!["winit"]);

    // A rev the checkout lacks names the fix.
    let missing = "9999999999999999999999999999999999999999";
    let err = plan_sync(&sync_args(&manifest, &rune_toml, missing), tmp.path()).unwrap_err();
    assert!(
        err.message.contains("git fetch"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn sync_from_peer_copies_the_peer_rune_rev_and_only_moves_peer_rev_on_request() {
    let tmp = TempDir::new("peer");
    let rune_root = tmp.path().join("rune");
    write(&rune_root.join("Cargo.toml"), &rune_manifest(&["wgpu-hal"]));

    let peer = tmp.path().join("peer-ui");
    package(
        &peer,
        &format!(
            r#"[package]
name = "peer-ui"
version = "0.1.0"

[dependencies]
rune = {{ git = "https://github.com/anomalyco/rune.git", rev = "{PEER_REV}" }}
"#
        ),
    );
    git(&peer, &["init", "-q"]);
    git(
        &peer,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/peer-ui.git",
        ],
    );

    let app = tmp.path().join("app");
    let manifest = app.join("Cargo.toml");
    package(
        &app,
        &format!(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
rune = {{ git = "https://github.com/anomalyco/rune", rev = "{OLD_REV}" }}
peer-ui = {{ git = "https://github.com/example/peer-ui", rev = "{UI_OLD}" }}
"#
        ),
    );

    let mut args = SyncArgs {
        manifest_path: Some(manifest.clone()),
        rev: None,
        rune_manifest: Some(rune_root.join("Cargo.toml")),
        from_peer: Some(peer.clone()),
        peer_rev: None,
        dry_run: false,
        no_lock: true,
    };
    let plan = plan_sync(&args, tmp.path()).unwrap();
    assert_eq!(plan.rev, PEER_REV);
    assert!(plan.peer.is_none());
    apply_plan_with_cargo(&plan, false, true, OsStr::new("missing-cargo")).unwrap();

    let text = fs::read_to_string(&manifest).unwrap();
    assert_eq!(dependency_git_rev(&text, "rune"), rune_at(PEER_REV));
    let peer_ui = |rev: &str| {
        Some((
            "https://github.com/example/peer-ui".to_string(),
            rev.to_string(),
        ))
    };
    assert_eq!(
        dependency_git_rev(&text, "peer-ui"),
        peer_ui(UI_OLD),
        "the peer's own rev stays put unless --peer-rev asks for it"
    );

    args.peer_rev = Some(UI_NEW.to_string());
    let plan = plan_sync(&args, tmp.path()).unwrap();
    assert_eq!(
        plan.peer,
        Some(PeerRewrite {
            url: "https://github.com/example/peer-ui.git".to_string(),
            rev: UI_NEW.to_string(),
        })
    );
    apply_plan_with_cargo(&plan, false, true, OsStr::new("missing-cargo")).unwrap();

    let text = fs::read_to_string(&manifest).unwrap();
    assert_eq!(dependency_git_rev(&text, "peer-ui"), peer_ui(UI_NEW));
    assert_eq!(dependency_git_rev(&text, "rune"), rune_at(PEER_REV));
}

#[test]
fn dry_run_reports_changes_without_writing_manifests_pin_or_lockfile() {
    let tmp = TempDir::new("dry-run");
    let rune_root = tmp.path().join("rune");
    write(
        &rune_root.join("Cargo.toml"),
        &rune_manifest(&["wgpu-hal", "naga"]),
    );

    let app = tmp.path().join("app");
    let manifest = app.join("Cargo.toml");
    let original = format!(
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
rune = {{ git = "https://github.com/anomalyco/rune", rev = "{OLD_REV}" }}

[patch.crates-io]
wgpu-hal = {{ git = "https://github.com/anomalyco/rune", rev = "{OLD_REV}" }}
"#
    );
    package(&app, &original);
    let lock = "version = 4\n\n[[package]]\nname = \"rune\"\nversion = \"0.0.1\"\n";
    write(&app.join("Cargo.lock"), lock);

    let args = SyncArgs {
        dry_run: true,
        ..sync_args(&manifest, &rune_root.join("Cargo.toml"), NEW_REV)
    };
    let plan = plan_sync(&args, tmp.path()).unwrap();
    assert_eq!(plan.manifests.len(), 1);
    assert!(plan.pin_changes());

    apply_plan_with_cargo(&plan, true, false, OsStr::new("missing-cargo")).unwrap();

    assert_eq!(fs::read_to_string(&manifest).unwrap(), original);
    assert!(!app.join(RUNE_PIN_FILE).exists());
    assert_eq!(fs::read_to_string(app.join("Cargo.lock")).unwrap(), lock);
}

#[test]
fn refresh_lockfile_writes_cargo_lock_through_cargo_metadata() {
    let tmp = TempDir::new("refresh");
    package(
        tmp.path(),
        "[package]\nname = \"lockless\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    refresh_lockfile(&rune_cli::cargo_program(), tmp.path()).unwrap();
    let lock = fs::read_to_string(tmp.path().join("Cargo.lock")).unwrap();
    assert!(
        lock.contains("name = \"lockless\""),
        "unexpected lock: {lock}"
    );

    let err = refresh_lockfile(OsStr::new("missing-cargo-binary"), tmp.path()).unwrap_err();
    assert!(err.message.contains("cargo metadata"));
}

#[test]
fn fetch_manifest_at_reads_cargo_toml_through_a_blob_filtered_fetch() {
    let tmp = TempDir::new("fetch");
    let repo = tmp.path().join("upstream");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "dev"]);
    write(
        &repo.join("Cargo.toml"),
        "[patch.crates-io]\nnaga = { path = \"vendor/naga\" }\nwinit = { path = \"vendor/winit\" }\n",
    );
    write(&repo.join("big.bin"), &"x".repeat(64 * 1024));
    git(&repo, &["add", "Cargo.toml", "big.bin"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let sha = git(&repo, &["rev-parse", "HEAD"]);

    let bare = tmp.path().join("upstream.git");
    fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-q"]);
    git(
        &repo,
        &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/dev"],
    );
    // Serve partial clones, as GitHub does, so the fetch takes the filtered path.
    git(&bare, &["config", "uploadpack.allowFilter", "true"]);
    git(
        &bare,
        &["config", "uploadpack.allowReachableSHA1InWant", "true"],
    );

    let text = fetch_manifest_at(&file_url(&bare), &sha).unwrap();
    let required = rune_cli::pins::required_patches_from_manifest(&text).unwrap();
    assert_eq!(required, vec!["naga", "winit"]);

    // Without filter support on the server the fetch still succeeds.
    git(&bare, &["config", "uploadpack.allowFilter", "false"]);
    let text = fetch_manifest_at(&file_url(&bare), &sha).unwrap();
    assert!(text.contains("winit"));
}

/// A `file://` URL for `path` on Unix (`file:///tmp/x`) and Windows (`file:///C:/x`).
fn file_url(path: &Path) -> String {
    let slashed = path.to_string_lossy().replace('\\', "/");
    format!("file:///{}", slashed.trim_start_matches('/'))
}

#[test]
fn args_parse_pins_sync_and_check_alias() {
    let argv = |items: &[&str]| {
        items
            .iter()
            .map(|item| (*item).to_string())
            .collect::<Vec<_>>()
    };

    let command = parse(&argv(&[
        "rune",
        "pins",
        "sync",
        "--manifest-path",
        "app/Cargo.toml",
        "--from-peer",
        "../peer-ui",
        "--peer-rev",
        UI_NEW,
        "--dry-run",
        "--no-lock",
    ]))
    .unwrap();
    let sync = match command {
        CliCommand::PinsSync(sync) => sync,
        other => panic!("expected PinsSync, got {other:?}"),
    };
    assert_eq!(sync.manifest_path, Some(PathBuf::from("app/Cargo.toml")));
    assert_eq!(sync.from_peer, Some(PathBuf::from("../peer-ui")));
    assert_eq!(sync.peer_rev.as_deref(), Some(UI_NEW));
    assert!(sync.dry_run);
    assert!(sync.no_lock);
    assert!(sync.rev.is_none());

    let check = match parse(&argv(&["rune", "pins", "check", "--pins-only"])).unwrap() {
        CliCommand::Check(check) => check,
        other => panic!("expected Check, got {other:?}"),
    };
    assert!(check.pins_only);

    assert!(
        parse(&argv(&[
            "rune",
            "pins",
            "sync",
            "--rev",
            NEW_REV,
            "--from-peer",
            "x"
        ]))
        .is_err()
    );
    assert!(parse(&argv(&["rune", "pins", "sync", "--peer-rev", NEW_REV])).is_err());
    assert!(parse(&argv(&["rune", "pins", "bogus"])).is_err());
}
