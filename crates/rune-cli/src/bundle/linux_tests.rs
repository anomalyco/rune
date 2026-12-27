//! Cross-OS unit tests for Linux `appimagetool` path override, `--runtime-file`,
//! `APPIMAGETOOL_ARGS`, and `.bundle.json` `appimage_runtime` provenance (#9640).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::args::{Command, help_text, parse, parse_os_with_appimage};
use crate::bundle::archive::hash_file;
use crate::bundle::cli::parse_bundle_with_appimage;
use crate::bundle::config::{BundleEnv, resolve_bundle_config_with_env};
use crate::bundle::linux::{
    AppImageEnv, AppImageOptions, build_appimagetool_command,
    build_appimagetool_command_with_options, resolve_appimage_options, validate_appimage_options,
};
use crate::bundle::pipeline::{execute_bundle_for_host_with_options, receipt_path};
use crate::bundle::{
    AppImageArgs, AppImageRuntimeReceipt, BundleArgs, BundleFormat, BundleTargetOs,
};
use rune_update::packaging::bundle_receipt::load_bundle_receipt;

static LINUX_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = LINUX_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-linux-appimage-test-{tag}-{}-{id}",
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

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn osvec(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

fn write_minimal_crate(dir: &Path) {
    fs::create_dir_all(dir.join("src")).expect("mkdir src");
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"1.2.3\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
}

#[cfg(unix)]
fn write_mock_appimagetool(dir: &Path, log_path: &Path) -> PathBuf {
    let script = dir.join("mock-appimagetool.sh");
    let body = format!(
        "#!/bin/sh\nset -eu\nlast=\"\"\nfor arg in \"$@\"; do\n  printf '%s\\n' \"$arg\" >> '{}'\n  last=\"$arg\"\ndone\nprintf 'FAKE-APPIMAGE' > \"$last\"\n",
        log_path.display()
    );
    fs::write(&script, body).expect("write mock appimagetool");
    crate::bundle::archive::set_executable_permissions(&script).expect("chmod mock appimagetool");
    script
}

#[cfg(windows)]
fn write_mock_appimagetool(dir: &Path, log_path: &Path) -> PathBuf {
    let script = dir.join("mock-appimagetool.cmd");
    let body = format!(
        "@echo off\r\nsetlocal\r\nset \"LAST=\"\r\n:loop\r\nif \"%~1\"==\"\" goto done\r\n>>\"{}\" echo(%~1\r\nset \"LAST=%~1\"\r\nshift\r\ngoto loop\r\n:done\r\n>\"%LAST%\" echo(FAKE-APPIMAGE\r\nexit /b 0\r\n",
        log_path.display()
    );
    fs::write(&script, body).expect("write mock appimagetool");
    script
}

#[test]
fn cli_parses_appimage_flags_and_help_documents_env() {
    let help = help_text(Some("bundle"));
    for needle in [
        "--appimagetool",
        "--appimage-runtime-file",
        "APPIMAGETOOL",
        "RUNE_APPIMAGETOOL",
        "APPIMAGE_RUNTIME_FILE",
        "APPIMAGETOOL_ARGS",
    ] {
        assert!(help.contains(needle), "help missing {needle}");
    }

    match parse_os_with_appimage(&osvec(&[
        "rune",
        "bundle",
        "--appimagetool",
        "/opt/tools/appimagetool",
        "--appimage-runtime-file",
        "runtime-x86_64",
    ]))
    .expect("parse separated flags")
    {
        (Command::Bundle(_), ai) => {
            assert_eq!(
                ai,
                AppImageArgs {
                    appimagetool: Some(PathBuf::from("/opt/tools/appimagetool")),
                    appimage_runtime_file: Some(PathBuf::from("runtime-x86_64")),
                }
            );
        }
        other => panic!("expected Command::Bundle, got {other:?}"),
    }

    match parse_bundle_with_appimage(&svec(&[
        "--appimagetool=/opt/at",
        "--appimage-runtime-file=/opt/rt",
    ]))
    .expect("parse inline flags")
    {
        (Command::Bundle(_), ai) => {
            assert_eq!(ai.appimagetool, Some(PathBuf::from("/opt/at")));
            assert_eq!(ai.appimage_runtime_file, Some(PathBuf::from("/opt/rt")));
        }
        other => panic!("expected Command::Bundle, got {other:?}"),
    }

    assert!(matches!(
        parse(&svec(&[
            "rune",
            "bundle",
            "--appimagetool=/opt/at",
            "--appimage-runtime-file=/opt/rt",
        ]))
        .expect("parse compat"),
        Command::Bundle(_)
    ));
    assert!(parse(&svec(&["rune", "bundle", "--appimagetool", ""])).is_err());
    assert!(parse(&svec(&["rune", "bundle", "--appimage-runtime-file", "   "])).is_err());
}

#[test]
fn appimage_config_precedence_and_path_resolution() {
    let td = TempDir::new("precedence");
    write_minimal_crate(td.path());
    fs::write(
        td.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"1.2.3\"\nedition = \"2024\"\n\
         [package.metadata.rune.bundle]\nappimage_runtime_file = \"cargo-rt\"\n",
    )
    .expect("write Cargo.toml");

    let base_args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        formats: vec![BundleFormat::AppImage],
        ..BundleArgs::default()
    };
    let cfg = resolve_bundle_config_with_env(&base_args, td.path(), &BundleEnv::default())
        .expect("cargo metadata");
    let c0 = resolve_appimage_options(
        &cfg,
        td.path(),
        &AppImageArgs::default(),
        &AppImageEnv::default(),
    )
    .expect("cargo opts");
    assert_eq!(c0.tool, None);
    assert_eq!(c0.runtime_file, Some(cfg.crate_dir.join("cargo-rt")));

    // rune.toml overrides Cargo.toml; repo-committed TOML `appimagetool` is intentionally ignored.
    fs::write(
        td.path().join("rune.toml"),
        "[bundle]\nappimagetool = \"/evil/tool\"\nappimage_runtime_file = \"toml-rt\"\n",
    )
    .expect("write rune.toml");
    let c1 = resolve_appimage_options(
        &cfg,
        td.path(),
        &AppImageArgs::default(),
        &AppImageEnv::default(),
    )
    .expect("rune.toml opts");
    assert_eq!(c1.tool, None);
    assert_eq!(c1.runtime_file, Some(cfg.crate_dir.join("toml-rt")));

    // Env overrides rune.toml; bare tool names stay bare for PATH lookup.
    let env_bare = AppImageEnv {
        appimagetool: Some(PathBuf::from("appimagetool-x86_64.AppImage")),
        appimage_runtime_file: Some(PathBuf::from("env-rt")),
        ..AppImageEnv::default()
    };
    let c2 = resolve_appimage_options(&cfg, td.path(), &AppImageArgs::default(), &env_bare)
        .expect("env opts");
    assert_eq!(c2.tool, Some(PathBuf::from("appimagetool-x86_64.AppImage")));
    assert_eq!(c2.runtime_file, Some(td.path().join("env-rt")));

    // CLI overrides env; relative tool path containing separator resolves against cwd.
    let cli_ai = AppImageArgs {
        appimagetool: Some(PathBuf::from("tools/appimagetool")),
        appimage_runtime_file: Some(PathBuf::from("cli-rt")),
    };
    let c3 = resolve_appimage_options(&cfg, td.path(), &cli_ai, &env_bare).expect("cli opts");
    assert_eq!(c3.tool, Some(td.path().join("tools/appimagetool")));
    assert_eq!(c3.runtime_file, Some(td.path().join("cli-rt")));

    // Empty `appimage_runtime_file` in TOML is rejected rather than silently resolving to cwd.
    fs::write(
        td.path().join("rune.toml"),
        "[bundle]\nappimage_runtime_file = \"\"\n",
    )
    .expect("write empty rune.toml");
    assert!(
        resolve_appimage_options(
            &cfg,
            td.path(),
            &AppImageArgs::default(),
            &AppImageEnv::default(),
        )
        .is_err()
    );
}

#[test]
fn appimagetool_command_builder_and_args_validation() {
    let td = TempDir::new("cmd");
    write_minimal_crate(td.path());

    let def = build_appimagetool_command(Path::new("Demo.AppDir"), Path::new("Demo.AppImage"));
    assert_eq!(def.program, "appimagetool");
    assert_eq!(def.args, vec!["Demo.AppDir", "Demo.AppImage"]);

    let tool_path = td.path().join("opt/appimagetool-x86_64.AppImage");
    let rt_path = td.path().join("opt/runtime-x86_64");
    let env = AppImageEnv {
        appimagetool: Some(tool_path.clone()),
        appimage_runtime_file: Some(rt_path.clone()),
        appimagetool_args: Some(
            "--comp zstd --updateinformation \"gh-releases-zsync|acme|demo|latest|demo-*x86_64.AppImage.zsync\" --sign"
                .to_string(),
        ),
    };
    let args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        formats: vec![BundleFormat::AppImage],
        ..BundleArgs::default()
    };
    let cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("resolve");
    let opts =
        resolve_appimage_options(&cfg, td.path(), &AppImageArgs::default(), &env).expect("opts");
    assert_eq!(
        opts,
        AppImageOptions {
            tool: Some(tool_path.clone()),
            runtime_file: Some(rt_path.clone()),
            extra_args: vec![
                "--comp".to_string(),
                "zstd".to_string(),
                "--updateinformation".to_string(),
                "gh-releases-zsync|acme|demo|latest|demo-*x86_64.AppImage.zsync".to_string(),
                "--sign".to_string(),
            ],
        }
    );
    let spec = build_appimagetool_command_with_options(
        Path::new("Demo.AppDir"),
        Path::new("Demo.AppImage"),
        &opts,
    );
    let tool_str = tool_path.to_string_lossy().into_owned();
    let rt_str = rt_path.to_string_lossy().into_owned();
    assert_eq!(spec.program, tool_str);
    assert_eq!(
        spec.args,
        vec![
            "--runtime-file".to_string(),
            rt_str,
            "--comp".to_string(),
            "zstd".to_string(),
            "--updateinformation".to_string(),
            "gh-releases-zsync|acme|demo|latest|demo-*x86_64.AppImage.zsync".to_string(),
            "--sign".to_string(),
            "Demo.AppDir".to_string(),
            "Demo.AppImage".to_string(),
        ]
    );

    // Whitespace-only APPIMAGETOOL_ARGS produces empty extra_args.
    let ws_env = AppImageEnv {
        appimagetool_args: Some("   \t  ".to_string()),
        ..AppImageEnv::default()
    };
    assert!(
        resolve_appimage_options(&cfg, td.path(), &AppImageArgs::default(), &ws_env)
            .expect("ws opts")
            .extra_args
            .is_empty()
    );

    // Unterminated quote is rejected for AppImage resolution.
    let bad_quote_env = AppImageEnv {
        appimagetool_args: Some("--comp \"zstd".to_string()),
        ..AppImageEnv::default()
    };
    let err = resolve_appimage_options(&cfg, td.path(), &AppImageArgs::default(), &bad_quote_env)
        .unwrap_err();
    assert!(
        err.message.contains("APPIMAGETOOL_ARGS"),
        "got: {}",
        err.message
    );

    // Invalid AppImage extra_args fail on AppImage dry-run, but are ignored for deb-only builds.
    let smuggled = AppImageOptions {
        extra_args: vec!["--runtime-file".to_string(), "/other/rt".to_string()],
        ..AppImageOptions::default()
    };
    let dry_ai = BundleArgs {
        dry_run: true,
        ..args.clone()
    };
    let dry_ai_cfg = resolve_bundle_config_with_env(&dry_ai, td.path(), &BundleEnv::default())
        .expect("dry ai cfg");
    assert!(
        execute_bundle_for_host_with_options(&dry_ai_cfg, BundleTargetOs::MacOs, &smuggled)
            .is_err()
    );

    let dry_deb = BundleArgs {
        formats: vec![BundleFormat::Deb],
        ..dry_ai
    };
    let deb_cfg = resolve_bundle_config_with_env(&dry_deb, td.path(), &BundleEnv::default())
        .expect("deb cfg");
    let deb_out = execute_bundle_for_host_with_options(&deb_cfg, BundleTargetOs::MacOs, &smuggled)
        .expect("deb dry-run");
    assert!(deb_out.appimage_runtime.is_none());
    assert!(
        !deb_out
            .to_json_pretty()
            .unwrap()
            .contains("appimage_runtime")
    );
}

#[test]
fn appimagetool_args_unconditionally_rejects_runtime_file() {
    let td = TempDir::new("reject-rt");
    write_minimal_crate(td.path());
    let args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        formats: vec![BundleFormat::AppImage],
        ..BundleArgs::default()
    };
    let cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("resolve");

    for raw in [
        "--runtime-file foo",
        "--runtime-file=foo",
        "--comp zstd --runtime-file /other/rt",
        "--comp zstd --runtime-file=/other/rt",
    ] {
        for configured in [None, Some(PathBuf::from("/opt/rt"))] {
            let env = AppImageEnv {
                appimage_runtime_file: configured,
                appimagetool_args: Some(raw.to_string()),
                ..AppImageEnv::default()
            };
            let err = resolve_appimage_options(&cfg, td.path(), &AppImageArgs::default(), &env)
                .unwrap_err();
            for needle in [
                "--runtime-file",
                "--appimage-runtime-file",
                "APPIMAGE_RUNTIME_FILE",
                "rune.toml",
            ] {
                assert!(
                    err.message.contains(needle),
                    "expected {needle:?} in error for {raw:?}, got: {}",
                    err.message
                );
            }
        }
    }

    // Direct `validate_appimage_options` also rejects both forms when constructed directly.
    for extra in [
        vec!["--runtime-file".to_string(), "foo".to_string()],
        vec!["--runtime-file=foo".to_string()],
    ] {
        let opts = AppImageOptions {
            extra_args: extra,
            ..AppImageOptions::default()
        };
        assert!(validate_appimage_options(&opts).is_err());
    }
}

#[test]
fn appimage_mock_tool_records_runtime_hashes_and_ingests_in_rune_update() {
    let td = TempDir::new("e2e");
    write_minimal_crate(td.path());
    let fake_bin = td.path().join("demo");
    fs::write(&fake_bin, b"#!/bin/sh\necho hi\n").expect("write fake bin");
    let log_path = td.path().join("argv.log");
    let mock_tool = write_mock_appimagetool(td.path(), &log_path);
    let runtime_path = td.path().join("runtime-x86_64");
    fs::write(&runtime_path, b"APPIMAGE-TYPE2-RUNTIME-V1").expect("write runtime");
    let (want_bytes, want_sha256, want_blake3) = hash_file(&runtime_path).expect("hash runtime");
    let out_dir = td.path().join("out");

    let env = AppImageEnv {
        appimagetool: Some(mock_tool.clone()),
        appimage_runtime_file: Some(runtime_path.clone()),
        appimagetool_args: Some("--comp zstd --no-appstream".to_string()),
    };
    let args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        bin_path: Some(fake_bin),
        out_dir: Some(out_dir.clone()),
        formats: vec![BundleFormat::AppImage],
        ..BundleArgs::default()
    };
    let cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("resolve");
    let opts =
        resolve_appimage_options(&cfg, td.path(), &AppImageArgs::default(), &env).expect("opts");

    // Non-Linux host still fails with the Linux-host diagnostic.
    let host_err =
        execute_bundle_for_host_with_options(&cfg, BundleTargetOs::MacOs, &opts).unwrap_err();
    assert!(
        host_err.message.contains("Linux host"),
        "got: {}",
        host_err.message
    );

    // Simulated Linux host executes mock appimagetool and records runtime provenance.
    let outcome = execute_bundle_for_host_with_options(&cfg, BundleTargetOs::Linux, &opts)
        .expect("bundle appimage");
    assert_eq!(
        outcome.appimage_runtime,
        Some(AppImageRuntimeReceipt {
            path: runtime_path.clone(),
            bytes: want_bytes,
            sha256: Some(want_sha256.clone()),
            blake3: Some(want_blake3.clone()),
        })
    );

    let logged: Vec<String> = fs::read_to_string(&log_path)
        .expect("read argv log")
        .lines()
        .map(str::to_string)
        .collect();
    let expected_appdir = out_dir.join("demo-linux-x86_64.AppDir");
    let expected_out = out_dir.join("demo-linux-x86_64.AppImage");
    assert_eq!(
        logged,
        vec![
            "--runtime-file".to_string(),
            runtime_path.to_string_lossy().into_owned(),
            "--comp".to_string(),
            "zstd".to_string(),
            "--no-appstream".to_string(),
            expected_appdir.to_string_lossy().into_owned(),
            expected_out.to_string_lossy().into_owned(),
        ]
    );
    assert!(expected_out.is_file());

    // Emitted `.bundle.json` carries `appimage_runtime` and stays readable by `rune-update`.
    let rpath = receipt_path(&cfg);
    let raw_json = fs::read_to_string(&rpath).expect("read receipt");
    assert!(raw_json.contains("\"appimage_runtime\""));
    assert!(raw_json.contains(&want_sha256));
    assert!(raw_json.contains(&want_blake3));
    let ingested = load_bundle_receipt(&rpath, Some("https://releases.acme.test/stable"))
        .expect("rune-update must ingest emitted bundle.json");
    assert_eq!(ingested.targets.len(), 1);
    assert_eq!(ingested.targets[0].target_key, "linux-x64-appimage");

    // Missing runtime file fails on real execution, while dry-run records path with None hashes.
    let missing = td.path().join("does-not-exist-runtime");
    let miss_env = AppImageEnv {
        appimagetool: Some(mock_tool),
        appimage_runtime_file: Some(missing.clone()),
        ..AppImageEnv::default()
    };
    let miss_opts = resolve_appimage_options(&cfg, td.path(), &AppImageArgs::default(), &miss_env)
        .expect("miss opts");
    let miss_err =
        execute_bundle_for_host_with_options(&cfg, BundleTargetOs::Linux, &miss_opts).unwrap_err();
    assert!(
        miss_err.message.contains("AppImage runtime file not found"),
        "got: {}",
        miss_err.message
    );

    let dry_args = BundleArgs {
        dry_run: true,
        ..args
    };
    let dry_cfg = resolve_bundle_config_with_env(&dry_args, td.path(), &BundleEnv::default())
        .expect("dry cfg");
    let dry_outcome =
        execute_bundle_for_host_with_options(&dry_cfg, BundleTargetOs::Linux, &miss_opts)
            .expect("dry-run");
    assert_eq!(
        dry_outcome.appimage_runtime,
        Some(AppImageRuntimeReceipt {
            path: missing,
            bytes: 0,
            sha256: None,
            blake3: None,
        })
    );
}
