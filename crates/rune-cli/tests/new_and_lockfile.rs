use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_cli::dev::hot::{ensure_workspace_lockfile, ensure_workspace_lockfile_with};
use rune_cli::dev::mirror::{discover_layout, sync_mirror};
use rune_cli::git_rev::{
    git_head_rev, is_upstream_rune_url, parse_ls_remote_rev, resolve_git_rev,
    resolve_git_rev_with_local, resolve_local_upstream_dev_rev, resolve_remote_dev_rev,
    same_repo_url, upstream_dev_rev,
};
use rune_cli::android::manifest::{parse_android_manifest, validate_android_package_id};
use rune_cli::args::{Command as CliCommand, NewArgs, help_text, parse};
use rune_cli::new::{
    self, RuneSource, android_package_id, generate_lockfile, render_android_manifest,
    render_cargo_toml, render_cargo_toml_with_options,
};
use rune_cli::pins::{check_pins, required_patches_from_manifest};
use rune_cli::watch::{FileCache, scan_sources};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    #[allow(clippy::expect_used)]
    fn new(tag: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-lock-rev-{tag}-{}-{id}",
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

#[allow(clippy::unwrap_used)]
fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[allow(clippy::unwrap_used)]
fn make_fake_cargo(dir: &Path, name: &str, succeed: bool) -> PathBuf {
    #[cfg(windows)]
    {
        let p = dir.join(format!("{name}.cmd"));
        let body = if succeed {
            "@echo off\r\necho # fake lockfile > Cargo.lock\r\nexit /b 0\r\n"
        } else {
            "@echo off\r\necho simulated registry failure 1>&2\r\nexit /b 1\r\n"
        };
        fs::write(&p, body).unwrap();
        p
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        let body = if succeed {
            "#!/bin/sh\necho '# fake lockfile' > Cargo.lock\nexit 0\n"
        } else {
            "#!/bin/sh\necho 'simulated registry failure' >&2\nexit 1\n"
        };
        fs::write(&p, body).unwrap();
        let mut perms = fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&p, perms).unwrap();
        p
    }
}

#[test]
fn git_rev_url_matching_ls_remote_parsing_and_precedence() {
    // Upstream anomalyco/rune URL matching across protocols and formats.
    for valid in [
        "https://github.com/anomalyco/rune",
        "https://github.com/anomalyco/rune.git",
        "https://github.com/anomalyco/rune/",
        "https://x-access-token:tok@github.com/anomalyco/rune.git",
        "http://github.com/anomalyco/rune.git",
        "ssh://git@github.com/anomalyco/rune.git",
        "git@github.com:anomalyco/rune.git",
        "git@github.com:ANOMALYCO/RUNE",
        "git://github.com/anomalyco/rune.git",
    ] {
        assert!(is_upstream_rune_url(valid), "expected upstream match for {valid}");
    }

    for invalid in [
        "https://github.com/someone/rune.git",
        "https://github.com/anomalyco/rune-fork.git",
        "https://github.com/anomalyco/rune/extra",
        "https://evil.example.com/github.com/anomalyco/rune.git",
        "file:///tmp/cargo/git/db/rune-0123456789abcdef",
        r"Z:\work\rune",
        "",
    ] {
        assert!(
            !is_upstream_rune_url(invalid),
            "expected non-upstream for {invalid}"
        );
    }

    assert!(same_repo_url(
        "https://github.com/anomalyco/rune",
        "git@github.com:anomalyco/rune.git"
    ));
    assert!(!same_repo_url(
        "https://github.com/anomalyco/rune",
        "https://github.com/someone/rune"
    ));

    let ls_out = "\
1111111111111111111111111111111111111111\trefs/heads/main\n\
2222222222222222222222222222222222222222\trefs/heads/dev\n\
3333333333333333333333333333333333333333\trefs/heads/dev-other\n";
    assert_eq!(
        parse_ls_remote_rev(ls_out, "dev").as_deref(),
        Some("2222222222222222222222222222222222222222")
    );
    assert_eq!(parse_ls_remote_rev(ls_out, "missing"), None);

    // 1. Explicit --rev always wins without invoking lookup.
    let mut called = false;
    let rev = resolve_git_rev(
        Some("abcdef1234567"),
        "https://github.com/anomalyco/rune",
        "https://github.com/anomalyco/rune",
        "0000000000000000000000000000000000000000",
        |_| {
            called = true;
            None
        },
    );
    assert_eq!(rev.as_deref(), Some("abcdef1234567"));
    assert!(!called);

    // 2. Default URL + verified compile-time DEFAULT_REV uses it without network lookup.
    let rev = resolve_git_rev(
        None,
        "https://github.com/anomalyco/rune.git",
        "https://github.com/anomalyco/rune",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        |_| {
            called = true;
            None
        },
    );
    assert_eq!(rev.as_deref(), Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    assert!(!called);

    // 3. Empty DEFAULT_REV (fork/tarball/cargo-git build) queries upstream dev tip.
    let rev = resolve_git_rev(
        None,
        "https://github.com/anomalyco/rune",
        "https://github.com/anomalyco/rune",
        "",
        |url| {
            assert_eq!(url, "https://github.com/anomalyco/rune");
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string())
        },
    );
    assert_eq!(rev.as_deref(), Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));

    // 4. Empty DEFAULT_REV + offline lookup falls back to None (renders branch = "dev").
    let rev = resolve_git_rev(
        None,
        "https://github.com/anomalyco/rune",
        "https://github.com/anomalyco/rune",
        "",
        |_| None,
    );
    assert_eq!(rev, None);

    // 5. Custom --git URL without --rev must NOT reuse anomalyco/rune DEFAULT_REV.
    let rev = resolve_git_rev(
        None,
        "https://github.com/someone/rune",
        "https://github.com/anomalyco/rune",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        |url| {
            assert_eq!(url, "https://github.com/someone/rune");
            Some("cccccccccccccccccccccccccccccccccccccccc".to_string())
        },
    );
    assert_eq!(rev.as_deref(), Some("cccccccccccccccccccccccccccccccccccccccc"));

    // 6. Empty DEFAULT_REV (untracked local build) uses scaffold-time verified local upstream rev
    //    before falling back to network or `branch = "dev"`.
    let mut remote_called = false;
    let rev = resolve_git_rev_with_local(
        None,
        "https://github.com/anomalyco/rune",
        "https://github.com/anomalyco/rune",
        "",
        || Some("dddddddddddddddddddddddddddddddddddddddd".to_string()),
        |_| {
            remote_called = true;
            None
        },
    );
    assert_eq!(
        rev.as_deref(),
        Some("dddddddddddddddddddddddddddddddddddddddd")
    );
    assert!(!remote_called);

    // 7. Custom --git URL must NOT invoke the anomalyco/rune local upstream fallback.
    let mut local_called = false;
    let rev = resolve_git_rev_with_local(
        None,
        "https://github.com/someone/rune",
        "https://github.com/anomalyco/rune",
        "",
        || {
            local_called = true;
            Some("dddddddddddddddddddddddddddddddddddddddd".to_string())
        },
        |url| {
            assert_eq!(url, "https://github.com/someone/rune");
            Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".to_string())
        },
    );
    assert_eq!(
        rev.as_deref(),
        Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee")
    );
    assert!(!local_called);
}

#[test]
fn upstream_dev_rev_never_pins_fork_or_unpushed_local_commits() {
    let tmp = TempDir::new("git-repos");

    // Create a local repo with commit A (upstream base) and commit B (local/fork work).
    let repo = tmp.path().join("checkout");
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "dev"]);
    fs::write(repo.join("a.txt"), "base").unwrap();
    git_ok(&repo, &["add", "a.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "base"]);
    let sha_a = git_ok(&repo, &["rev-parse", "HEAD"]);

    // Case 1: Official checkout where origin is anomalyco/rune and HEAD == origin/dev.
    git_ok(
        &repo,
        &["remote", "add", "origin", "https://github.com/anomalyco/rune.git"],
    );
    git_ok(&repo, &["update-ref", "refs/remotes/origin/dev", &sha_a]);
    assert_eq!(upstream_dev_rev(&repo).rev.as_deref(), Some(sha_a.as_str()));

    // Case 2: Unpushed local commit B ahead of origin/dev must resolve to A, never B.
    fs::write(repo.join("b.txt"), "local-change").unwrap();
    git_ok(&repo, &["add", "b.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "local work"]);
    let sha_b = git_ok(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(sha_a, sha_b);
    assert_eq!(upstream_dev_rev(&repo).rev.as_deref(), Some(sha_a.as_str()));

    // Case 3: Fork with ONLY origin pointing to a fork must return None (never sha_b).
    git_ok(
        &repo,
        &["remote", "set-url", "origin", "https://github.com/fork-user/rune.git"],
    );
    git_ok(&repo, &["update-ref", "refs/remotes/origin/dev", &sha_b]);
    assert_eq!(upstream_dev_rev(&repo).rev, None);

    // Case 4: Fork that also has an upstream remote pointing to anomalyco/rune resolves to A.
    git_ok(
        &repo,
        &["remote", "add", "upstream", "git@github.com:anomalyco/rune.git"],
    );
    git_ok(&repo, &["update-ref", "refs/remotes/upstream/dev", &sha_a]);
    assert_eq!(upstream_dev_rev(&repo).rev.as_deref(), Some(sha_a.as_str()));

    // Case 5: Cargo git-db checkout (origin = file://...) cannot prove upstream -> None.
    let cargo_db = tmp.path().join("cargo-checkout");
    fs::create_dir_all(&cargo_db).unwrap();
    git_ok(&cargo_db, &["init", "-q", "-b", "dev"]);
    fs::write(cargo_db.join("x.txt"), "x").unwrap();
    git_ok(&cargo_db, &["add", "x.txt"]);
    git_ok(&cargo_db, &["commit", "-q", "-m", "commit"]);
    git_ok(
        &cargo_db,
        &[
            "remote",
            "add",
            "origin",
            "file:///tmp/cargo-git-db/rune-0123456789abcdef",
        ],
    );
    assert_eq!(upstream_dev_rev(&cargo_db).rev, None);

    // Case 6: resolve_local_upstream_dev_rev skips empty/non-repo paths and resolves verified
    // upstream base (never unpushed local commit or fork-only checkout).
    let missing = tmp.path().join("does-not-exist");
    assert_eq!(
        resolve_local_upstream_dev_rev(&[
            Path::new(""),
            missing.as_path(),
            cargo_db.as_path(),
            repo.as_path(),
        ])
        .as_deref(),
        Some(sha_a.as_str())
    );
    assert_eq!(
        resolve_local_upstream_dev_rev(&[Path::new(""), missing.as_path(), cargo_db.as_path()]),
        None
    );

    // Case 7: resolve_remote_dev_rev works end-to-end against a local bare repo (zero network).
    let bare = tmp.path().join("upstream.git");
    fs::create_dir_all(&bare).unwrap();
    git_ok(&bare, &["init", "--bare", "-q"]);
    git_ok(
        &repo,
        &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/dev"],
    );
    let resolved = resolve_remote_dev_rev(bare.to_str().unwrap());
    assert_eq!(resolved.as_deref(), Some(sha_b.as_str()));
}

#[test]
fn ensure_workspace_lockfile_generates_lock_for_mirror_and_reports_failures() {
    let tmp = TempDir::new("hot-lockfile");
    let app = tmp.path().join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("Cargo.toml"),
        "[package]\nname = \"lock-probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(app.join("src/main.rs"), "fn main() {}\n").unwrap();

    let manifest = app.join("Cargo.toml");
    assert!(!app.join("Cargo.lock").exists());

    // First call generates Cargo.lock using real `cargo generate-lockfile`.
    assert!(ensure_workspace_lockfile(&manifest, &app).unwrap());
    assert!(app.join("Cargo.lock").is_file());

    // After generation, discover_layout + sync_mirror stage Cargo.lock into the mirror so dx
    // starts with a pre-resolved lockfile instead of timing out in cargo metadata.
    let layout = discover_layout(&manifest).unwrap();
    let mut cache = FileCache::default();
    let snap = scan_sources(&mut cache, &layout.source_entries()).unwrap();
    assert!(snap.contains_key("external/Cargo.lock"));
    let mirror = tmp.path().join("mirror");
    sync_mirror(&mirror, &layout.crate_key, &snap).unwrap();
    assert!(mirror.join("external/Cargo.lock").is_file());

    // Second call is an immediate no-op (does not invoke cargo at all).
    let skipped = ensure_workspace_lockfile_with(
        OsStr::new("definitely-missing-cargo-binary"),
        &manifest,
        &app,
    )
    .unwrap();
    assert!(!skipped);

    // Direct generate_lockfile helper also works cleanly when Cargo.lock is removed.
    fs::remove_file(app.join("Cargo.lock")).unwrap();
    generate_lockfile(&manifest).unwrap();
    assert!(app.join("Cargo.lock").is_file());

    // Failure on a broken manifest without Cargo.lock fails cleanly without misdirecting to
    // --offline as a universal fix.
    let broken = tmp.path().join("broken");
    fs::create_dir_all(&broken).unwrap();
    let broken_manifest = broken.join("Cargo.toml");
    fs::write(&broken_manifest, "not valid toml = = =").unwrap();
    let err = ensure_workspace_lockfile(&broken_manifest, &broken).unwrap_err();
    assert!(
        err.message.contains("cargo generate-lockfile failed"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn rune_new_generates_lockfile_by_default_and_stays_best_effort_on_failure() {
    let exe = env!("CARGO_BIN_EXE_rune");
    let tmp = TempDir::new("new-lock");
    let fake_ok = make_fake_cargo(tmp.path(), "fake-cargo-ok", true);
    let fake_fail = make_fake_cargo(tmp.path(), "fake-cargo-fail", false);
    let rev = "0123456789abcdef0123456789abcdef01234567";

    // 1. Default `rune new` runs `cargo generate-lockfile` and creates Cargo.lock.
    let app_ok = tmp.path().join("app-ok");
    let out_ok = Command::new(exe)
        .args(["new", app_ok.to_str().unwrap(), "--rev", rev, "--no-git"])
        .env("CARGO", &fake_ok)
        .output()
        .unwrap();
    assert!(
        out_ok.status.success(),
        "rune new failed: {}",
        String::from_utf8_lossy(&out_ok.stderr)
    );
    assert!(app_ok.join("Cargo.lock").is_file());
    assert!(String::from_utf8_lossy(&out_ok.stdout).contains("Generating Cargo.lock"));

    // 2. `--no-lockfile` skips `cargo generate-lockfile`.
    let app_skip = tmp.path().join("app-skip");
    let out_skip = Command::new(exe)
        .args([
            "new",
            app_skip.to_str().unwrap(),
            "--rev",
            rev,
            "--no-git",
            "--no-lockfile",
        ])
        .env("CARGO", &fake_ok)
        .output()
        .unwrap();
    assert!(out_skip.status.success());
    assert!(!app_skip.join("Cargo.lock").exists());

    // 3. Failed `cargo generate-lockfile` is best-effort: project still succeeds with a note.
    let app_fail = tmp.path().join("app-fail");
    let out_fail = Command::new(exe)
        .args(["new", app_fail.to_str().unwrap(), "--rev", rev, "--no-git"])
        .env("CARGO", &fake_fail)
        .output()
        .unwrap();
    assert!(
        out_fail.status.success(),
        "rune new should succeed best-effort even if cargo generate-lockfile fails: {}",
        String::from_utf8_lossy(&out_fail.stderr)
    );
    assert!(app_fail.join("Cargo.toml").is_file());
    assert!(!app_fail.join("Cargo.lock").exists());
    let stderr_fail = String::from_utf8_lossy(&out_fail.stderr);
    assert!(
        stderr_fail.contains("could not generate Cargo.lock"),
        "expected best-effort note on stderr; got:\n{stderr_fail}"
    );
}

#[test]
fn args_parse_new_android_flag_rejects_inline_value_and_updates_help() {
    let svec = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

    let cmd = parse(&svec(&[
        "rune",
        "new",
        "my-app",
        "--android",
        "--no-git",
        "--no-lockfile",
    ]))
    .unwrap();
    assert_eq!(
        cmd,
        CliCommand::New(NewArgs {
            target: PathBuf::from("my-app"),
            name: None,
            rev: None,
            git: None,
            rune_path: None,
            android: true,
            force: false,
            no_git: true,
            no_lockfile: true,
        })
    );

    for bad in ["--android=true", "--android=false", "--android="] {
        let err = parse(&svec(&["rune", "new", "my-app", bad])).unwrap_err();
        assert_eq!(err.exit_code, 2);
        assert_eq!(err.message, "--android does not take a value");
    }

    let new_help = help_text(Some("new"));
    assert!(
        new_help.contains("--android"),
        "expected `rune new --help` to document --android:\n{new_help}"
    );
}

#[test]
fn render_cargo_toml_with_options_adds_cdylib_section_only_when_android() {
    let src = RuneSource::Git {
        url: "https://github.com/anomalyco/rune".to_string(),
        rev: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
    };
    let patches = vec!["wgpu-hal".to_string(), "winit".to_string()];

    let desktop = render_cargo_toml("my-demo", &src, &patches);
    assert_eq!(
        desktop,
        render_cargo_toml_with_options("my-demo", &src, &patches, false)
    );
    assert!(!desktop.contains("[lib]"));
    assert!(!desktop.contains("cdylib"));

    let android = render_cargo_toml_with_options("my-demo", &src, &patches, true);
    let pkg_pos = android.find("[package]").expect("[package] section");
    let lib_pos = android
        .find("[lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n")
        .expect("[lib] cdylib/rlib section");
    let feat_pos = android.find("[features]").expect("[features] section");
    assert!(pkg_pos < lib_pos && lib_pos < feat_pos);
    assert!(!android.contains("[profile.dev]"));
    assert!(android.contains("[profile.rune-hot]"));
    assert!(check_pins(&android, &patches, None, None).unwrap().is_empty());
}

#[test]
fn android_package_id_sanitizes_leading_underscores_and_java_keywords() {
    assert_eq!(android_package_id("my-app").unwrap(), "dev.rune.my_app");
    assert_eq!(android_package_id("My-App").unwrap(), "dev.rune.my_app");
    assert_eq!(
        android_package_id("_private-app").unwrap(),
        "dev.rune.app_private_app"
    );
    assert_eq!(android_package_id("_").unwrap(), "dev.rune.app_");
    assert_eq!(android_package_id("Switch").unwrap(), "dev.rune.switch_app");

    let java_keywords = [
        "switch",
        "default",
        "import",
        "package",
        "class",
        "native",
        "abstract",
        "assert",
        "boolean",
        "break",
        "byte",
        "case",
        "catch",
        "char",
        "const",
        "continue",
        "do",
        "double",
        "else",
        "enum",
        "extends",
        "final",
        "finally",
        "float",
        "for",
        "goto",
        "if",
        "implements",
        "instanceof",
        "int",
        "interface",
        "long",
        "new",
        "private",
        "protected",
        "public",
        "return",
        "short",
        "static",
        "strictfp",
        "super",
        "synchronized",
        "this",
        "throw",
        "throws",
        "transient",
        "try",
        "void",
        "volatile",
        "while",
        "true",
        "false",
        "null",
    ];
    for kw in java_keywords {
        let id = android_package_id(kw).unwrap();
        assert_eq!(id, format!("dev.rune.{kw}_app"), "keyword {kw}");
        validate_android_package_id(&id).unwrap();
    }

    // Leading underscore + Java keyword becomes `app_<kw>`, which is already valid.
    let underscored_kw = android_package_id("_switch").unwrap();
    assert_eq!(underscored_kw, "dev.rune.app_switch");
    validate_android_package_id(&underscored_kw).unwrap();

    // Manifest rendered for a Java-keyword package name parses cleanly.
    let kw_manifest = render_android_manifest("switch").unwrap();
    let parsed = parse_android_manifest(&kw_manifest).unwrap();
    assert_eq!(parsed.package, "dev.rune.switch_app");
    assert_eq!(parsed.min_sdk, Some(26));
    assert_eq!(
        parsed.launcher_activity.as_deref(),
        Some("dev.rune.RuneActivity")
    );
    assert!(kw_manifest.contains("android:authorities=\"dev.rune.switch_app.rune.clipboard\""));
    assert!(kw_manifest.contains("android:authorities=\"dev.rune.switch_app.rune.share\""));
    assert!(kw_manifest.contains("android:value=\"switch\""));
    assert_activity_disables_hardware_acceleration(&kw_manifest);
}

fn assert_activity_disables_hardware_acceleration(manifest: &str) {
    let app_tag = manifest
        .split_once("<application")
        .and_then(|(_, r)| r.split_once('>'))
        .unwrap()
        .0;
    assert!(!app_tag.contains("android:hardwareAccelerated"));
    let act_tag = manifest
        .split_once("<activity")
        .and_then(|(_, r)| r.split_once('>'))
        .unwrap()
        .0;
    assert!(act_tag.contains("android:name=\"dev.rune.RuneActivity\""));
    assert!(act_tag.contains("android:hardwareAccelerated=\"false\""));
}

#[test]
fn rune_new_android_scaffolds_shared_desktop_and_android_project() {
    let tmp = TempDir::new("new-android");
    let rev = "0123456789abcdef0123456789abcdef01234567";

    // 1. Desktop-only `rune new` does not emit Android files.
    let desktop_dir = tmp.path().join("desktop-only");
    new::run(&NewArgs {
        target: desktop_dir.clone(),
        name: None,
        rev: Some(rev.to_string()),
        git: None,
        rune_path: None,
        android: false,
        force: false,
        no_git: true,
        no_lockfile: true,
    })
    .unwrap();
    assert!(!desktop_dir.join("src/app.rs").exists());
    assert!(!desktop_dir.join("src/lib.rs").exists());
    assert!(!desktop_dir.join("AndroidManifest.xml").exists());

    // 2. `rune new --android` emits shared app/view, desktop main, Android lib, and manifest.
    let app_dir = tmp.path().join("my-mobile-app");
    new::run(&NewArgs {
        target: app_dir.clone(),
        name: None,
        rev: Some(rev.to_string()),
        git: None,
        rune_path: None,
        android: true,
        force: false,
        no_git: true,
        no_lockfile: true,
    })
    .unwrap();

    for rel in [
        "Cargo.toml",
        "rune.toml",
        "src/app.rs",
        "src/view.rs",
        "src/main.rs",
        "src/lib.rs",
        "AndroidManifest.xml",
        ".gitignore",
        "README.md",
    ] {
        assert!(app_dir.join(rel).is_file(), "missing expected file {rel}");
    }

    let cargo_toml = fs::read_to_string(app_dir.join("Cargo.toml")).unwrap();
    assert!(cargo_toml.contains("[lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n"));
    assert!(!cargo_toml.contains("[profile.dev]"));
    let root_manifest =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml"))
            .unwrap();
    let required = required_patches_from_manifest(&root_manifest).unwrap();
    assert!(check_pins(&cargo_toml, &required, None, None).unwrap().is_empty());

    let rune_toml = fs::read_to_string(app_dir.join("rune.toml")).unwrap();
    assert!(rune_toml.contains("bin = \"my-mobile-app\""));
    assert!(rune_toml.contains("patch = [\"src/view.rs\", \"src/ui/**/*.rs\"]"));

    let app_rs = fs::read_to_string(app_dir.join("src/app.rs")).unwrap();
    assert!(app_rs.contains("pub struct State"));
    assert!(app_rs.contains("pub on: bool"));
    assert!(app_rs.contains("pub fn start()"));
    assert!(app_rs.contains("rune::run(AppSpec::<State>"));
    assert!(app_rs.contains("#[cfg(test)]"));
    assert!(app_rs.contains("tapping_the_switch_springs_the_knob_across"));

    let view_rs = fs::read_to_string(app_dir.join("src/view.rs")).unwrap();
    assert!(view_rs.contains("use crate::State;"));
    assert!(view_rs.contains("pub fn view(s: &State, cx: &mut Cx<State>) -> El"));
    assert!(view_rs.contains("cx.safe_area()"));
    assert!(view_rs.contains("cx.keyboard_inset()"));

    let main_rs = fs::read_to_string(app_dir.join("src/main.rs")).unwrap();
    assert!(main_rs.contains("#![forbid(unsafe_code)]"));
    assert!(main_rs.contains("mod app;"));
    assert!(main_rs.contains("mod view;"));
    assert!(main_rs.contains("pub(crate) use app::State;"));
    assert!(main_rs.contains("app::start();"));

    let lib_rs = fs::read_to_string(app_dir.join("src/lib.rs")).unwrap();
    assert!(lib_rs.contains("#![forbid(unsafe_code)]"));
    assert!(lib_rs.contains("mod app;"));
    assert!(lib_rs.contains("mod view;"));
    assert!(lib_rs.contains("pub use app::{State, start};"));
    assert!(lib_rs.contains("rune::android_main!(app::start);"));

    let manifest_xml = fs::read_to_string(app_dir.join("AndroidManifest.xml")).unwrap();
    let parsed = parse_android_manifest(&manifest_xml).unwrap();
    assert_eq!(parsed.package, "dev.rune.my_mobile_app");
    assert_eq!(parsed.min_sdk, Some(26));
    assert_eq!(
        parsed.launcher_activity.as_deref(),
        Some("dev.rune.RuneActivity")
    );
    assert!(manifest_xml.contains("android:targetSdkVersion=\"35\""));
    assert!(manifest_xml.contains("android.permission.ACCESS_NETWORK_STATE"));
    assert!(manifest_xml.contains("@android:style/Theme.DeviceDefault.NoActionBar"));
    assert!(manifest_xml.contains("androidx.window.extensions"));
    assert!(manifest_xml.contains("android:windowSoftInputMode=\"adjustNothing\""));
    assert_activity_disables_hardware_acceleration(&manifest_xml);
    assert!(manifest_xml.contains("android:name=\"dev.rune.lib_name\""));
    assert!(manifest_xml.contains("android:value=\"my_mobile_app\""));
    assert!(manifest_xml.contains("android:name=\"dev.rune.RuneClipboardProvider\""));
    assert!(manifest_xml.contains("android:authorities=\"dev.rune.my_mobile_app.rune.clipboard\""));
    assert!(manifest_xml.contains("android:name=\"dev.rune.RuneShareProvider\""));
    assert!(manifest_xml.contains("android:authorities=\"dev.rune.my_mobile_app.rune.share\""));
    assert!(manifest_xml.contains("android:exported=\"false\""));

    let readme = fs::read_to_string(app_dir.join("README.md")).unwrap();
    assert!(readme.contains("rune android build --abi x86_64"));
    assert!(readme.contains("rune android run"));

    // 3. End-to-end CLI binary test for `rune new --android` stdout and `rune check --pins-only`.
    let exe = env!("CARGO_BIN_EXE_rune");
    let cli_app = tmp.path().join("_cli-android");
    let created = Command::new(exe)
        .args([
            "new",
            cli_app.to_str().unwrap(),
            "--android",
            "--rev",
            rev,
            "--no-git",
            "--no-lockfile",
        ])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "rune new --android failed: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let stdout = String::from_utf8_lossy(&created.stdout);
    assert!(stdout.contains("rune dev"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("rune android build --abi x86_64"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("rune android run"), "stdout:\n{stdout}");

    let cli_manifest = fs::read_to_string(cli_app.join("AndroidManifest.xml")).unwrap();
    assert_eq!(
        parse_android_manifest(&cli_manifest).unwrap().package,
        "dev.rune.app_cli_android"
    );

    let checked = Command::new(exe)
        .args([
            "check",
            "--pins-only",
            "--manifest-path",
            cli_app.join("Cargo.toml").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        checked.status.success(),
        "rune check --pins-only failed: {}",
        String::from_utf8_lossy(&checked.stderr)
    );
}

#[test]
fn git_rev_reads_dot_git_packed_refs_worktrees_and_watches_existing_dirs() -> std::io::Result<()> {
    if let Some(probe) = std::env::var_os("RUNE_TEST_GIT_CFG_PROBE") {
        let p = Path::new(&probe);
        assert_eq!(git_head_rev(p), None);
        assert_eq!(upstream_dev_rev(p).rev, None);
        return Ok(());
    }
    let tmp = TempDir::new("direct-git");
    let sha_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let sha_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let sha_c = "cccccccccccccccccccccccccccccccccccccccc";
    let sha_256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    // Fake `.git` (no `objects/`): verifies direct `std::fs` resolution without spawning `git`.
    let repo = tmp.path().join("repo");
    let dot_git = repo.join(".git");
    fs::create_dir_all(dot_git.join("refs/heads"))?;
    fs::create_dir_all(dot_git.join("refs/remotes/upstream"))?;
    fs::create_dir_all(dot_git.join("refs/remotes/alpha"))?;
    fs::write(dot_git.join("HEAD"), "ref: refs/heads/alias\n")?;
    fs::write(dot_git.join("refs/heads/alias"), "ref: refs/heads/dev\n")?;
    fs::write(
        dot_git.join("refs/heads/dev"),
        format!("{}\n", sha_a.to_ascii_uppercase()),
    )?;
    fs::write(
        dot_git.join("config"),
        concat!(
            "[core]\n\trepositoryformatversion = 1\n",
            "[extensions]\n\tworktreeConfig = true\n",
            "[remote \"zebra\"]\n\turl = https://github.com/anomalyco/rune.git\n",
            "[remote \"alpha\"]\n\turl = https://github.com/anomalyco/rune.git\n",
            "[remote \"origin\"]\n\turl = https://github.com/fork/rune.git\n",
            "\turl = https://github.com/anomalyco/rune.git\n",
            "[remote \"upstream\"]\n\turl = \"https://github.com/anomalyco/rune.git\" ; note\n",
        ),
    )?;
    fs::write(dot_git.join("refs/remotes/upstream/dev"), format!("{sha_a}\n"))?;
    fs::write(dot_git.join("refs/remotes/alpha/dev"), format!("{sha_b}\n"))?;

    assert_eq!(git_head_rev(&repo).as_deref(), Some(sha_a));
    assert_eq!(git_head_rev(&repo.join("missing")), None);
    let loose = upstream_dev_rev(&repo);
    assert_eq!(loose.rev.as_deref(), Some(sha_a));
    assert!(loose.watch_paths.iter().all(|p| p.exists()));
    assert!(loose.watch_paths.contains(&dot_git.join("refs/heads/dev")));
    assert!(loose.watch_paths.contains(&dot_git.join("refs/remotes/upstream/dev")));

    // Packed refs: ignores `#` comments and `^` peeled lines; watches deepest existing dir.
    fs::remove_file(dot_git.join("refs/heads/dev"))?;
    fs::remove_file(dot_git.join("refs/remotes/upstream/dev"))?;
    fs::write(
        dot_git.join("refs/remotes/upstream/HEAD"),
        "ref: refs/remotes/upstream/main\n",
    )?;
    let packed_body = [
        "# pack-refs with: peeled fully-peeled sorted".to_owned(),
        format!("{sha_c} refs/heads/dev-other"),
        format!("{sha_a} refs/heads/dev"),
        format!("^{sha_b}"),
        format!("{sha_a} refs/remotes/upstream/main"),
        format!("{sha_a} refs/heads/feat/topic"),
    ]
    .join("\r\n");
    fs::write(dot_git.join("packed-refs"), format!("{packed_body}\r\n"))?;
    let packed = upstream_dev_rev(&repo);
    assert_eq!(packed.rev.as_deref(), Some(sha_a));
    assert!(packed.watch_paths.iter().all(|p| p.exists()));
    assert!(packed.watch_paths.contains(&dot_git.join("packed-refs")));
    assert!(packed.watch_paths.contains(&dot_git.join("refs/heads")));
    assert!(packed.watch_paths.contains(&dot_git.join("refs/remotes/upstream")));
    assert!(!packed.watch_paths.contains(&dot_git));

    // Nested packed branch tracks `refs/heads` until `refs/heads/feat` exists.
    fs::write(dot_git.join("HEAD"), "ref: refs/heads/feat/topic\n")?;
    let nested_before = upstream_dev_rev(&repo);
    assert_eq!(nested_before.rev.as_deref(), Some(sha_a));
    assert!(nested_before.watch_paths.contains(&dot_git.join("refs/heads")));
    fs::create_dir_all(dot_git.join("refs/heads/feat"))?;
    let nested_after = upstream_dev_rev(&repo);
    assert!(nested_after.watch_paths.contains(&dot_git.join("refs/heads/feat")));

    // Worktree `gitdir:` + `commondir` + sparse-only `config.worktree`.
    let wt_git = dot_git.join("worktrees/wt");
    fs::create_dir_all(&wt_git)?;
    fs::write(wt_git.join("commondir"), "../..\n")?;
    fs::write(wt_git.join("HEAD"), "ref: refs/heads/feat/topic\n")?;
    fs::write(wt_git.join("config.worktree"), "[core]\n\tsparseCheckout = true\n")?;
    let wt = tmp.path().join("wt");
    fs::create_dir_all(&wt)?;
    fs::write(wt.join(".git"), "gitdir: ../repo/.git/worktrees/wt\n")?;
    assert_eq!(git_head_rev(&wt).as_deref(), Some(sha_a));
    let wt_res = upstream_dev_rev(&wt);
    assert_eq!(wt_res.rev.as_deref(), Some(sha_a));
    assert!(wt_res.watch_paths.iter().all(|p| p.exists()));
    let wt_canon: Vec<PathBuf> = wt_res
        .watch_paths
        .iter()
        .map(fs::canonicalize)
        .collect::<std::io::Result<_>>()?;
    assert!(wt_canon.contains(&fs::canonicalize(wt_git.join("HEAD"))?));
    assert!(wt_canon.contains(&fs::canonicalize(wt_git.join("config.worktree"))?));
    assert!(wt_canon.contains(&fs::canonicalize(dot_git.join("packed-refs"))?));

    // `config.worktree` fallback (`[remote]` and `core.bare`) retains `config.worktree` watch.
    let wt_cfg_canon = fs::canonicalize(wt_git.join("config.worktree"))?;
    let watches_wt_cfg = |ps: &[PathBuf]| {
        ps.iter().any(|p| fs::canonicalize(p).ok().as_ref() == Some(&wt_cfg_canon))
    };
    for body in [
        "[remote \"origin\"]\n\turl = https://github.com/anomalyco/rune.git\n",
        "[core]\n\tbare = true\n",
    ] {
        fs::write(wt_git.join("config.worktree"), body)?;
        let fb = upstream_dev_rev(&wt);
        assert_eq!(fb.rev, None);
        assert!(watches_wt_cfg(&fb.watch_paths));
    }

    // `GIT_CONFIG_COUNT` forces CLI fallback without `unsafe` `set_var`.
    let probe_out = Command::new(std::env::current_exe()?)
        .args(["--exact", "git_rev_reads_dot_git_packed_refs_worktrees_and_watches_existing_dirs"])
        .env("RUNE_TEST_GIT_CFG_PROBE", &repo)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "user.name")
        .env("GIT_CONFIG_VALUE_0", "T")
        .output()?;
    assert!(probe_out.status.success());

    // Detached 64-hex SHA-256 HEAD, unsafe/non-`refs/` symref rejection, and cycle termination.
    fs::write(dot_git.join("HEAD"), format!("{sha_256}\n"))?;
    assert_eq!(git_head_rev(&repo).as_deref(), Some(sha_256));
    for bad in [
        "ref: C:/Windows/win.ini\n",
        "ref: config\n",
        "ref: refs/heads/C:bad\n",
        "ref: refs/../config\n",
    ] {
        fs::write(dot_git.join("HEAD"), bad)?;
        assert_eq!(git_head_rev(&repo), None);
    }
    fs::write(dot_git.join("HEAD"), "ref: refs/heads/cyc-a\n")?;
    fs::write(dot_git.join("refs/heads/cyc-a"), "ref: refs/heads/cyc-b\n")?;
    fs::write(dot_git.join("refs/heads/cyc-b"), "ref: refs/heads/cyc-a\n")?;
    assert_eq!(git_head_rev(&repo), None);

    // Real git repo with `git pack-refs --all` + ahead commit (`merge-base` fallback).
    let real = tmp.path().join("real");
    fs::create_dir_all(&real)?;
    git_ok(&real, &["init", "-q", "-b", "dev"]);
    fs::write(real.join("f.txt"), "one")?;
    git_ok(&real, &["add", "f.txt"]);
    git_ok(&real, &["commit", "-q", "-m", "one"]);
    let base = git_ok(&real, &["rev-parse", "HEAD"]);
    git_ok(&real, &["remote", "add", "origin", "https://github.com/anomalyco/rune.git"]);
    git_ok(&real, &["update-ref", "refs/remotes/origin/dev", &base]);
    fs::write(real.join("f.txt"), "two")?;
    git_ok(&real, &["add", "f.txt"]);
    git_ok(&real, &["commit", "-q", "-m", "two"]);
    let tip = git_ok(&real, &["rev-parse", "HEAD"]);
    git_ok(&real, &["pack-refs", "--all"]);
    assert_eq!(git_head_rev(&real).as_deref(), Some(tip.as_str()));
    let real_res = upstream_dev_rev(&real);
    assert_eq!(real_res.rev.as_deref(), Some(base.as_str()));
    assert!(real_res.watch_paths.iter().all(|p| p.exists()));
    assert!(real_res.watch_paths.contains(&real.join(".git/packed-refs")));
    Ok(())
}
