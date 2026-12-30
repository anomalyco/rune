//! Unit tests for Cargo target-directory parsing and resolution in `rune bundle`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::bundle::BundleArgs;
use crate::bundle::config::{
    BundleEnv, resolve_bundle_config_with_env, resolve_bundle_config_with_target_resolver,
};
use crate::bundle::pipeline::{build_cargo_build_command, planned_built_binary_path};
use crate::bundle::privileged_updater::{
    build_helper_cargo_build_command, planned_helper_binary_path,
};
use crate::config::parse_cargo_target_directory;
use crate::fs_safe::PrivateTempDir;

fn write_demo_project(dir: &Path, rune_toml: Option<&str>) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    if let Some(cfg) = rune_toml {
        fs::write(dir.join("rune.toml"), cfg).unwrap();
    }
}

#[test]
fn parse_cargo_target_directory_reads_json_and_rejects_malformed_payloads() {
    let parsed = parse_cargo_target_directory(
        br#"{"packages":[],"workspace_root":"/work/app","target_directory":"/shared/cargo-target"}"#,
    )
    .unwrap();
    assert_eq!(parsed, PathBuf::from("/shared/cargo-target"));

    assert!(parse_cargo_target_directory(b"not-json").is_err());
    assert!(parse_cargo_target_directory(br#"{"packages":[]}"#).is_err());
    assert!(parse_cargo_target_directory(br#"{"target_directory":""}"#).is_err());
}

#[test]
fn resolve_bundle_config_with_env_stays_isolated_and_preserves_explicit_target_dir() {
    let td = PrivateTempDir::new("rune-bundle-td-unit").unwrap();
    write_demo_project(td.path(), None);
    fs::create_dir_all(td.path().join(".cargo")).unwrap();
    fs::write(
        td.path().join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"cfg-target\"\n",
    )
    .unwrap();

    // Pure `resolve_bundle_config_with_env` does not probe host env or `.cargo/config.toml`.
    let default_cfg =
        resolve_bundle_config_with_env(&BundleArgs::default(), td.path(), &BundleEnv::default())
            .unwrap();
    assert_eq!(default_cfg.target_dir, None);
    assert_eq!(
        default_cfg.effective_target_dir(),
        default_cfg.workspace_root.join("target")
    );
    assert_eq!(
        default_cfg.out_dir,
        default_cfg.workspace_root.join("target").join("bundle")
    );
    let default_cmd = build_cargo_build_command(&default_cfg);
    assert!(!default_cmd.args.iter().any(|a| a == "--target-dir"));

    // Explicit `--target-dir` populates `cfg.target_dir`, default `out_dir`, and `effective_target_dir`.
    let explicit = td.path().join("explicit-target");
    let explicit_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target_dir: Some(explicit.clone()),
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    assert_eq!(explicit_cfg.target_dir.as_deref(), Some(explicit.as_path()));
    assert_eq!(explicit_cfg.out_dir, explicit.join("bundle"));
    assert_eq!(explicit_cfg.effective_target_dir(), explicit);
    let explicit_cmd = build_cargo_build_command(&explicit_cfg);
    assert!(
        explicit_cmd
            .args
            .windows(2)
            .any(|w| w[0] == "--target-dir" && w[1] == explicit.to_string_lossy())
    );
}

#[test]
fn detected_cargo_target_dir_flows_to_main_binary_helper_binary_and_default_out_dir() {
    let td = PrivateTempDir::new("rune-bundle-td-flow").unwrap();
    write_demo_project(
        td.path(),
        Some(concat!(
            "[bundle]\n",
            "id = \"com.example.demo\"\n",
            "name = \"Demo\"\n",
            "[bundle.privileged_updater]\n",
            "bin = \"app-updater\"\n",
            "identifier = \"com.example.demo.updater\"\n",
        )),
    );

    let custom_target = td.path().join("shared-cargo-target");
    let calls = AtomicUsize::new(0);

    // 1. Custom detected Cargo target dir flows to Windows `.exe` lookup, default `out_dir`,
    //    and `cargo build --target-dir` in a single resolution step.
    let win_cfg = resolve_bundle_config_with_target_resolver(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
        |manifest, cwd| {
            calls.fetch_add(1, Ordering::Relaxed);
            assert!(manifest.is_some());
            assert_eq!(cwd, td.path());
            Some(custom_target.clone())
        },
    )
    .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(win_cfg.target_dir.as_deref(), Some(custom_target.as_path()));
    assert_eq!(win_cfg.effective_target_dir(), custom_target);
    assert_eq!(win_cfg.out_dir, custom_target.join("bundle"));
    assert_eq!(
        planned_built_binary_path(&win_cfg),
        custom_target
            .join("x86_64-pc-windows-msvc")
            .join("release")
            .join("demo.exe")
    );

    // 2. Sibling macOS `[bundle.privileged_updater]` helper binary lookup and cargo build
    //    command both use the same detected custom target dir without re-querying Cargo.
    let mac_cfg = resolve_bundle_config_with_target_resolver(
        &BundleArgs {
            target: Some("aarch64-apple-darwin".to_string()),
            debug: true,
            allow_unsigned_privileged_updater: true,
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
        |_, _| Some(custom_target.clone()),
    )
    .unwrap();
    let helper = mac_cfg.privileged_updater.as_ref().unwrap();
    assert_eq!(
        planned_built_binary_path(&mac_cfg),
        custom_target
            .join("aarch64-apple-darwin")
            .join("debug")
            .join("demo")
    );
    assert_eq!(
        planned_helper_binary_path(&mac_cfg, helper),
        custom_target
            .join("aarch64-apple-darwin")
            .join("debug")
            .join("app-updater")
    );
    let helper_cmd = build_helper_cargo_build_command(&mac_cfg, helper);
    assert!(
        helper_cmd
            .args
            .windows(2)
            .any(|w| w[0] == "--target-dir" && w[1] == custom_target.to_string_lossy())
    );

    // 3. When Cargo resolves to the default `<workspace_root>/target`, `target_dir` stays `None`
    //    (no redundant `--target-dir` flag) while both main and helper lookups still resolve
    //    cleanly to `<workspace_root>/target/...`.
    let default_target = win_cfg.workspace_root.join("target");
    let unconfigured_cfg = resolve_bundle_config_with_target_resolver(
        &BundleArgs {
            target: Some("aarch64-apple-darwin".to_string()),
            allow_unsigned_privileged_updater: true,
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
        |_, _| Some(default_target.clone()),
    )
    .unwrap();
    assert_eq!(unconfigured_cfg.target_dir, None);
    assert_eq!(unconfigured_cfg.effective_target_dir(), default_target);
    assert_eq!(unconfigured_cfg.out_dir, default_target.join("bundle"));
    assert!(
        !build_cargo_build_command(&unconfigured_cfg)
            .args
            .iter()
            .any(|a| a == "--target-dir")
    );
    assert_eq!(
        planned_helper_binary_path(
            &unconfigured_cfg,
            unconfigured_cfg.privileged_updater.as_ref().unwrap()
        ),
        default_target
            .join("aarch64-apple-darwin")
            .join("release")
            .join("app-updater")
    );

    // 4. Explicit `--target-dir` and `--bin-path` + `--out-dir` never invoke Cargo target detection.
    let skipped_calls = AtomicUsize::new(0);
    let cli_target = td.path().join("cli-target");
    let cli_cfg = resolve_bundle_config_with_target_resolver(
        &BundleArgs {
            target_dir: Some(cli_target.clone()),
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
        |_, _| {
            skipped_calls.fetch_add(1, Ordering::Relaxed);
            Some(custom_target.clone())
        },
    )
    .unwrap();
    assert_eq!(cli_cfg.effective_target_dir(), cli_target);
    assert_eq!(skipped_calls.load(Ordering::Relaxed), 0);

    let prebuilt = td.path().join("prebuilt");
    let explicit_out = td.path().join("dist");
    let prebuilt_cfg = resolve_bundle_config_with_target_resolver(
        &BundleArgs {
            bin_path: Some(prebuilt),
            out_dir: Some(explicit_out.clone()),
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
        |_, _| {
            skipped_calls.fetch_add(1, Ordering::Relaxed);
            Some(custom_target.clone())
        },
    )
    .unwrap();
    assert_eq!(prebuilt_cfg.out_dir, explicit_out);
    assert_eq!(skipped_calls.load(Ordering::Relaxed), 0);
}
