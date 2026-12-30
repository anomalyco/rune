//! Deterministic tests for `rune bundle` Cargo target-directory resolution.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use crate::bundle::BundleArgs;
use crate::bundle::config::{BundleEnv, resolve_bundle_config_with_env};
use crate::bundle::pipeline::build_cargo_build_command;
use crate::bundle::workspace::{
    default_bundle_out_dir, parse_cargo_target_dir, resolve_cargo_target_dir,
    resolve_cargo_target_dir_with,
};
use crate::cargo_program;
use crate::config::strip_windows_verbatim;
use crate::fs_safe::PrivateTempDir;

const CLEAR_TARGET_ENV: &[&str] = &["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"];

fn canonical_dir(path: &Path) -> PathBuf {
    strip_windows_verbatim(fs::canonicalize(path).expect("canonicalize temp dir"))
}

fn toml_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn write_minimal_crate(dir: &Path, name: &str) -> PathBuf {
    fs::create_dir_all(dir.join("src")).expect("create src dir");
    let manifest = dir.join("Cargo.toml");
    fs::write(
        &manifest,
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    )
    .expect("write Cargo.toml");
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    manifest
}

#[test]
fn parse_cargo_target_dir_handles_valid_and_invalid_payloads() {
    assert_eq!(
        parse_cargo_target_dir(br#"{"target_directory":"/work/custom-target","packages":[]}"#),
        Some(PathBuf::from("/work/custom-target"))
    );
    assert_eq!(parse_cargo_target_dir(br#"{"target_directory":""}"#), None);
    assert_eq!(parse_cargo_target_dir(br#"{"target_directory":42}"#), None);
    assert_eq!(parse_cargo_target_dir(br#"{}"#), None);
    assert_eq!(parse_cargo_target_dir(b"not json"), None);
}

#[test]
fn explicit_target_dir_wins_without_requiring_manifest() {
    let td = PrivateTempDir::new("rune-bundle-target-explicit").expect("temp dir");
    let root = canonical_dir(td.path());
    let explicit = root.join("explicit-target");
    let missing_manifest = root.join("missing/Cargo.toml");

    assert_eq!(
        resolve_cargo_target_dir(Some(&explicit), Some(&missing_manifest), &root, Some(&root)),
        explicit
    );
    assert_eq!(
        default_bundle_out_dir(Some(&explicit), Some(&missing_manifest), &root, &root, true),
        explicit.join("bundle")
    );
    assert_eq!(
        default_bundle_out_dir(None, Some(&missing_manifest), &root, &root, false),
        root.join("target").join("bundle")
    );
}

#[test]
fn cargo_metadata_honors_cargo_home_and_project_config_toml() {
    let td = PrivateTempDir::new("rune-bundle-target-cfg").expect("temp dir");
    let root = canonical_dir(td.path());
    let cargo_home = root.join("cargo-home");
    let home_target = root.join("home-target");
    fs::create_dir_all(&cargo_home).expect("create cargo home");
    fs::write(
        cargo_home.join("config.toml"),
        format!("[build]\ntarget-dir = \"{}\"\n", toml_path(&home_target)),
    )
    .expect("write cargo home config");

    let proj = root.join("proj");
    let manifest = write_minimal_crate(&proj, "demo");
    let cargo = cargo_program();
    let env_set = [("CARGO_HOME", cargo_home.as_os_str())];

    // `$CARGO_HOME/config.toml` applies when no closer `.cargo/config.toml` sets `target-dir`.
    assert_eq!(
        resolve_cargo_target_dir_with(
            &cargo,
            Some(&manifest),
            &proj,
            Some(&proj),
            CLEAR_TARGET_ENV,
            &env_set,
        ),
        home_target
    );

    // Project `.cargo/config.toml` relative `build.target-dir` overrides `$CARGO_HOME`.
    fs::create_dir_all(proj.join(".cargo")).expect("create .cargo dir");
    fs::write(
        proj.join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"custom-target\"\n",
    )
    .expect("write project config");
    assert_eq!(
        resolve_cargo_target_dir_with(
            &cargo,
            Some(&manifest),
            &proj,
            Some(&proj),
            CLEAR_TARGET_ENV,
            &env_set,
        ),
        proj.join("custom-target")
    );
}

#[test]
fn cargo_metadata_honors_ancestor_config_for_workspace_member() {
    let td = PrivateTempDir::new("rune-bundle-target-ws").expect("temp dir");
    let root = canonical_dir(td.path());
    let cargo_home = root.join("cargo-home");
    fs::create_dir_all(&cargo_home).expect("create cargo home");

    let ws = root.join("ws");
    fs::create_dir_all(ws.join(".cargo")).expect("create ws .cargo");
    fs::write(
        ws.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    )
    .expect("write ws Cargo.toml");
    fs::write(
        ws.join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"ws-target\"\n",
    )
    .expect("write ws config");
    let app = ws.join("app");
    let manifest = write_minimal_crate(&app, "ws-app");

    let cargo = cargo_program();
    let env_set = [("CARGO_HOME", cargo_home.as_os_str())];
    assert_eq!(
        resolve_cargo_target_dir_with(
            &cargo,
            Some(&manifest),
            &ws,
            Some(&app),
            CLEAR_TARGET_ENV,
            &env_set,
        ),
        ws.join("ws-target")
    );
}

#[test]
fn cargo_metadata_env_overrides_config_with_cargo_precedence() {
    let td = PrivateTempDir::new("rune-bundle-target-env").expect("temp dir");
    let root = canonical_dir(td.path());
    let cargo_home = root.join("cargo-home");
    fs::create_dir_all(&cargo_home).expect("create cargo home");

    let proj = root.join("proj");
    let manifest = write_minimal_crate(&proj, "demo");
    fs::create_dir_all(proj.join(".cargo")).expect("create .cargo dir");
    fs::write(
        proj.join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"cfg-target\"\n",
    )
    .expect("write project config");

    let cargo = cargo_program();
    let build_env_dir = root.join("build-env-target");
    let env_dir = root.join("env-target");

    assert_eq!(
        resolve_cargo_target_dir_with(
            &cargo,
            Some(&manifest),
            &proj,
            Some(&proj),
            CLEAR_TARGET_ENV,
            &[
                ("CARGO_HOME", cargo_home.as_os_str()),
                ("CARGO_BUILD_TARGET_DIR", build_env_dir.as_os_str()),
            ],
        ),
        build_env_dir
    );

    assert_eq!(
        resolve_cargo_target_dir_with(
            &cargo,
            Some(&manifest),
            &proj,
            Some(&proj),
            CLEAR_TARGET_ENV,
            &[
                ("CARGO_HOME", cargo_home.as_os_str()),
                ("CARGO_BUILD_TARGET_DIR", build_env_dir.as_os_str()),
                ("CARGO_TARGET_DIR", env_dir.as_os_str()),
            ],
        ),
        env_dir
    );

    assert_eq!(
        resolve_cargo_target_dir_with(
            &cargo,
            Some(&manifest),
            &proj,
            Some(&proj),
            CLEAR_TARGET_ENV,
            &[
                ("CARGO_HOME", cargo_home.as_os_str()),
                ("CARGO_TARGET_DIR", OsStr::new("rel-target")),
            ],
        ),
        proj.join("rel-target")
    );
}

#[test]
fn fallback_uses_env_then_workspace_target_when_cargo_unavailable() {
    let td = PrivateTempDir::new("rune-bundle-target-fallback").expect("temp dir");
    let root = canonical_dir(td.path());
    let ws = root.join("ws");
    let cwd = ws.join("sub");
    fs::create_dir_all(&cwd).expect("create sub dir");
    let missing_cargo = root.join("no-such-cargo");
    let missing_manifest = ws.join("Cargo.toml");

    assert_eq!(
        resolve_cargo_target_dir_with(
            missing_cargo.as_os_str(),
            Some(&missing_manifest),
            &ws,
            Some(&cwd),
            CLEAR_TARGET_ENV,
            &[],
        ),
        ws.join("target")
    );

    let build_env = root.join("fallback-build");
    assert_eq!(
        resolve_cargo_target_dir_with(
            missing_cargo.as_os_str(),
            Some(&missing_manifest),
            &ws,
            Some(&cwd),
            CLEAR_TARGET_ENV,
            &[("CARGO_BUILD_TARGET_DIR", build_env.as_os_str())],
        ),
        build_env
    );

    assert_eq!(
        resolve_cargo_target_dir_with(
            missing_cargo.as_os_str(),
            None,
            &ws,
            Some(&cwd),
            CLEAR_TARGET_ENV,
            &[
                ("CARGO_BUILD_TARGET_DIR", build_env.as_os_str()),
                ("CARGO_TARGET_DIR", OsStr::new("rel-fallback")),
            ],
        ),
        cwd.join("rel-fallback")
    );
}

#[test]
fn build_command_only_passes_target_dir_when_explicitly_set() {
    let td = PrivateTempDir::new("rune-bundle-target-cmd").expect("temp dir");
    let root = canonical_dir(td.path());
    write_minimal_crate(&root, "demo");

    let default_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-unknown-linux-gnu".to_string()),
            ..BundleArgs::default()
        },
        &root,
        &BundleEnv::default(),
    )
    .expect("resolve default config");
    let default_cmd = build_cargo_build_command(&default_cfg);
    assert!(!default_cmd.args.iter().any(|a| a == "--target-dir"));
    assert_eq!(default_cfg.out_dir, root.join("target").join("bundle"));

    let explicit_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-unknown-linux-gnu".to_string()),
            target_dir: Some(PathBuf::from("custom")),
            ..BundleArgs::default()
        },
        &root,
        &BundleEnv::default(),
    )
    .expect("resolve explicit config");
    let explicit_cmd = build_cargo_build_command(&explicit_cfg);
    let expected = root.join("custom");
    assert!(
        explicit_cmd
            .args
            .windows(2)
            .any(|w| w[0] == "--target-dir" && Path::new(&w[1]) == expected)
    );
    assert_eq!(explicit_cfg.out_dir, expected.join("bundle"));
}
