use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::args::Command;
use crate::bundle::cli::parse_bundle_with_extras;
use crate::bundle::config::{BundleEnv, resolve_bundle_config_with_env};
use crate::bundle::macos::{MacSignMode, assemble_app_bundle_for_host, resolve_sign_mode};
use crate::bundle::nested_sign::{NestedSignConfig, plan_macos_codesign_commands_with_identifiers};
use crate::bundle::pipeline::execute_bundle_for_host;
use crate::bundle::privileged_updater::{
    build_helper_cargo_build_command, codesign_identifiers, validate_signing_gate,
};
use crate::bundle::{BundleArgs, BundleFormat, BundleTargetOs};
use crate::fs_safe::PrivateTempDir;

const MACHO_64_LE: &[u8] = &[0xCF, 0xFA, 0xED, 0xFE, 0, 0, 0, 0];

fn write_project(dir: &Path, rune_toml: &str) -> (PathBuf, PathBuf) {
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(dir.join("rune.toml"), rune_toml).unwrap();
    let bins = dir.join("bins");
    fs::create_dir_all(&bins).unwrap();
    let main_bin = bins.join("demo");
    let helper_bin = bins.join("app-updater");
    fs::write(&main_bin, MACHO_64_LE).unwrap();
    fs::write(&helper_bin, MACHO_64_LE).unwrap();
    (main_bin, helper_bin)
}

#[test]
fn absent_table_leaves_bundle_layout_unchanged() {
    let td = PrivateTempDir::new("rune-priv-absent").unwrap();
    let (main_bin, _) = write_project(
        td.path(),
        "[bundle]\nid = \"com.example.demo\"\nname = \"Demo\"\n",
    );
    let cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("aarch64-apple-darwin".into()),
            bin_path: Some(main_bin.clone()),
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    assert!(cfg.privileged_updater.is_none());
    let app = assemble_app_bundle_for_host(&cfg, &main_bin, BundleTargetOs::Linux).unwrap();
    assert!(!app.join("Contents/Library").exists());
    assert!(!app.join("Contents/MacOS/app-updater").exists());
    assert!(codesign_identifiers(&cfg).is_empty());
}

#[test]
fn validation_rejects_traversal_injection_collisions_and_unknown_keys() {
    let cases = [
        ("empty table", "[bundle.privileged_updater]\n"),
        (
            "missing identifier",
            "[bundle.privileged_updater]\nbin = \"app-updater\"\n",
        ),
        (
            "unknown key",
            "[bundle.privileged_updater]\nbin = \"app-updater\"\nidentifier = \"com.example.updater\"\nextra = true\n",
        ),
        (
            "bin traversal",
            "[bundle.privileged_updater]\nbin = \"../evil\"\nidentifier = \"com.example.updater\"\n",
        ),
        (
            "bin leading dash",
            "[bundle.privileged_updater]\nbin = \"--release\"\nidentifier = \"com.example.updater\"\n",
        ),
        (
            "identifier xml injection",
            "[bundle.privileged_updater]\nbin = \"app-updater\"\nidentifier = \"com.example.<evil>\"\n",
        ),
        (
            "identifier quote injection",
            "[bundle.privileged_updater]\nbin = \"app-updater\"\nidentifier = \"com.example.\\\"evil\"\n",
        ),
        (
            "identifier dotdot",
            "[bundle.privileged_updater]\nbin = \"app-updater\"\nidentifier = \"com..example.updater\"\n",
        ),
        (
            "identifier single segment",
            "[bundle.privileged_updater]\nbin = \"app-updater\"\nidentifier = \"updater\"\n",
        ),
        (
            "identifier matches app id",
            "[bundle.privileged_updater]\nbin = \"app-updater\"\nidentifier = \"com.example.demo\"\n",
        ),
        (
            "bundle_program outside allowed dirs",
            "[bundle.privileged_updater]\nbin = \"app-updater\"\nidentifier = \"com.example.updater\"\nbundle_program = \"Contents/Resources/app-updater\"\n",
        ),
        (
            "bundle_program traversal",
            "[bundle.privileged_updater]\nbin = \"app-updater\"\nidentifier = \"com.example.updater\"\nbundle_program = \"Contents/MacOS/../app-updater\"\n",
        ),
        (
            "bundle_program collides with main bin",
            "[bundle.privileged_updater]\nbin = \"demo\"\nidentifier = \"com.example.updater\"\n",
        ),
        (
            "package leading dash",
            "[bundle.privileged_updater]\nbin = \"app-updater\"\npackage = \"-Zevil\"\nidentifier = \"com.example.updater\"\n",
        ),
    ];

    for (label, section) in cases {
        let td = PrivateTempDir::new("rune-priv-bad").unwrap();
        let toml = format!("[bundle]\nid = \"com.example.demo\"\nname = \"Demo\"\n{section}");
        let (main_bin, _) = write_project(td.path(), &toml);
        let res = resolve_bundle_config_with_env(
            &BundleArgs {
                target: Some("aarch64-apple-darwin".into()),
                bin_path: Some(main_bin),
                ..BundleArgs::default()
            },
            td.path(),
            &BundleEnv::default(),
        );
        assert!(res.is_err(), "expected error for {label}, got {res:?}");
    }

    // `--privileged-updater-bin-path` without the TOML table fails closed.
    let td = PrivateTempDir::new("rune-priv-orphan-flag").unwrap();
    let (main_bin, helper_bin) = write_project(td.path(), "[bundle]\nid = \"com.example.demo\"\n");
    let err = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("aarch64-apple-darwin".into()),
            bin_path: Some(main_bin),
            privileged_updater_bin_path: Some(helper_bin),
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("privileged_updater"), "{err}");
}

#[test]
fn signing_gate_fails_closed_without_developer_id_and_notarize_unless_overridden() {
    let td = PrivateTempDir::new("rune-priv-gate").unwrap();
    let (main_bin, _) = write_project(
        td.path(),
        "[bundle]\nid = \"com.example.demo\"\n[bundle.privileged_updater]\nbin = \"app-updater\"\nidentifier = \"com.example.demo.updater\"\n",
    );
    let resolve = |id: Option<&str>, notarize: bool, allow_unsigned: bool| {
        resolve_bundle_config_with_env(
            &BundleArgs {
                target: Some("aarch64-apple-darwin".into()),
                bin_path: Some(main_bin.clone()),
                sign_identity: id.map(str::to_string),
                notarize,
                allow_unsigned_privileged_updater: allow_unsigned,
                dry_run: true,
                ..BundleArgs::default()
            },
            td.path(),
            &BundleEnv {
                apple_notary_profile: Some("notary-prof".into()),
                ..BundleEnv::default()
            },
        )
        .unwrap()
    };

    // Unsigned / ad-hoc / Apple Development / missing --notarize all fail closed.
    for (id, notarize) in [
        (None, false),
        (Some("-"), false),
        (Some("Apple Development: Dev (ABCDE12345)"), true),
        (Some("Developer ID Installer: Acme (ABCDE12345)"), true),
        (Some("Developer ID Application: Acme (ABCDE12345)"), false),
    ] {
        let cfg = resolve(id, notarize, false);
        let mode = resolve_sign_mode(&cfg, BundleTargetOs::MacOs).unwrap();
        let err = validate_signing_gate(&cfg, mode.as_ref()).unwrap_err();
        assert!(
            err.to_string().contains("--allow-unsigned-privileged-updater"),
            "({id:?}, {notarize}): {err}"
        );
        assert!(execute_bundle_for_host(&cfg, BundleTargetOs::MacOs).is_err());
    }

    // Developer ID Application + --notarize passes dry-run.
    let ok_cfg = resolve(Some("Developer ID Application: Acme (ABCDE12345)"), true, false);
    let receipt = execute_bundle_for_host(&ok_cfg, BundleTargetOs::MacOs).unwrap();
    assert!(receipt.signed && receipt.notarized);

    // Explicit local-test override passes without Developer ID or --notarize.
    let dev_cfg = resolve(None, false, true);
    let mode = resolve_sign_mode(&dev_cfg, BundleTargetOs::MacOs).unwrap();
    assert!(validate_signing_gate(&dev_cfg, mode.as_ref()).is_ok());

    // Non-macOS targets are unaffected by the macOS signing gate.
    let win_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".into()),
            bin_path: Some(main_bin),
            dry_run: true,
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    assert!(execute_bundle_for_host(&win_cfg, BundleTargetOs::Linux).is_ok());
}

#[test]
fn stages_helper_and_plist_and_plans_inside_out_signing_with_identifier_and_preserve() {
    let td = PrivateTempDir::new("rune-priv-stage").unwrap();
    let (main_bin, helper_bin) = write_project(
        td.path(),
        concat!(
            "[bundle]\n",
            "id = \"com.example.demo\"\n",
            "name = \"Demo\"\n",
            "[bundle.privileged_updater]\n",
            "bin = \"app-updater\"\n",
            "package = \"demo-updater\"\n",
            "identifier = \"com.example.demo.updater\"\n",
            "bundle_program = \"Contents/Library/LaunchServices/app-updater\"\n",
        ),
    );
    let cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("aarch64-apple-darwin".into()),
            bin_path: Some(main_bin),
            privileged_updater_bin_path: Some(helper_bin),
            formats: vec![BundleFormat::App, BundleFormat::AppZip],
            features: vec!["ui-extra".into()],
            allow_unsigned_privileged_updater: true,
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();

    // Separate helper package does not inherit the main app's --features.
    let helper = cfg.privileged_updater.as_ref().unwrap();
    let build_cmd = build_helper_cargo_build_command(&cfg, helper);
    assert!(build_cmd.args.windows(2).any(|w| w == ["-p", "demo-updater"]));
    assert!(build_cmd.args.windows(2).any(|w| w == ["--bin", "app-updater"]));
    assert!(!build_cmd.args.iter().any(|a| a == "--features"));

    // Cross-host (Linux) execution skips invoking macOS `codesign` while assembling .app + .app.zip.
    let receipt = execute_bundle_for_host(&cfg, BundleTargetOs::Linux).unwrap();
    assert_eq!(receipt.artifacts.len(), 2);

    let app = cfg.out_dir.join("Demo.app");
    let staged_helper = app.join("Contents/Library/LaunchServices/app-updater");
    let staged_plist = app.join("Contents/Library/LaunchDaemons/com.example.demo.updater.plist");
    assert_eq!(fs::read(&staged_helper).unwrap(), MACHO_64_LE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&staged_helper).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "helper must be executable: {mode:o}");
    }
    let expected_plist = rune_update::privileged::render_launch_daemon_plist(
        "com.example.demo.updater",
        "Contents/Library/LaunchServices/app-updater",
    )
    .unwrap();
    assert_eq!(fs::read_to_string(&staged_plist).unwrap(), expected_plist);

    // Inside-out signing: helper first with hardened runtime + --identifier, outer .app last.
    let ids = codesign_identifiers(&cfg);
    let mode = MacSignMode::Identity {
        identity: "Developer ID Application: Acme (ABCDE12345)".into(),
        entitlements: Some(PathBuf::from("app.entitlements")),
    };
    let cmds = plan_macos_codesign_commands_with_identifiers(
        &app,
        "demo",
        &mode,
        &NestedSignConfig::default(),
        &ids,
    )
    .unwrap();
    assert_eq!(cmds.len(), 2);
    assert!(cmds[0].args.last().unwrap().ends_with("app-updater"));
    assert!(cmds[0].args.windows(2).any(|w| w == ["--options", "runtime"]));
    assert!(cmds[0].args.iter().any(|a| a == "--timestamp"));
    assert!(
        cmds[0]
            .args
            .windows(2)
            .any(|w| w == ["--identifier", "com.example.demo.updater"])
    );
    assert!(!cmds[0].args.iter().any(|a| a == "--deep"));
    assert!(cmds[1].args.last().unwrap().ends_with("Demo.app"));
    assert!(!cmds[1].args.iter().any(|a| a == "--identifier"));
    assert!(
        cmds[1]
            .args
            .windows(2)
            .any(|w| w == ["--entitlements", "app.entitlements"])
    );

    // preserve_nested_signatures = true leaves an already-signed helper untouched.
    let preserve = NestedSignConfig {
        nested_entitlements: BTreeMap::new(),
        preserve_nested_signatures: true,
        sign_exclude: Vec::new(),
    };
    let preserved_cmds =
        plan_macos_codesign_commands_with_identifiers(&app, "demo", &mode, &preserve, &ids)
            .unwrap();
    assert_eq!(preserved_cmds.len(), 1);
    assert!(preserved_cmds[0].args.last().unwrap().ends_with("Demo.app"));
}

#[test]
fn cli_parses_privileged_updater_flags() {
    let raw: Vec<String> = [
        "--allow-unsigned-privileged-updater",
        "--privileged-updater-bin-path",
        "/tmp/app-updater",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let (cmd, _, _) = parse_bundle_with_extras(&raw).unwrap();
    let Command::Bundle(opts) = cmd else {
        panic!("expected Command::Bundle");
    };
    assert!(opts.allow_unsigned_privileged_updater);
    assert_eq!(
        opts.privileged_updater_bin_path,
        Some(PathBuf::from("/tmp/app-updater"))
    );
}

#[test]
fn defaults_bundle_program_merges_overlay_and_rejects_symlink_helper() {
    let td = PrivateTempDir::new("rune-priv-overlay").unwrap();
    let (main_bin, helper_bin) = write_project(
        td.path(),
        "[bundle.privileged_updater]\nidentifier = \"com.example.demo.updater\"\n",
    );
    fs::write(
        td.path().join("Cargo.toml"),
        concat!(
            "[package]\nname = \"demo\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
            "[package.metadata.rune.bundle]\nid = \"com.example.demo\"\nname = \"Demo\"\n",
            "[package.metadata.rune.bundle.privileged_updater]\nbin = \"app-updater\"\n",
        ),
    )
    .unwrap();
    let cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("aarch64-apple-darwin".into()),
            bin_path: Some(main_bin.clone()),
            allow_unsigned_privileged_updater: true,
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    let helper = cfg.privileged_updater.as_ref().unwrap();
    assert_eq!(helper.bundle_program, "Contents/MacOS/app-updater");
    let app = assemble_app_bundle_for_host(&cfg, &main_bin, BundleTargetOs::Linux).unwrap();
    assert!(app.join("Contents/MacOS/app-updater").is_file());
    assert!(
        app.join("Contents/Library/LaunchDaemons/com.example.demo.updater.plist")
            .is_file()
    );

    #[cfg(unix)]
    {
        let link = td.path().join("helper-link");
        std::os::unix::fs::symlink(&helper_bin, &link).unwrap();
        let sym_cfg = resolve_bundle_config_with_env(
            &BundleArgs {
                target: Some("aarch64-apple-darwin".into()),
                bin_path: Some(main_bin.clone()),
                privileged_updater_bin_path: Some(link),
                allow_unsigned_privileged_updater: true,
                ..BundleArgs::default()
            },
            td.path(),
            &BundleEnv::default(),
        )
        .unwrap();
        let err = assemble_app_bundle_for_host(&sym_cfg, &main_bin, BundleTargetOs::Linux)
            .unwrap_err();
        assert!(err.to_string().contains("non-symlink"), "{err}");
    }
    let _ = helper_bin;
}
