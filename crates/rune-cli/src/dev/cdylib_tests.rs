use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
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
    CdylibControl, FastLinkerProbe, KEEP_GENERATIONS, SHARED_DYLIB_CARGO_CONFIG, TargetPlatform,
    build_cdylib_cargo_args, build_cdylib_cargo_args_with, build_cdylib_cargo_args_with_options,
    build_host_run_args, build_host_run_args_with_options, built_cdylib_path,
    cdylib_build_env_overrides, cleanup_stale_generations, detect_cdylib_in_manifest_str,
    detect_cdylib_target, dylib_prefix_and_ext, fast_linker_rustc_args,
    has_cdylib_opt_in_in_manifest_str, has_explicit_linker_in_cargo_config,
    has_explicit_linker_in_env, has_shared_dylib_opt_in_in_manifest_str, next_generation_in_dir,
    parse_restart_required_line, parse_shadow_generation, parse_shared_dylib_env,
    scan_cdylib_changes, select_linux_linker_flag, shadow_filename, shared_dylib_loader_env_var,
    shared_dylib_rustc_args, shared_dylib_search_dirs, stage_shadow_copy,
    stage_shadow_copy_and_notify, sysroot_rust_lld_dir,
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

    let manifest =
        crate::json::parse_slice(&fs::read(staging.join("current.json")).unwrap()).unwrap();
    assert_eq!(manifest.get("generation").and_then(rune_json::Value::as_u64), Some(5));
    assert!(manifest.get("path").and_then(rune_json::Value::as_str).unwrap().ends_with("gen-5.dll"));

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
        assert_eq!(dest, staging.join("gen-3.dll"));
        assert_eq!(fs::read(dest).unwrap(), b"v3");
        let manifest =
            crate::json::parse_slice(&fs::read(staging.join("current.json")).unwrap()).unwrap();
        assert_eq!(manifest.get("generation").and_then(rune_json::Value::as_u64), Some(2));
        assert!(staging.join("gen-1.dll").exists());
    })
    .unwrap();

    assert!(callback_ran);
    assert_eq!(staged, staging.join("gen-3.dll"));
    let manifest =
        crate::json::parse_slice(&fs::read(staging.join("current.json")).unwrap()).unwrap();
    assert_eq!(manifest.get("generation").and_then(rune_json::Value::as_u64), Some(3));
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
fn fast_linker_flags_match_windows_linux_macos_and_respect_target_scoped_config() {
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

    assert_eq!(
        fast_linker_rustc_args(TargetPlatform::MacOs, FastLinkerProbe::default(), false),
        vec!["-C", "split-debuginfo=off"]
    );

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

    // Target-scoped `.cargo/config.toml` detection: Windows linker does not disable Linux/macOS.
    let win_only_cfg = "[target.x86_64-pc-windows-msvc]\nlinker = \"lld-link\"\n";
    assert!(has_explicit_linker_in_cargo_config(
        win_only_cfg,
        "x86_64-pc-windows-msvc"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        win_only_cfg,
        "x86_64-unknown-linux-gnu"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        win_only_cfg,
        "aarch64-apple-darwin"
    ));

    let linux_cfg_expr =
        "[target.'cfg(target_os = \"linux\")']\nrustflags = [\"-C\", \"link-arg=-fuse-ld=mold\"]\n";
    assert!(has_explicit_linker_in_cargo_config(
        linux_cfg_expr,
        "x86_64-unknown-linux-gnu"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        linux_cfg_expr,
        "aarch64-apple-darwin"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        linux_cfg_expr,
        "x86_64-pc-windows-msvc"
    ));

    assert!(has_explicit_linker_in_cargo_config(
        "[target.'cfg(all())']\nrustflags = [\"-C\", \"link-arg=-fuse-ld=lld\"]\n",
        "aarch64-apple-darwin"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        "[build]\nrustflags = [\"-C\", \"target-cpu=native\"]\n",
        "x86_64-unknown-linux-gnu"
    ));

    // Env var detection respects active target triple and recognizes CARGO_BUILD_RUSTFLAGS.
    let win_env = vec![(
        "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER".to_string(),
        "lld-link".to_string(),
    )];
    assert!(has_explicit_linker_in_env(
        &win_env,
        "x86_64-pc-windows-msvc"
    ));
    assert!(!has_explicit_linker_in_env(
        &win_env,
        "x86_64-unknown-linux-gnu"
    ));
    assert!(has_explicit_linker_in_env(
        &[(
            "CARGO_BUILD_RUSTFLAGS".to_string(),
            "-C link-arg=-fuse-ld=mold".to_string()
        )],
        "x86_64-unknown-linux-gnu"
    ));
    assert!(has_explicit_linker_in_env(
        &[(
            "RUSTFLAGS".to_string(),
            "-C link-arg=--ld-path=wild".to_string()
        )],
        "x86_64-unknown-linux-gnu"
    ));
    assert!(!has_explicit_linker_in_env(
        &[("RUSTFLAGS".to_string(), "-C debuginfo=0".to_string())],
        "x86_64-unknown-linux-gnu"
    ));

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
fn linux_linker_probe_verifies_cc_driver_flag_support() {
    let tmp = TempDir::new("linux-cc-probe");
    let bin = tmp.path().to_path_buf();
    fs::write(bin.join("wild"), b"").unwrap();
    fs::write(bin.join("mold"), b"").unwrap();
    fs::write(bin.join("ld.lld"), b"").unwrap();
    let dirs = vec![bin];

    // Clang-like cc accepting --ld-path=wild picks wild.
    let clang_probe = select_linux_linker_flag(&dirs, |f| f == "--ld-path=wild");
    assert_eq!(
        fast_linker_rustc_args(TargetPlatform::Linux, clang_probe, false),
        vec!["-C", "link-arg=--ld-path=wild"]
    );

    // GCC 12+ rejects Clang's --ld-path=wild and accepts -fuse-ld=mold -> picks mold.
    let gcc12_probe = select_linux_linker_flag(&dirs, |f| f == "-fuse-ld=mold");
    assert_eq!(
        fast_linker_rustc_args(TargetPlatform::Linux, gcc12_probe, false),
        vec!["-C", "link-arg=-fuse-ld=mold"]
    );

    // Older GCC rejects both --ld-path=wild and -fuse-ld=mold, accepts -fuse-ld=lld -> picks lld.
    let old_gcc_probe = select_linux_linker_flag(&dirs, |f| f == "-fuse-ld=lld");
    assert_eq!(
        fast_linker_rustc_args(TargetPlatform::Linux, old_gcc_probe, false),
        vec!["-C", "link-arg=-fuse-ld=lld"]
    );

    // Driver rejecting all candidate flags falls back cleanly to default linker.
    let unsupported_probe = select_linux_linker_flag(&dirs, |_| false);
    assert!(fast_linker_rustc_args(TargetPlatform::Linux, unsupported_probe, false).is_empty());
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

    fs::write(&lib_rs, "pub fn a() -> u32 { 333 }\n").unwrap();
    let full_diff = scan_cdylib_changes(&layout, &mut cache, &mut baseline, None).unwrap();
    assert_eq!(full_diff.all_changed(), vec!["external/src/lib.rs"]);
}

#[test]
fn cdylib_control_broadcasts_reload_lines_and_replays_latest_on_late_connect() {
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
        if !control.inner.state.lock().unwrap().clients.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    let staged_v3 = staging.join("gen-3.dll");
    let count = control.notify_reload(3, &staged_v3);
    assert_eq!(count, 1);

    let line = client.join().unwrap();
    assert_eq!(line, format!("RELOAD 3 {}\n", staged_v3.display()));

    // A host connecting AFTER notify_reload (e.g. racing with current.json write) immediately
    // receives the latest published generation replayed on accept.
    let late_stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    late_stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut late_reader = BufReader::new(late_stream);
    let mut replayed = String::new();
    late_reader.read_line(&mut replayed).unwrap();
    assert_eq!(replayed, format!("RELOAD 3 {}\n", staged_v3.display()));

    // Subsequent broadcast also reaches the late-connected client.
    let staged_v4 = staging.join("gen-4.dll");
    assert_eq!(control.notify_reload(4, &staged_v4), 1);
    let mut next_line = String::new();
    late_reader.read_line(&mut next_line).unwrap();
    assert_eq!(next_line, format!("RELOAD 4 {}\n", staged_v4.display()));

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

#[test]
fn cdylib_control_round_trips_bidirectional_restart_required_over_loopback() {
    assert_eq!(parse_restart_required_line("RESTART_REQUIRED 7\n"), Some(7));
    assert_eq!(
        parse_restart_required_line("RESTART_REQUIRED 42\r\n"),
        Some(42)
    );
    assert_eq!(parse_restart_required_line("RELOAD 7 /tmp/a.so"), None);
    assert_eq!(parse_restart_required_line("RESTART_REQUIRED nope"), None);
    assert_eq!(parse_restart_required_line("RESTART_REQUIRED "), None);

    let control = CdylibControl::new(None).unwrap();
    let addr = control.control_addr();
    assert_eq!(control.take_restart_required(), None);

    let mut client = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    for _ in 0..200 {
        if !control.inner.state.lock().unwrap().clients.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    // Server -> host RELOAD over loopback.
    let staged_v5 = control.staging_dir().join("gen-5.dll");
    assert_eq!(control.notify_reload(5, &staged_v5), 1);
    let mut reader = BufReader::new(client.try_clone().unwrap());
    let mut reload_line = String::new();
    reader.read_line(&mut reload_line).unwrap();
    assert_eq!(reload_line, format!("RELOAD 5 {}\n", staged_v5.display()));

    // Host -> server RESTART_REQUIRED over the same bidirectional TCP connection.
    client.write_all(b"RESTART_REQUIRED 5\n").unwrap();
    client.flush().unwrap();

    let mut received = None;
    for _ in 0..200 {
        if let Some(generation) = control.take_restart_required() {
            received = Some(generation);
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(received, Some(5));
    assert_eq!(
        control.take_restart_required(),
        None,
        "take_restart_required consumes once"
    );

    // Unterminated trailing line at EOF (no newline) must be ignored.
    let mut partial = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    partial.write_all(b"RESTART_REQUIRED 9").unwrap();
    partial.flush().unwrap();
    drop(partial);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(
        control.take_restart_required(),
        None,
        "unterminated trailing line at EOF must not trigger restart"
    );
}

#[test]
fn shared_dylib_opt_in_manifest_env_and_cargo_args() {
    let hyphen = r#"
[package]
name = "demo"

[package.metadata.rune]
hot = "cdylib"
shared-dylib = true
"#;
    assert!(has_shared_dylib_opt_in_in_manifest_str(hyphen));

    let underscore = r#"
[package]
name = "demo"

[package.metadata.rune]
shared_dylib = true
"#;
    assert!(has_shared_dylib_opt_in_in_manifest_str(underscore));

    let disabled = r#"
[package]
name = "demo"

[package.metadata.rune]
hot = "cdylib"
shared-dylib = false
"#;
    assert!(!has_shared_dylib_opt_in_in_manifest_str(disabled));
    assert!(!has_shared_dylib_opt_in_in_manifest_str(
        "[package]\nname = \"demo\"\n"
    ));

    assert_eq!(parse_shared_dylib_env(Some("1")), Some(true));
    assert_eq!(parse_shared_dylib_env(Some("TRUE")), Some(true));
    assert_eq!(parse_shared_dylib_env(Some("0")), Some(false));
    assert_eq!(parse_shared_dylib_env(Some("false")), Some(false));
    assert_eq!(parse_shared_dylib_env(Some("maybe")), None);
    assert_eq!(parse_shared_dylib_env(None), None);

    assert!(shared_dylib_rustc_args(false).is_empty());
    assert_eq!(
        shared_dylib_rustc_args(true),
        vec!["-C".to_string(), "prefer-dynamic".to_string()]
    );

    assert_eq!(shared_dylib_loader_env_var(true, false), "PATH");
    assert_eq!(
        shared_dylib_loader_env_var(false, true),
        "DYLD_FALLBACK_LIBRARY_PATH"
    );
    assert_eq!(shared_dylib_loader_env_var(false, false), "LD_LIBRARY_PATH");

    let cfg = sample_cfg(true);
    let linker_args = vec!["-C".to_string(), "link-arg=-fuse-ld=lld".to_string()];
    let default_cdylib = build_cdylib_cargo_args_with_options(&cfg, true, &linker_args, false);
    assert!(
        !default_cdylib
            .iter()
            .any(|a| a == SHARED_DYLIB_CARGO_CONFIG)
    );
    let default_host = build_host_run_args_with_options(&cfg, false);
    assert!(!default_host.iter().any(|a| a == SHARED_DYLIB_CARGO_CONFIG));

    // When shared_dylib is enabled, BOTH host and cdylib receive -C prefer-dynamic consistently.
    let shared_cdylib = build_cdylib_cargo_args_with_options(&cfg, true, &linker_args, true);
    assert!(
        shared_cdylib
            .windows(2)
            .any(|w| w == ["--config", SHARED_DYLIB_CARGO_CONFIG])
    );
    let shared_host = build_host_run_args_with_options(&cfg, true);
    assert!(
        shared_host
            .windows(2)
            .any(|w| w == ["--config", SHARED_DYLIB_CARGO_CONFIG])
    );
    let sep = shared_cdylib
        .iter()
        .position(|a| a == "--")
        .expect("separator before rustc args");
    assert_eq!(
        &shared_cdylib[sep + 1..],
        &["-C".to_string(), "link-arg=-fuse-ld=lld".to_string()]
    );

    let dirs = shared_dylib_search_dirs(Path::new("/t"), "debug", Some(Path::new("/sysroot/lib")));
    assert_eq!(
        dirs,
        vec![
            PathBuf::from("/t/debug"),
            PathBuf::from("/t/debug/deps"),
            PathBuf::from("/sysroot/lib"),
        ]
    );
}

#[test]
fn cdylib_control_disconnects_oversized_unterminated_client_and_keeps_serving() {
    let control = CdylibControl::new(None).unwrap();
    let addr = control.control_addr();
    let mut oversized = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    oversized
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    for _ in 0..400 {
        if !control.inner.state.lock().unwrap().clients.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(control.inner.state.lock().unwrap().clients.len(), 1);

    let limit = crate::dev::state::MAX_CONTROL_LINE_BYTES;
    let mut payload = Vec::with_capacity(limit + 84);
    payload.extend_from_slice(b"RESTART_REQUIRED 42 ");
    payload.resize(limit + 84, b' ');
    oversized.write_all(&payload).ok();
    oversized.flush().ok();

    for _ in 0..400 {
        if control.inner.state.lock().unwrap().clients.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(control.inner.state.lock().unwrap().clients.is_empty());
    let mut reader = BufReader::new(oversized);
    match reader.fill_buf() {
        Ok(&[]) => {}
        Err(err)
            if !matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) => {}
        other => panic!("expected disconnect after oversized line, got {other:?}"),
    }
    assert_eq!(control.take_restart_required(), None);

    let mut healthy = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    healthy.write_all(b"RESTART_REQUIRED 7\n").unwrap();
    healthy.flush().unwrap();
    let mut received = None;
    for _ in 0..400 {
        if let Some(generation) = control.take_restart_required() {
            received = Some(generation);
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(received, Some(7));
}
