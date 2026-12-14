use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crate::args::DevMode;
use crate::config::{CrateMeta, FileDevConfig, ResolvedDevConfig};

use super::{
    CdylibControl, KEEP_GENERATIONS, build_cdylib_cargo_args, build_host_run_args,
    built_cdylib_path, cleanup_stale_generations, detect_cdylib_in_manifest_str,
    detect_cdylib_target, dylib_prefix_and_ext, has_cdylib_opt_in_in_manifest_str,
    next_generation_in_dir, parse_shadow_generation, shadow_filename, stage_shadow_copy,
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
        jobs: 4,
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

    // Also verifies workspace sibling package lookup on disk.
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
    // Unrelated files in staging must survive cleanup.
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

    // Explicit cleanup to 1 removes gen-4 and leaves gen-5.
    assert_eq!(cleanup_stale_generations(&staging, 1), 1);
    assert!(!staging.join("gen-4.dll").exists());
    assert!(staging.join("gen-5.dll").exists());
}

#[test]
fn fast_incremental_cargo_args_enable_debug0_cgu16_and_preserve_app_args() {
    let cfg = sample_cfg(true);
    let lib_args = build_cdylib_cargo_args(&cfg);
    assert_eq!(lib_args[0], "build");
    assert!(lib_args.contains(&"--lib".to_string()));
    assert!(lib_args.contains(&"dev".to_string()));
    assert!(lib_args.contains(&"profile.dev.debug=0".to_string()));
    assert!(lib_args.contains(&"profile.dev.codegen-units=16".to_string()));
    assert!(lib_args.contains(&"profile.dev.incremental=true".to_string()));
    assert!(lib_args.contains(&"hot,extra".to_string()));

    let run_args = build_host_run_args(&cfg);
    assert_eq!(run_args[0], "run");
    assert!(run_args.contains(&"--bin".to_string()));
    assert!(run_args.contains(&"my-app".to_string()));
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

    // Wait briefly for the accept thread to register the client.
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
    assert!(!staging.exists(), "owned staging dir must be removed on drop");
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
    let staged = stage_shadow_copy(&built, &staging, next_generation_in_dir(&staging), "dll").unwrap();
    assert_eq!(staged, staging.join("gen-6.dll"));
    assert!(!staging.join("gen-4.dll").exists());
    assert!(staging.join("gen-5.dll").exists());
    assert!(staging.join("gen-6.dll").exists());
}