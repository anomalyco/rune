use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crate::args::DevMode;
use crate::config::{CrateMeta, FileDevConfig, ResolvedDevConfig};
use crate::dev::mirror::discover_layout;
use crate::watch::{FileCache, scan_sources_arc};

use super::{
    CdylibControl, FastLinkerProbe, KEEP_GENERATIONS, TargetPlatform, build_cdylib_cargo_args,
    build_cdylib_cargo_args_with, build_host_run_args, built_cdylib_path,
    cdylib_build_env_overrides, cleanup_stale_generations, detect_cdylib_in_manifest_str,
    detect_cdylib_target, dylib_prefix_and_ext, fast_linker_rustc_args,
    has_cdylib_opt_in_in_manifest_str, has_explicit_linker_in_cargo_config,
    has_explicit_linker_in_env, next_generation_in_dir, parse_shadow_generation,
    scan_cdylib_changes, shadow_filename, stage_shadow_copy, stage_shadow_copy_and_notify,
    sysroot_rust_lld_dir,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-cdylib-test-{tag}-{}-{id}",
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

fn sample_cfg(has_hot_feature: bool) -> ResolvedDevConfig {
    ResolvedDevConfig {
        meta: CrateMeta {
            manifest_path: PathBuf::from("/ws/app/Cargo.toml"),
            crate_dir: PathBuf::from("/ws/app"),
            workspace_root: PathBuf::from("/ws"),
            package_name: "my-app".to_string(),
            package_version: Some("0.1.0".to_string()),
            has_hot_feature,
            has_hot_profile: false,
            metadata_dev: FileDevConfig::default(),
        },
        config_source: None,
        package: "my-app".to_string(),
        bin: Some("my-app".to_string()),
        features: vec!["extra".to_string()],
        patch: vec!["src/view.rs".to_string()],
        port: 18745,
        mode: DevMode::Cdylib,
        interactive: None,
        jobs: 8,
        target_dir: None,
        app_args: vec!["--title".to_string(), "two words".to_string()],
    }
}

#[test]
fn detects_cdylib_targets_with_normalized_and_custom_names() {
    let basic = r#"
[package]
name = "demo-app"
version = "0.1.0"

[lib]
crate-type = ["cdylib", "rlib"]
"#;
    assert_eq!(
        detect_cdylib_in_manifest_str(basic).as_deref(),
        Some("demo_app")
    );

    let custom = r#"
[package]
name = "demo-app"

[lib]
name = "custom-view"
crate-type = ["cdylib"]
"#;
    assert_eq!(
        detect_cdylib_in_manifest_str(custom).as_deref(),
        Some("custom_view")
    );

    let rlib_only = r#"
[package]
name = "demo-app"

[lib]
crate-type = ["rlib"]
"#;
    assert_eq!(detect_cdylib_in_manifest_str(rlib_only), None);

    let bin_only = r#"
[package]
name = "demo-app"
"#;
    assert_eq!(detect_cdylib_in_manifest_str(bin_only), None);

    let tmp = TempDir::new("ws-detect");
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"host\", \"views\"]\n",
    )
    .unwrap();
    fs::create_dir_all(tmp.path().join("host")).unwrap();
    fs::write(
        tmp.path().join("host/Cargo.toml"),
        "[package]\nname = \"host\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(tmp.path().join("views")).unwrap();
    fs::write(
        tmp.path().join("views/Cargo.toml"),
        "[package]\nname = \"views\"\nversion = \"0.1.0\"\n[lib]\ncrate-type = [\"cdylib\"]\n",
    )
    .unwrap();
    assert_eq!(
        detect_cdylib_target(&tmp.path().join("host/Cargo.toml"), "host"),
        None
    );
    assert_eq!(
        detect_cdylib_target(&tmp.path().join("host/Cargo.toml"), "views").as_deref(),
        Some("views")
    );
}

#[test]
fn shadow_copy_filenames_and_stale_generation_cleanup_keep_last_two() {
    assert_eq!(dylib_prefix_and_ext(true, false), ("", "dll"));
    assert_eq!(dylib_prefix_and_ext(false, true), ("lib", "dylib"));
    assert_eq!(dylib_prefix_and_ext(false, false), ("lib", "so"));

    assert_eq!(shadow_filename(1, "dll"), "gen-1.dll");
    assert_eq!(shadow_filename(42, "dylib"), "gen-42.dylib");
    assert_eq!(shadow_filename(7, "so"), "gen-7.so");

    assert_eq!(parse_shadow_generation("gen-1.dll"), Some(1));
    assert_eq!(parse_shadow_generation("gen-42.dylib"), Some(42));
    assert_eq!(parse_shadow_generation("gen-7.so"), Some(7));
    assert_eq!(parse_shadow_generation("gen-7.pdb"), None);
    assert_eq!(parse_shadow_generation("current.json"), None);
    assert_eq!(parse_shadow_generation("gen-abc.dll"), None);

    assert_eq!(
        built_cdylib_path(Path::new("/t"), "debug", "my-app", true, false),
        PathBuf::from("/t/debug/my_app.dll")
    );
    assert_eq!(
        built_cdylib_path(Path::new("/t"), "debug", "my-app", false, true),
        PathBuf::from("/t/debug/libmy_app.dylib")
    );
    assert_eq!(
        built_cdylib_path(Path::new("/t"), "debug", "my-app", false, false),
        PathBuf::from("/t/debug/libmy_app.so")
    );

    let tmp = TempDir::new("shadow-cleanup");
    let built = tmp.path().join("my_app.dll");
    let staging = tmp.path().join("staging");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("notes.txt"), b"keep").unwrap();

    for generation in 1..=5u64 {
        fs::write(&built, format!("binary-v{generation}")).unwrap();
        let staged = stage_shadow_copy(&built, &staging, generation, "dll").unwrap();
        assert_eq!(staged, staging.join(format!("gen-{generation}.dll")));
        assert_eq!(
            fs::read(&staged).unwrap(),
            format!("binary-v{generation}").as_bytes()
        );
    }

    assert_eq!(KEEP_GENERATIONS, 2);
    assert!(!staging.join("gen-1.dll").exists());
    assert!(!staging.join("gen-2.dll").exists());
    assert!(!staging.join("gen-3.dll").exists());
    assert!(staging.join("gen-4.dll").exists());
    assert!(staging.join("gen-5.dll").exists());
    assert!(staging.join("notes.txt").exists());
    assert!(staging.join("current.json").is_file());

    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(staging.join("current.json")).unwrap()).unwrap();
    assert_eq!(manifest["generation"], 5);
    assert!(manifest["path"].as_str().unwrap().ends_with("gen-5.dll"));

    assert_eq!(cleanup_stale_generations(&staging, 1), 1);
    assert!(!staging.join("gen-4.dll").exists());
    assert!(staging.join("gen-5.dll").exists());
}

#[test]
fn notify_callback_fires_after_atomic_rename_and_before_manifest_and_cleanup() {
    let tmp = TempDir::new("notify-order");
    let built = tmp.path().join("demo.dll");
    let staging = tmp.path().join("staging");

    fs::write(&built, b"v1").unwrap();
    stage_shadow_copy(&built, &staging, 1, "dll").unwrap();
    fs::write(&built, b"v2").unwrap();
    stage_shadow_copy(&built, &staging, 2, "dll").unwrap();

    fs::write(&built, b"v3").unwrap();
    let mut callback_ran = false;
    let staged = stage_shadow_copy_and_notify(&built, &staging, 3, "dll", |dest| {
        callback_ran = true;
        // gen-3.dll is already atomically renamed and readable by the host.
        assert_eq!(dest, staging.join("gen-3.dll"));
        assert_eq!(fs::read(dest).unwrap(), b"v3");
        // current.json still points to gen-2 and gen-1 has not been pruned yet.
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(staging.join("current.json")).unwrap()).unwrap();
        assert_eq!(manifest["generation"], 2);
        assert!(staging.join("gen-1.dll").exists());
    })
    .unwrap();

    assert!(callback_ran);
    assert_eq!(staged, staging.join("gen-3.dll"));
    // After returning, current.json is updated to gen-3 and stale gen-1 is pruned.
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(staging.join("current.json")).unwrap()).unwrap();
    assert_eq!(manifest["generation"], 3);
    assert!(!staging.join("gen-1.dll").exists());
    assert!(staging.join("gen-2.dll").exists());
    assert!(staging.join("gen-3.dll").exists());
}

#[test]
fn warm_cdylib_args_use_cargo_rustc_offline_leaf_cgu64_and_clear_rustc_wrapper() {
    let cfg = sample_cfg(true);
    let initial_args = build_cdylib_cargo_args(&cfg);
    assert_eq!(initial_args[0], "rustc");
    assert!(
        initial_args
            .windows(2)
            .any(|w| w == ["--crate-type", "cdylib"])
    );
    assert!(initial_args.contains(&"--lib".to_string()));
    assert!(initial_args.contains(&"dev".to_string()));
    assert!(initial_args.contains(&"profile.dev.debug=0".to_string()));
    assert!(initial_args.contains(&"profile.dev.strip=\"none\"".to_string()));
    assert!(initial_args.contains(&"profile.dev.incremental=true".to_string()));
    assert!(initial_args.contains(&"profile.dev.package.my-app.opt-level=0".to_string()));
    assert!(initial_args.contains(&"profile.dev.package.my-app.codegen-units=64".to_string()));
    assert!(initial_args.contains(&"hot,extra".to_string()));
    assert!(!initial_args.contains(&"--offline".to_string()));
    assert!(!initial_args.contains(&"--".to_string()));

    let linker_args = vec![
        "-C".to_string(),
        "linker=rust-lld".to_string(),
        "-C".to_string(),
        "link-arg=/DEBUG:NONE".to_string(),
    ];
    let warm_args = build_cdylib_cargo_args_with(&cfg, true, &linker_args);
    let offline_pos = warm_args
        .iter()
        .position(|a| a == "--offline")
        .expect("warm rebuild must pass --offline");
    let dash_pos = warm_args
        .iter()
        .position(|a| a == "--")
        .expect("linker args must follow --");
    assert!(offline_pos < dash_pos, "--offline must precede --");
    assert_eq!(&warm_args[dash_pos + 1..], linker_args.as_slice());

    let target_dir = PathBuf::from("/ws/target");
    let initial_envs = cdylib_build_env_overrides(&cfg, &target_dir, false);
    assert!(initial_envs.contains(&("CARGO_BUILD_JOBS", OsString::from("8"))));
    assert!(!initial_envs.iter().any(|(k, _)| *k == "RUSTC_WRAPPER"));

    let warm_envs = cdylib_build_env_overrides(&cfg, &target_dir, true);
    assert!(warm_envs.contains(&("CARGO_BUILD_JOBS", OsString::from("8"))));
    assert!(warm_envs.contains(&("RUSTC_WRAPPER", OsString::new())));

    let run_args = build_host_run_args(&cfg);
    assert_eq!(run_args[0], "run");
    assert!(run_args.contains(&"--bin".to_string()));
    assert!(run_args.contains(&"my-app".to_string()));
    assert!(run_args.contains(&"profile.dev.strip=\"none\"".to_string()));
    assert!(run_args.contains(&"hot,extra".to_string()));
    assert!(run_args.ends_with(&[
        "--".to_string(),
        "--title".to_string(),
        "two words".to_string()
    ]));

    let cfg_no_hot = sample_cfg(false);
    let no_hot_args = build_cdylib_cargo_args(&cfg_no_hot);
    assert!(no_hot_args.contains(&"extra".to_string()));
    assert!(!no_hot_args.iter().any(|a| a.contains("hot")));
}

#[test]
fn fast_linker_flags_match_windows_linux_macos_and_respect_explicit_config() {
    // Windows MSVC: rust-lld > lld-link > link.exe, always with /DEBUG:NONE.
    assert_eq!(
        fast_linker_rustc_args(
            TargetPlatform::WindowsMsvc,
            FastLinkerProbe {
                has_rust_lld: true,
                has_lld_link: true,
                ..Default::default()
            },
            false,
        ),
        vec!["-C", "linker=rust-lld", "-C", "link-arg=/DEBUG:NONE"]
    );
    assert_eq!(
        fast_linker_rustc_args(
            TargetPlatform::WindowsMsvc,
            FastLinkerProbe {
                has_lld_link: true,
                ..Default::default()
            },
            false,
        ),
        vec!["-C", "linker=lld-link", "-C", "link-arg=/DEBUG:NONE"]
    );
    assert_eq!(
        fast_linker_rustc_args(
            TargetPlatform::WindowsMsvc,
            FastLinkerProbe::default(),
            false,
        ),
        vec!["-C", "link-arg=/DEBUG:NONE"]
    );

    // Linux: wild > mold > ld.lld > default.
    assert_eq!(
        fast_linker_rustc_args(
            TargetPlatform::Linux,
            FastLinkerProbe {
                has_wild: true,
                has_mold: true,
                has_ld_lld: true,
                ..Default::default()
            },
            false,
        ),
        vec!["-C", "link-arg=--ld-path=wild"]
    );
    assert_eq!(
        fast_linker_rustc_args(
            TargetPlatform::Linux,
            FastLinkerProbe {
                has_mold: true,
                has_ld_lld: true,
                ..Default::default()
            },
            false,
        ),
        vec!["-C", "link-arg=-fuse-ld=mold"]
    );
    assert_eq!(
        fast_linker_rustc_args(
            TargetPlatform::Linux,
            FastLinkerProbe {
                has_ld_lld: true,
                ..Default::default()
            },
            false,
        ),
        vec!["-C", "link-arg=-fuse-ld=lld"]
    );
    assert!(
        fast_linker_rustc_args(TargetPlatform::Linux, FastLinkerProbe::default(), false).is_empty()
    );

    // macOS: split-debuginfo=off skips dsymutil on ld_prime.
    assert_eq!(
        fast_linker_rustc_args(TargetPlatform::MacOs, FastLinkerProbe::default(), false),
        vec!["-C", "split-debuginfo=off"]
    );

    // Explicit user linker disables auto-selection on every platform.
    for platform in [
        TargetPlatform::WindowsMsvc,
        TargetPlatform::Linux,
        TargetPlatform::MacOs,
    ] {
        assert!(
            fast_linker_rustc_args(
                platform,
                FastLinkerProbe {
                    has_rust_lld: true,
                    has_wild: true,
                    ..Default::default()
                },
                true,
            )
            .is_empty()
        );
    }

    assert!(has_explicit_linker_in_cargo_config(
        "[target.x86_64-unknown-linux-gnu]\nlinker = \"clang\"\n"
    ));
    assert!(has_explicit_linker_in_cargo_config(
        "[target.'cfg(all())']\nrustflags = [\"-C\", \"link-arg=-fuse-ld=mold\"]\n"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        "[build]\nrustflags = [\"-C\", \"target-cpu=native\"]\n"
    ));

    assert!(has_explicit_linker_in_env(&[(
        "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER".to_string(),
        "lld-link".to_string()
    )]));
    assert!(has_explicit_linker_in_env(&[(
        "RUSTFLAGS".to_string(),
        "-C link-arg=--ld-path=wild".to_string()
    )]));
    assert!(!has_explicit_linker_in_env(&[(
        "RUSTFLAGS".to_string(),
        "-C debuginfo=0".to_string()
    )]));

    let tmp = TempDir::new("sysroot-lld");
    let bin = tmp.path().join("lib/rustlib/x86_64-pc-windows-msvc/bin");
    assert_eq!(
        sysroot_rust_lld_dir(tmp.path(), "x86_64-pc-windows-msvc"),
        None
    );
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("rust-lld.exe"), b"").unwrap();
    assert_eq!(
        sysroot_rust_lld_dir(tmp.path(), "x86_64-pc-windows-msvc"),
        Some(bin)
    );
}

#[test]
fn cdylib_incremental_scan_handles_single_file_edit_and_full_rescan() {
    let tmp = TempDir::new("cdylib-scan");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n[lib]\ncrate-type = [\"cdylib\"]\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    let lib_rs = root.join("src/lib.rs");
    fs::write(&lib_rs, "pub fn a() -> u32 { 1 }\n").unwrap();

    let layout = discover_layout(&root.join("Cargo.toml")).unwrap();
    let mut cache = FileCache::default();
    let mut baseline = scan_sources_arc(&mut cache, &layout.source_entries()).unwrap();

    fs::write(&lib_rs, "pub fn a() -> u32 { 22 }\n").unwrap();
    let diff = scan_cdylib_changes(
        &layout,
        &mut cache,
        &mut baseline,
        Some(std::slice::from_ref(&lib_rs)),
    )
    .unwrap();
    assert_eq!(diff.all_changed(), vec!["external/src/lib.rs"]);

    // Full rescan path (`paths = None`) also picks up edits cleanly.
    fs::write(&lib_rs, "pub fn a() -> u32 { 333 }\n").unwrap();
    let full_diff = scan_cdylib_changes(&layout, &mut cache, &mut baseline, None).unwrap();
    assert_eq!(full_diff.all_changed(), vec!["external/src/lib.rs"]);
}

#[test]
fn cdylib_control_broadcasts_reload_lines_and_cleans_owned_staging_dir() {
    let control = CdylibControl::new(None).unwrap();
    let staging = control.staging_dir().to_path_buf();
    assert!(staging.is_dir());
    assert!(control.control_addr().ip().is_loopback());

    let addr = control.control_addr();
    let client = thread::spawn(move || {
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line
    });

    for _ in 0..200 {
        if !control.inner.clients.lock().unwrap().is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    let staged_path = staging.join("gen-3.dll");
    let count = control.notify_reload(3, &staged_path);
    assert_eq!(count, 1);

    let line = client.join().unwrap();
    assert_eq!(line, format!("RELOAD 3 {}\n", staged_path.display()));

    drop(control);
    assert!(
        !staging.exists(),
        "owned staging dir must be removed on drop"
    );
}

#[test]
fn manifest_opt_in_and_monotonic_generation_numbering_prevent_stale_collisions() {
    let opted_in = r#"
[package]
name = "demo"

[lib]
crate-type = ["cdylib"]

[package.metadata.rune]
hot = "cdylib"
"#;
    assert!(has_cdylib_opt_in_in_manifest_str(opted_in));

    let dual_target = r#"
[package]
name = "kit-gallery"

[lib]
crate-type = ["cdylib", "rlib"]
"#;
    assert!(!has_cdylib_opt_in_in_manifest_str(dual_target));

    let tmp = TempDir::new("monotonic-gen");
    let staging = tmp.path().join("staging");
    assert_eq!(next_generation_in_dir(&staging), 1);

    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("gen-4.dll"), b"old4").unwrap();
    fs::write(staging.join("gen-5.dll"), b"old5").unwrap();
    assert_eq!(next_generation_in_dir(&staging), 6);

    let built = tmp.path().join("demo.dll");
    fs::write(&built, b"new6").unwrap();
    let staged =
        stage_shadow_copy(&built, &staging, next_generation_in_dir(&staging), "dll").unwrap();
    assert_eq!(staged, staging.join("gen-6.dll"));
    assert!(!staging.join("gen-4.dll").exists());
    assert!(staging.join("gen-5.dll").exists());
    assert!(staging.join("gen-6.dll").exists());
}
