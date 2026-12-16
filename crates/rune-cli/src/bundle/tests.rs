//! Comprehensive unit tests for `rune bundle` CLI parsing, config precedence, secret rejection,
//! input validation, macOS/Windows/Linux manifest rendering, tool command builders, and
//! end-to-end `--bin-path` cross-platform packaging with receipt hash verification.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::android::zip::{read_zip_entries, read_zip_entry_data};
use crate::args::{Command, help_text, is_builtin_topic, parse, render_list_with_dirs};
use crate::bundle::archive::{blake3_hex, gunzip_bytes, sha256_hex};
use crate::bundle::config::{
    BundleEnv, CAMERA_USAGE_KEY, MIC_USAGE_KEY, parse_file_type_spec, parse_resource_spec,
    resolve_bundle_config_with_env, validate_bundle_id, validate_url_scheme, validate_xml_text,
};
use crate::bundle::linux::{
    DEFAULT_APPIMAGE_ICON_PNG, build_appimagetool_command, render_deb_control,
    render_desktop_entry, semver_to_debian_version, stage_appdir,
};
use crate::bundle::macos::{
    MacSignMode, NotaryAuth, assemble_app_bundle_for_host, build_actool_command,
    build_codesign_command, build_ditto_zip_command, build_hdiutil_command,
    build_notarytool_command, build_stapler_command, icon_composer_stem, render_info_plist,
    resolve_notary_auth, resolve_sign_mode,
};
use crate::bundle::pipeline::{execute_bundle_for_host, receipt_path};
use crate::bundle::windows::{
    DEFAULT_MSIX_ICON_PNG, WindowsSignMethod, assemble_win_dir, build_makeappx_command,
    build_signtool_command, render_appx_manifest, resolve_msix_version,
    resolve_windows_sign_method, semver_to_msix_version, stage_msix_dir,
};
use crate::bundle::{BundleArgs, BundleFormat, BundleTargetOs};
use crate::external::is_builtin_command;

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-bundle-test-{tag}-{}-{id}",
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

fn write_test_project(dir: &Path, cargo_toml: &str, rune_toml: Option<&str>) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(dir.join("Cargo.toml"), cargo_toml).unwrap();
    if let Some(rt) = rune_toml {
        fs::write(dir.join("rune.toml"), rt).unwrap();
    }
}

#[test]
fn cli_parses_bundle_flags_and_wires_help_and_builtins() {
    assert!(is_builtin_topic("bundle"));
    assert!(is_builtin_command("bundle"));
    assert!(help_text(Some("bundle")).contains("rune bundle [options]"));
    assert!(render_list_with_dirs(&[]).contains("bundle"));

    let cmd = parse(&svec(&[
        "rune",
        "bundle",
        "-p",
        "demo",
        "--bin",
        "demo-bin",
        "-F",
        "a,b",
        "--no-default-features",
        "--target",
        "aarch64-apple-darwin",
        "--debug",
        "--name",
        "Demo App",
        "--id",
        "com.example.demo",
        "--version",
        "1.2.3",
        "--build-version",
        "42",
        "--scheme",
        "demo,demo-alt",
        "--file-type",
        "rnote:application/x-rnote:com.example.rnote:Editor",
        "--usage",
        "NSLocationWhenInUseUsageDescription=Locate nearby devices",
        "--mic",
        "--camera=Scan QR codes",
        "--format",
        "app,app-zip",
        "--sign-identity",
        "Developer ID Application: Example",
        "--notarize",
        "--dry-run",
        "--json",
    ]))
    .unwrap();

    match cmd {
        Command::Bundle(a) => {
            assert_eq!(a.package.as_deref(), Some("demo"));
            assert_eq!(a.bin.as_deref(), Some("demo-bin"));
            assert_eq!(a.features, vec!["a", "b"]);
            assert!(a.no_default_features);
            assert_eq!(a.target.as_deref(), Some("aarch64-apple-darwin"));
            assert!(a.debug);
            assert_eq!(a.name.as_deref(), Some("Demo App"));
            assert_eq!(a.id.as_deref(), Some("com.example.demo"));
            assert_eq!(a.version.as_deref(), Some("1.2.3"));
            assert_eq!(a.build_version.as_deref(), Some("42"));
            assert_eq!(a.schemes, vec!["demo", "demo-alt"]);
            assert_eq!(a.mic.as_deref(), Some(""));
            assert_eq!(a.camera.as_deref(), Some("Scan QR codes"));
            assert_eq!(a.formats, vec![BundleFormat::App, BundleFormat::AppZip]);
            assert!(a.notarize);
            assert!(a.dry_run);
            assert!(a.json);
        }
        other => panic!("expected Command::Bundle, got {other:?}"),
    }

    assert_eq!(
        parse(&svec(&["rune", "bundle", "--help"])).unwrap(),
        Command::Help(Some("bundle".to_string()))
    );
    assert!(parse(&svec(&["rune", "bundle", "--unknown-flag"])).is_err());
    assert!(parse(&svec(&["rune", "bundle", "--format", "bogus"])).is_err());
    assert!(parse(&svec(&["rune", "bundle", "--usage", "NO_EQUALS"])).is_err());
    assert!(parse(&svec(&["rune", "bundle", "--notarize=true"])).is_err());
}

#[test]
fn config_precedence_and_secret_rejection() {
    let td = TempDir::new("precedence");
    write_test_project(
        td.path(),
        r#"[package]
name = "acme-studio"
version = "0.5.0"

[package.metadata.rune.bundle]
name = "Cargo Name"
id = "com.cargo.acme"
version = "1.0.0"
min_macos = "14.0"
sign_identity = "Cargo Identity"
publisher = "CN=Cargo Pub"
"#,
        Some(
            r#"[bundle]
name = "RuneToml Name"
id = "com.runetoml.acme"
sign_identity = "RuneToml Identity"
publisher = "CN=RuneToml Pub"
mic = true
"#,
        ),
    );

    let env = BundleEnv {
        apple_sign_identity: Some("Env Identity".to_string()),
        windows_publisher: Some("CN=Env Pub".to_string()),
        ..BundleEnv::default()
    };

    let args = BundleArgs {
        target: Some("aarch64-apple-darwin".to_string()),
        name: Some("Cli Name".to_string()),
        ..BundleArgs::default()
    };

    let cfg = resolve_bundle_config_with_env(&args, td.path(), &env).unwrap();
    // CLI > rune.toml > Cargo.toml > defaults
    assert_eq!(cfg.name, "Cli Name");
    assert_eq!(cfg.app_id, "com.runetoml.acme");
    assert_eq!(cfg.version, "1.0.0");
    assert_eq!(cfg.min_macos, "14.0");
    // Env > rune.toml > Cargo.toml
    assert_eq!(cfg.sign_identity.as_deref(), Some("Env Identity"));
    assert_eq!(cfg.publisher, "CN=Env Pub");
    assert!(cfg.usage_descriptions.contains_key(MIC_USAGE_KEY));

    // Secret keys in TOML MUST be rejected (top-level and nested).
    for (label, bad_toml) in [
        ("password", "[bundle]\npassword = \"hunter2\"\n"),
        ("secret", "[bundle]\nclient_secret = \"shh\"\n"),
        ("notary_key", "[bundle]\nnotary_key = \"key.p8\"\n"),
        ("pfx_pass", "[bundle.windows]\npfx_pass = \"1234\"\n"),
    ] {
        let bad_dir = TempDir::new(label);
        write_test_project(
            bad_dir.path(),
            "[package]\nname = \"bad\"\nversion = \"0.1.0\"\n",
            Some(bad_toml),
        );
        let err = resolve_bundle_config_with_env(&BundleArgs::default(), bad_dir.path(), &BundleEnv::default())
            .expect_err("secret key in TOML must fail");
        assert!(
            err.message.contains("forbidden in TOML"),
            "unexpected error for {label}: {}",
            err.message
        );
    }
}

#[test]
fn strict_input_validation_rejects_malformed_ids_schemes_xml_and_traversal() {
    assert!(validate_bundle_id("com.example.my-app").is_ok());
    for bad_id in ["single", "com..empty", ".leading", "com.bad space", "com.line\nbreak"] {
        assert!(validate_bundle_id(bad_id).is_err(), "expected bad id: {bad_id:?}");
    }

    assert!(validate_url_scheme("rune-app+v1.0").is_ok());
    for bad_scheme in ["", "1digit", "bad:scheme", "bad/scheme", "bad scheme"] {
        assert!(validate_url_scheme(bad_scheme).is_err(), "expected bad scheme: {bad_scheme:?}");
    }

    assert!(validate_xml_text("field", "Hello & <world>").is_ok());
    assert!(validate_xml_text("field", "bad\x07bell").is_err());
    assert!(validate_xml_text("field", "bad\u{0000}nul").is_err());

    let base = Path::new("project");
    // Windows drive and UNC prefixes in src must stay absolute on every host OS.
    let win_res = parse_resource_spec("C:\\assets\\logo.png:icons/logo.png", base).unwrap();
    assert_eq!(win_res.src, PathBuf::from("C:\\assets\\logo.png"));
    assert_eq!(win_res.dst, "icons/logo.png");
    let win_slash = parse_resource_spec("C:/assets/logo.png:icons/logo.png", base).unwrap();
    assert_eq!(win_slash.src, PathBuf::from("C:/assets/logo.png"));
    let win_unc = parse_resource_spec("\\\\fileserver\\share\\logo.png:icons/logo.png", base).unwrap();
    assert_eq!(win_unc.src, PathBuf::from("\\\\fileserver\\share\\logo.png"));
    assert!(parse_resource_spec("assets/a.txt:../escape.txt", base).is_err());
    assert!(parse_resource_spec("assets/a.txt:/etc/passwd", base).is_err());

    let ft = parse_file_type_spec(".md:text/markdown:net.daringfireball.markdown:Editor").unwrap();
    assert_eq!(ft.ext, "md");
    assert_eq!(ft.mime, "text/markdown");
    assert_eq!(ft.uti.as_deref(), Some("net.daringfireball.markdown"));
    assert_eq!(ft.role, "Editor");
    assert!(parse_file_type_spec("md:not-a-mime").is_err());
    assert!(parse_file_type_spec("md:text/plain::InvalidRole").is_err());
}

#[test]
fn renders_info_plist_appx_manifest_and_desktop_safely() {
    let td = TempDir::new("manifests");
    write_test_project(td.path(), "[package]\nname = \"notes\"\nversion = \"2.1.0-rc.3\"\n", None);
    let args = BundleArgs {
        target: Some("aarch64-apple-darwin".to_string()),
        name: Some("Notes & Docs <Pro>".to_string()),
        id: Some("com.example.notes".to_string()),
        build_version: Some("210".to_string()),
        schemes: vec!["notes".to_string()],
        file_types: vec!["note:application/x-note:com.example.note:Editor".to_string()],
        category: Some("public.app-category.productivity".to_string()),
        copyright: Some("Copyright © 2026 Example".to_string()),
        mic: Some("Record voice memos".to_string()),
        camera: Some(String::new()),
        usage: vec![("NSLocalNetworkUsageDescription".to_string(), "Sync peers".to_string())],
        ..BundleArgs::default()
    };
    let cfg = resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).unwrap();

    // Info.plist checks
    let plist = render_info_plist(&cfg).unwrap();
    assert!(plist.contains("<string>Notes &amp; Docs &lt;Pro&gt;</string>"));
    assert!(plist.contains("<key>CFBundleShortVersionString</key>\n  <string>2.1.0-rc.3</string>"));
    assert!(plist.contains("<key>CFBundleVersion</key>\n  <string>210</string>"));
    assert!(plist.contains("<key>CFBundleURLTypes</key>"));
    assert!(plist.contains("<key>CFBundleDocumentTypes</key>"));
    assert!(plist.contains("<key>UTExportedTypeDeclarations</key>"));
    // Sorted usage descriptions: NSCamera < NSLocalNetwork < NSMicrophone
    let cam_pos = plist.find(CAMERA_USAGE_KEY).unwrap();
    let net_pos = plist.find("NSLocalNetworkUsageDescription").unwrap();
    let mic_pos = plist.find(MIC_USAGE_KEY).unwrap();
    assert!(cam_pos < net_pos && net_pos < mic_pos);

    // AppxManifest.xml & SemVer->MSIX ordering checks (pre-release < stable)
    assert_eq!(semver_to_msix_version("1.2.3").unwrap(), "1.2.3.65535");
    assert_eq!(semver_to_msix_version("2.1.0-alpha").unwrap(), "2.1.0.0");
    assert_eq!(semver_to_msix_version("2.1.0-rc.3").unwrap(), "2.1.0.3");
    assert_eq!(semver_to_msix_version("2.1.0-rc.65535").unwrap(), "2.1.0.65534");
    assert_eq!(semver_to_msix_version("2.1.0-beta.12+meta").unwrap(), "2.1.0.12");
    assert!(semver_to_msix_version("1.2").is_err());

    let parse_tuple = |v: &str| -> (u16, u16, u16, u16) {
        let p: Vec<u16> = v.split('.').map(|s| s.parse().unwrap()).collect();
        (p[0], p[1], p[2], p[3])
    };
    let v_alpha = parse_tuple(&semver_to_msix_version("2.1.0-alpha").unwrap());
    let v_rc3 = parse_tuple(&semver_to_msix_version("2.1.0-rc.3").unwrap());
    let v_stable = parse_tuple(&semver_to_msix_version("2.1.0").unwrap());
    assert!(v_alpha < v_rc3 && v_rc3 < v_stable);

    // Explicit --build-version "210" overrides the 4th MSIX component cleanly.
    let appx = render_appx_manifest(&cfg).unwrap();
    assert!(appx.contains("Version=\"2.1.0.210\""));
    assert!(appx.contains("ProcessorArchitecture=\"arm64\""));
    assert!(appx.contains("DisplayName=\"Notes &amp; Docs &lt;Pro&gt;\""));
    assert!(appx.contains("<uap:Protocol Name=\"notes\" />"));
    assert!(appx.contains("<uap:FileType ContentType=\"application/x-note\">.note</uap:FileType>"));
    assert!(appx.contains("<DeviceCapability Name=\"microphone\" />"));
    assert!(appx.contains("<DeviceCapability Name=\"webcam\" />"));

    // Linux .desktop & Debian version checks
    assert_eq!(semver_to_debian_version("2.1.0-rc.3").unwrap(), "2.1.0~rc.3");
    let desktop = render_desktop_entry(&cfg).unwrap();
    assert!(desktop.contains("StartupWMClass=com.example.notes\n"));
    assert!(desktop.contains("Exec=notes %U\n"));
    assert!(desktop.contains("MimeType=application/x-note;x-scheme-handler/notes;\n"));

    let control = render_deb_control(&cfg, 128).unwrap();
    assert!(control.contains("Package: notes\n"));
    assert!(control.contains("Version: 2.1.0~rc.3\n"));
    assert!(control.contains("Architecture: arm64\n"));
}

#[test]
fn command_spec_builders_cover_macos_windows_and_linux_tools() {
    let td = TempDir::new("cmds");
    write_test_project(td.path(), "[package]\nname = \"demo\"\nversion = \"1.0.0\"\n", None);

    // macOS explicit identity ALWAYS uses --options runtime --timestamp.
    let mac_args = BundleArgs {
        target: Some("aarch64-apple-darwin".to_string()),
        sign_identity: Some("Developer ID Application: Acme (TEAM123)".to_string()),
        entitlements: Some(PathBuf::from("entitlements.plist")),
        notarize: true,
        ..BundleArgs::default()
    };
    let mac_env = BundleEnv {
        apple_notary_profile: Some("AC_PROFILE".to_string()),
        ..BundleEnv::default()
    };
    let mac_cfg = resolve_bundle_config_with_env(&mac_args, td.path(), &mac_env).unwrap();
    let mode = resolve_sign_mode(&mac_cfg, BundleTargetOs::MacOs).unwrap().unwrap();
    let cs = build_codesign_command(Path::new("/tmp/Demo.app"), &mode);
    assert_eq!(cs.program, "codesign");
    assert!(cs.args.windows(2).any(|w| w == ["--options", "runtime"]));
    assert!(cs.args.contains(&"--timestamp".to_string()));
    assert!(cs.args.contains(&"--entitlements".to_string()));

    // Local macOS host with no identity ad-hoc signs `-` (without --options runtime).
    let adhoc_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("aarch64-apple-darwin".to_string()),
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    assert_eq!(
        resolve_sign_mode(&adhoc_cfg, BundleTargetOs::MacOs).unwrap(),
        Some(MacSignMode::AdHoc)
    );
    assert_eq!(
        resolve_sign_mode(&adhoc_cfg, BundleTargetOs::Linux).unwrap(),
        None
    );
    let cs_adhoc = build_codesign_command(Path::new("/tmp/Demo.app"), &MacSignMode::AdHoc);
    assert!(!cs_adhoc.args.contains(&"runtime".to_string()));
    assert!(cs_adhoc.args.windows(2).any(|w| w == ["--sign", "-"]));

    // Notarization with profile and with API key.
    let auth_profile = resolve_notary_auth(&mac_env).unwrap();
    assert_eq!(auth_profile, NotaryAuth::KeychainProfile("AC_PROFILE".to_string()));
    let nt_profile = build_notarytool_command(Path::new("/tmp/demo.zip"), &auth_profile);
    assert_eq!(nt_profile.program, "xcrun");
    assert!(nt_profile.args.contains(&"--keychain-profile".to_string()));

    let key_env = BundleEnv {
        apple_notary_key: Some(PathBuf::from("/keys/AuthKey.p8")),
        apple_notary_key_id: Some("KEY123".to_string()),
        apple_notary_issuer_id: Some("ISSUER456".to_string()),
        ..BundleEnv::default()
    };
    let auth_key = resolve_notary_auth(&key_env).unwrap();
    let nt_key = build_notarytool_command(Path::new("/tmp/demo.zip"), &auth_key);
    assert!(nt_key.args.windows(2).any(|w| w == ["--key-id", "KEY123"]));
    assert!(nt_key.args.windows(2).any(|w| w == ["--issuer", "ISSUER456"]));

    let ditto = build_ditto_zip_command(Path::new("/tmp/Demo.app"), Path::new("/tmp/Demo.zip"));
    assert_eq!(ditto.program, "ditto");
    assert!(ditto.args.contains(&"--sequesterRsrc".to_string()));
    let stapler = build_stapler_command(Path::new("/tmp/Demo.app"));
    assert_eq!(stapler.args, vec!["stapler", "staple", "/tmp/Demo.app"]);
    let hdi = build_hdiutil_command(Path::new("/tmp/Demo.app"), "Demo", Path::new("/tmp/Demo.dmg"));
    assert_eq!(hdi.program, "hdiutil");
    assert!(hdi.args.contains(&"UDZO".to_string()));

    // Windows makeappx & signtool (SHA1, PFX, Azure Trusted Signing).
    let ma = build_makeappx_command(Path::new("stage"), Path::new("app.msix"));
    assert_eq!(ma.program, "makeappx");
    assert!(ma.args.windows(2).any(|w| w == ["/p", "app.msix"]));

    let sha1_cmd = build_signtool_command(
        Path::new("app.exe"),
        &WindowsSignMethod::Sha1Thumbprint {
            sha1: "DEADBEEF".to_string(),
            timestamp_url: "http://ts.example".to_string(),
        },
        None,
    );
    assert!(sha1_cmd.args.windows(2).any(|w| w == ["/sha1", "DEADBEEF"]));
    assert!(sha1_cmd.args.windows(2).any(|w| w == ["/tr", "http://ts.example"]));

    let pfx_cmd = build_signtool_command(
        Path::new("app.exe"),
        &WindowsSignMethod::Pfx {
            pfx_path: PathBuf::from("cert.pfx"),
            has_password: true,
            timestamp_url: "http://ts.example".to_string(),
        },
        Some("pw"),
    );
    assert!(pfx_cmd.args.windows(2).any(|w| w == ["/f", "cert.pfx"]));
    assert!(pfx_cmd.args.windows(2).any(|w| w == ["/p", "pw"]));

    let az_env = BundleEnv {
        windows_sign_dlib: Some(PathBuf::from("Azure.CodeSigning.Dlib.dll")),
        windows_sign_dmdf: Some(PathBuf::from("metadata.json")),
        windows_sign_timestamp_url: Some("http://timestamp.acs.microsoft.com".to_string()),
        ..BundleEnv::default()
    };
    let win_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            ..BundleArgs::default()
        },
        td.path(),
        &az_env,
    )
    .unwrap();
    let az_method = resolve_windows_sign_method(&win_cfg).unwrap().unwrap();
    let az_cmd = build_signtool_command(Path::new("app.msix"), &az_method, None);
    assert!(az_cmd.args.windows(2).any(|w| w == ["/dlib", "Azure.CodeSigning.Dlib.dll"]));
    assert!(az_cmd.args.windows(2).any(|w| w == ["/dmdf", "metadata.json"]));
    assert!(az_cmd.args.windows(2).any(|w| w == ["/tr", "http://timestamp.acs.microsoft.com"]));

    // Linux appimagetool.
    let ai = build_appimagetool_command(Path::new("Demo.AppDir"), Path::new("Demo.AppImage"));
    assert_eq!(ai.program, "appimagetool");
    assert_eq!(ai.args, vec!["Demo.AppDir", "Demo.AppImage"]);
}

#[test]
fn end_to_end_bin_path_packaging_across_macos_windows_and_linux_with_receipts() {
    let td = TempDir::new("e2e");
    write_test_project(td.path(), "[package]\nname = \"orbit\"\nversion = \"1.4.2\"\n", None);
    let fake_bin = td.path().join("orbit-bin");
    fs::write(&fake_bin, b"FAKE-RUNE-BINARY-PAYLOAD").unwrap();
    let res_file = td.path().join("readme.txt");
    fs::write(&res_file, b"bundled asset").unwrap();

    // 1. macOS (app, app-zip) — simulated cross-host Linux so codesign is skipped cleanly.
    let mac_out = td.path().join("out-mac");
    let mac_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("aarch64-apple-darwin".to_string()),
            bin_path: Some(fake_bin.clone()),
            out_dir: Some(mac_out.clone()),
            name: Some("Orbit".to_string()),
            id: Some("com.example.orbit".to_string()),
            resources: vec![format!("{}:docs/readme.txt", res_file.display())],
            schemes: vec!["orbit".to_string()],
            formats: vec![BundleFormat::App, BundleFormat::AppZip],
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    let mac_receipt = execute_bundle_for_host(&mac_cfg, BundleTargetOs::Linux).unwrap();
    assert_eq!(mac_receipt.schema, 1);
    assert_eq!(mac_receipt.artifacts.len(), 2);
    assert!(mac_out.join("Orbit.app/Contents/Info.plist").is_file());
    assert!(mac_out.join("Orbit.app/Contents/Resources/docs/readme.txt").is_file());
    let mac_zip_art = mac_receipt.artifacts.iter().find(|a| a.format == BundleFormat::AppZip).unwrap();
    let mac_zip_bytes = fs::read(&mac_zip_art.path).unwrap();
    assert_eq!(mac_zip_art.sha256.as_deref(), Some(sha256_hex(&mac_zip_bytes).as_str()));
    assert_eq!(mac_zip_art.blake3.as_deref(), Some(blake3_hex(&mac_zip_bytes).as_str()));
    assert_eq!(
        read_zip_entry_data(&mac_zip_bytes, "Orbit.app/Contents/MacOS/orbit-bin").unwrap(),
        b"FAKE-RUNE-BINARY-PAYLOAD"
    );
    let mac_json =
        rune_json::parse_owned(&fs::read_to_string(receipt_path(&mac_cfg)).unwrap()).unwrap();
    assert_eq!(mac_json.get("schema").and_then(rune_json::Value::as_u64), Some(1));
    assert_eq!(mac_json.get("app_id").and_then(rune_json::Value::as_str), Some("com.example.orbit"));

    // 2. Windows (win-dir, win-zip)
    let win_out = td.path().join("out-win");
    let win_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            bin_path: Some(fake_bin.clone()),
            out_dir: Some(win_out.clone()),
            bin: Some("orbit".to_string()),
            id: Some("com.example.orbit".to_string()),
            resources: vec![format!("{}:docs/readme.txt", res_file.display())],
            formats: vec![BundleFormat::WinDir, BundleFormat::WinZip],
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    let win_receipt = execute_bundle_for_host(&win_cfg, BundleTargetOs::Linux).unwrap();
    assert_eq!(win_receipt.artifacts.len(), 2);
    assert!(win_out.join("orbit-windows-x86_64/orbit.exe").is_file());
    let win_zip_art = win_receipt.artifacts.iter().find(|a| a.format == BundleFormat::WinZip).unwrap();
    let win_zip_bytes = fs::read(&win_zip_art.path).unwrap();
    assert_eq!(win_zip_art.sha256.as_deref(), Some(sha256_hex(&win_zip_bytes).as_str()));
    assert!(read_zip_entries(&win_zip_bytes).unwrap().iter().any(|e| e.name == "orbit-windows-x86_64/orbit.exe"));

    // 3. Linux (linux-dir, tar-gz, deb)
    let lin_out = td.path().join("out-linux");
    let lin_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-unknown-linux-gnu".to_string()),
            bin_path: Some(fake_bin),
            out_dir: Some(lin_out.clone()),
            bin: Some("orbit".to_string()),
            id: Some("com.example.orbit".to_string()),
            schemes: vec!["orbit".to_string()],
            formats: vec![BundleFormat::LinuxDir, BundleFormat::TarGz, BundleFormat::Deb],
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    let lin_receipt = execute_bundle_for_host(&lin_cfg, BundleTargetOs::Linux).unwrap();
    assert_eq!(lin_receipt.artifacts.len(), 3);
    assert!(lin_out.join("orbit-linux-x86_64/usr/bin/orbit").is_file());
    assert!(lin_out.join("orbit-linux-x86_64/usr/share/applications/com.example.orbit.desktop").is_file());
    let tgz_art = lin_receipt.artifacts.iter().find(|a| a.format == BundleFormat::TarGz).unwrap();
    let tgz_bytes = fs::read(&tgz_art.path).unwrap();
    assert_eq!(tgz_art.sha256.as_deref(), Some(sha256_hex(&tgz_bytes).as_str()));
    assert!(!gunzip_bytes(&tgz_bytes).unwrap().is_empty());
    let deb_art = lin_receipt.artifacts.iter().find(|a| a.format == BundleFormat::Deb).unwrap();
    let deb_bytes = fs::read(&deb_art.path).unwrap();
    assert_eq!(&deb_bytes[..8], b"!<arch>\n");
    assert_eq!(deb_art.blake3.as_deref(), Some(blake3_hex(&deb_bytes).as_str()));

    // 4. Dry-run emits receipt plan without creating output directory.
    let dry_out = td.path().join("out-dry");
    let dry_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-unknown-linux-gnu".to_string()),
            out_dir: Some(dry_out.clone()),
            dry_run: true,
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    let dry_receipt = execute_bundle_for_host(&dry_cfg, BundleTargetOs::Linux).unwrap();
    assert_eq!(dry_receipt.artifacts.len(), 3);
    assert!(!dry_out.exists(), "--dry-run must not write output directory");
}

#[test]
fn iconless_msix_staging_writes_valid_default_png_and_honors_four_part_build_version() {
    let td = TempDir::new("msix-stage");
    write_test_project(td.path(), "[package]\nname = \"pulse\"\nversion = \"1.2.3\"\n", None);
    let fake_bin = td.path().join("pulse.exe");
    fs::write(&fake_bin, b"MZ-FAKE").unwrap();

    let cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            bin_path: Some(fake_bin.clone()),
            out_dir: Some(td.path().join("out")),
            build_version: Some("1.2.3.42".to_string()),
            formats: vec![BundleFormat::Msix],
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    assert_eq!(resolve_msix_version(&cfg).unwrap(), "1.2.3.42");

    let win_dir = assemble_win_dir(&cfg, &fake_bin).unwrap();
    let staging = td.path().join("msix-stage");
    stage_msix_dir(&cfg, &win_dir, &staging).unwrap();

    let icon_path = staging.join("Assets").join("AppIcon.png");
    assert!(icon_path.is_file(), "iconless MSIX staging must create Assets/AppIcon.png");
    let icon_bytes = fs::read(&icon_path).unwrap();
    assert_eq!(icon_bytes, DEFAULT_MSIX_ICON_PNG);
    assert_eq!(&icon_bytes[..8], b"\x89PNG\r\n\x1a\n");

    let manifest = fs::read_to_string(staging.join("AppxManifest.xml")).unwrap();
    assert!(manifest.contains("Version=\"1.2.3.42\""));
    assert!(manifest.contains("<Logo>Assets\\AppIcon.png</Logo>"));
}

#[test]
fn virtual_workspace_resolves_package_flag_across_glob_members() {
    let td = TempDir::new("vws");
    fs::write(
        td.path().join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n",
    )
    .unwrap();
    fs::write(
        td.path().join("rune.toml"),
        "[bundle]\ncopyright = \"Copyright 2026 Workspace\"\n",
    )
    .unwrap();

    let app_dir = td.path().join("crates/my-app");
    write_test_project(
        &app_dir,
        r#"[package]
name = "my-app"
version = "0.9.0"

[package.metadata.rune.bundle]
name = "My Virtual App"
id = "com.example.myapp"
"#,
        None,
    );
    let lib_dir = td.path().join("crates/shared-lib");
    write_test_project(
        &lib_dir,
        "[package]\nname = \"shared-lib\"\nversion = \"0.9.0\"\n",
        None,
    );

    let cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            package: Some("my-app".to_string()),
            target: Some("x86_64-unknown-linux-gnu".to_string()),
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    assert_eq!(cfg.package, "my-app");
    assert_eq!(cfg.name, "My Virtual App");
    assert_eq!(cfg.app_id, "com.example.myapp");
    assert_eq!(cfg.version, "0.9.0");
    assert_eq!(cfg.copyright.as_deref(), Some("Copyright 2026 Workspace"));

    // Omitting -p in a multi-member virtual workspace fails with available member names.
    let err = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-unknown-linux-gnu".to_string()),
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .expect_err("multi-member virtual workspace without -p must fail");
    assert!(err.message.contains("my-app"));
    assert!(err.message.contains("shared-lib"));

    // Unknown -p fails cleanly.
    assert!(
        resolve_bundle_config_with_env(
            &BundleArgs {
                package: Some("does-not-exist".to_string()),
                target: Some("x86_64-unknown-linux-gnu".to_string()),
                ..BundleArgs::default()
            },
            td.path(),
            &BundleEnv::default(),
        )
        .is_err()
    );
}

#[test]
fn icon_composer_plist_actool_spec_validation_and_dry_run() {
    assert_eq!(icon_composer_stem(Path::new("assets/AppIcon.icon")), Some("AppIcon"));
    assert_eq!(icon_composer_stem(Path::new("assets/AppIcon.ICON")), Some("AppIcon"));
    assert_eq!(icon_composer_stem(Path::new("assets/AppIcon.icns")), None);
    assert_eq!(icon_composer_stem(Path::new(".icon")), None);
    assert!(help_text(Some("bundle")).contains(".icon"));

    let td = TempDir::new("icon-composer");
    write_test_project(td.path(), "[package]\nname = \"prism\"\nversion = \"1.0.0\"\n", None);
    let fake_bin = td.path().join("prism");
    fs::write(&fake_bin, b"FAKE-BIN").unwrap();
    let resolve = |args: BundleArgs| {
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).unwrap()
    };

    // Info.plist emits both CFBundleIconFile and CFBundleIconName (stem) for `.icon`.
    let icon_cfg = resolve(BundleArgs {
        target: Some("aarch64-apple-darwin".to_string()),
        icon: Some(PathBuf::from("assets/AppIcon.icon")),
        ..BundleArgs::default()
    });
    let icon_plist = render_info_plist(&icon_cfg).unwrap();
    assert!(icon_plist.contains("<key>CFBundleIconFile</key>\n  <string>AppIcon</string>"));
    assert!(icon_plist.contains("<key>CFBundleIconName</key>\n  <string>AppIcon</string>"));
    assert!(!icon_plist.contains("AppIcon.icon"));

    // Legacy `.icns` keeps CFBundleIconFile file_name and omits CFBundleIconName.
    let icns_cfg = resolve(BundleArgs {
        target: Some("aarch64-apple-darwin".to_string()),
        icon: Some(PathBuf::from("assets/AppIcon.icns")),
        ..BundleArgs::default()
    });
    let icns_plist = render_info_plist(&icns_cfg).unwrap();
    assert!(icns_plist.contains("<key>CFBundleIconFile</key>\n  <string>AppIcon.icns</string>"));
    assert!(!icns_plist.contains("CFBundleIconName"));

    // Exact `xcrun actool` command-spec verification.
    let actool = build_actool_command(
        Path::new("/tmp/AppIcon.icon"),
        Path::new("/tmp/Prism.app/Contents/Resources"),
        "AppIcon",
        "14.0",
        Path::new("/tmp/partial.plist"),
    );
    assert_eq!(actool.program, "xcrun");
    assert_eq!(
        actool.args,
        vec![
            "actool",
            "/tmp/AppIcon.icon",
            "--compile",
            "/tmp/Prism.app/Contents/Resources",
            "--platform",
            "macosx",
            "--minimum-deployment-target",
            "14.0",
            "--app-icon",
            "AppIcon",
            "--include-all-app-icons",
            "--output-partial-info-plist",
            "/tmp/partial.plist",
        ]
    );

    // Validation: missing `.icon` dir, non-dir `.icon` file, and missing `icon.json`.
    let not_a_dir = td.path().join("NotADir.icon");
    fs::write(&not_a_dir, b"not a directory").unwrap();
    let empty_icon = td.path().join("Empty.icon");
    fs::create_dir_all(&empty_icon).unwrap();
    for (tag, icon, expected) in [
        ("out-missing", td.path().join("Missing.icon"), ".icon"),
        ("out-file", not_a_dir, ".icon"),
        ("out-empty", empty_icon, "icon.json"),
    ] {
        let cfg = resolve(BundleArgs {
            target: Some("aarch64-apple-darwin".to_string()),
            bin_path: Some(fake_bin.clone()),
            out_dir: Some(td.path().join(tag)),
            icon: Some(icon),
            ..BundleArgs::default()
        });
        let err = assemble_app_bundle_for_host(&cfg, &fake_bin, BundleTargetOs::MacOs).unwrap_err();
        assert!(err.message.contains(expected), "unexpected ({tag}): {}", err.message);
    }

    // Validation: valid `.icon` bundle on non-macOS host returns a clear error.
    let valid_icon = td.path().join("AppIcon.icon");
    fs::create_dir_all(&valid_icon).unwrap();
    fs::write(valid_icon.join("icon.json"), "{}\n").unwrap();
    let host_cfg = resolve(BundleArgs {
        target: Some("aarch64-apple-darwin".to_string()),
        bin_path: Some(fake_bin.clone()),
        out_dir: Some(td.path().join("out-host")),
        icon: Some(valid_icon.clone()),
        ..BundleArgs::default()
    });
    for host in [BundleTargetOs::Linux, BundleTargetOs::Windows] {
        let err = assemble_app_bundle_for_host(&host_cfg, &fake_bin, host).unwrap_err();
        assert!(err.message.contains("xcrun actool"), "unexpected: {}", err.message);
    }

    // Dry-run succeeds on non-macOS hosts without invoking `actool` or creating output.
    let dry_out = td.path().join("out-dry");
    let dry_cfg = resolve(BundleArgs {
        target: Some("aarch64-apple-darwin".to_string()),
        out_dir: Some(dry_out.clone()),
        icon: Some(valid_icon),
        dry_run: true,
        ..BundleArgs::default()
    });
    let dry_receipt = execute_bundle_for_host(&dry_cfg, BundleTargetOs::Linux).unwrap();
    assert_eq!(dry_receipt.artifacts.len(), 2);
    assert!(!dry_out.exists());
}

#[test]
fn icon_composer_bundle_is_safely_ignored_on_windows_and_linux_targets() {
    let td = TempDir::new("icon-cross-target");
    write_test_project(td.path(), "[package]\nname = \"prism\"\nversion = \"1.0.0\"\n", None);
    let fake_bin = td.path().join("prism");
    fs::write(&fake_bin, b"FAKE-BIN").unwrap();
    let icon_dir = td.path().join("AppIcon.icon");
    fs::create_dir_all(&icon_dir).unwrap();
    fs::write(icon_dir.join("icon.json"), "{}\n").unwrap();
    let resolve = |args: BundleArgs| {
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).unwrap()
    };

    // Windows portable + MSIX fall back cleanly to DEFAULT_MSIX_ICON_PNG.
    let win_cfg = resolve(BundleArgs {
        target: Some("x86_64-pc-windows-msvc".to_string()),
        bin_path: Some(fake_bin.clone()),
        out_dir: Some(td.path().join("out-win")),
        icon: Some(icon_dir.clone()),
        formats: vec![BundleFormat::WinDir, BundleFormat::Msix],
        ..BundleArgs::default()
    });
    let win_dir = assemble_win_dir(&win_cfg, &fake_bin).unwrap();
    assert!(!win_dir.join("Assets/AppIcon.icon").exists());

    let staging = td.path().join("msix-stage");
    stage_msix_dir(&win_cfg, &win_dir, &staging).unwrap();
    assert!(!staging.join("Assets/AppIcon.icon").exists());
    assert_eq!(fs::read(staging.join("Assets/AppIcon.png")).unwrap(), DEFAULT_MSIX_ICON_PNG);
    let manifest = fs::read_to_string(staging.join("AppxManifest.xml")).unwrap();
    assert!(manifest.contains("<Logo>Assets\\AppIcon.png</Logo>"));
    assert!(!manifest.contains("AppIcon.icon"));

    // Linux FHS & AppDir treat `.icon` identically to `icon: None`.
    let lin_out = td.path().join("out-linux");
    let lin_cfg = resolve(BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        bin_path: Some(fake_bin.clone()),
        out_dir: Some(lin_out.clone()),
        id: Some("com.example.prism".to_string()),
        icon: Some(icon_dir),
        formats: vec![BundleFormat::LinuxDir],
        ..BundleArgs::default()
    });
    let iconless_lin = resolve(BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        bin_path: Some(fake_bin),
        out_dir: Some(td.path().join("out-linux-none")),
        id: Some("com.example.prism".to_string()),
        formats: vec![BundleFormat::LinuxDir],
        ..BundleArgs::default()
    });
    let fhs_desktop = render_desktop_entry(&lin_cfg).unwrap();
    assert_eq!(fhs_desktop, render_desktop_entry(&iconless_lin).unwrap());
    assert!(!fhs_desktop.contains("Icon="));
    execute_bundle_for_host(&lin_cfg, BundleTargetOs::Linux).unwrap();
    let linux_dir = lin_out.join("prism-linux-x86_64");
    assert!(!linux_dir.join("usr/share/icons").exists());

    let appdir = td.path().join("prism.AppDir");
    stage_appdir(&lin_cfg, &linux_dir, &appdir).unwrap();
    assert!(!appdir.join("com.example.prism.icon").exists());
    assert_eq!(fs::read(appdir.join("com.example.prism.png")).unwrap(), DEFAULT_APPIMAGE_ICON_PNG);
    assert!(
        fs::read_to_string(appdir.join("com.example.prism.desktop"))
            .unwrap()
            .contains("Icon=com.example.prism\n")
    );
}

#[cfg(target_os = "macos")]
fn parse_actool_major_version(stdout: &str) -> Option<u32> {
    stdout
        .split("<key>short-bundle-version</key>")
        .nth(1)?
        .split("<string>")
        .nth(1)?
        .split("</string>")
        .next()?
        .trim()
        .split('.')
        .next()?
        .parse::<u32>()
        .ok()
}

#[cfg(target_os = "macos")]
fn actool_supports_icon_composer() -> bool {
    let Ok(out) = std::process::Command::new("xcrun").args(["actool", "--version"]).output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let major = parse_actool_major_version(&stdout).unwrap_or_else(|| {
        panic!("xcrun actool --version exited 0 with unrecognized output format:\n{stdout}")
    });
    major >= 26
}

#[cfg(target_os = "macos")]
#[test]
fn macos_compiles_icon_composer_bundle_with_actool() {
    if !actool_supports_icon_composer() {
        return;
    }

    let td = TempDir::new("macos-actool");
    write_test_project(td.path(), "[package]\nname = \"prism\"\nversion = \"1.0.0\"\n", None);
    let fake_bin = td.path().join("prism");
    fs::write(&fake_bin, b"FAKE-MACHO").unwrap();

    let icon_dir = td.path().join("AppIcon.icon");
    let assets_dir = icon_dir.join("Assets");
    fs::create_dir_all(&assets_dir).unwrap();
    fs::write(
        assets_dir.join("layer.svg"),
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024" width="1024" height="1024"><rect width="1024" height="1024" fill="#3366cc"/></svg>"##,
    )
    .unwrap();
    fs::write(
        icon_dir.join("icon.json"),
        concat!(
            r#"{"fill":{"solid":"srgb:0.20000,0.40000,0.80000,1.00000"},"#,
            r#""groups":[{"layers":[{"image-name":"layer.svg","name":"layer"}],"#,
            r#""shadow":{"kind":"neutral","opacity":0.5},"#,
            r#""translucency":{"enabled":true,"value":0.5}}],"#,
            r#""supported-platforms":{"squares":"shared"}}"#,
        ),
    )
    .unwrap();

    let custom_icns = td.path().join("custom.icns");
    fs::write(&custom_icns, b"CUSTOM-ICNS-OVERRIDE").unwrap();
    let cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("aarch64-apple-darwin".to_string()),
            bin_path: Some(fake_bin.clone()),
            out_dir: Some(td.path().join("out")),
            name: Some("Prism".to_string()),
            icon: Some(icon_dir),
            resources: vec![format!("{}:AppIcon.icns", custom_icns.display())],
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();

    let app_dir = assemble_app_bundle_for_host(&cfg, &fake_bin, BundleTargetOs::MacOs).unwrap();
    let res_dir = app_dir.join("Contents/Resources");
    assert!(res_dir.join("Assets.car").is_file(), "actool must produce Assets.car");
    assert!(!res_dir.join("AppIcon.icon").exists(), "raw .icon dir must not be copied");
    assert_eq!(fs::read(res_dir.join("AppIcon.icns")).unwrap(), b"CUSTOM-ICNS-OVERRIDE");
    let plist = fs::read_to_string(app_dir.join("Contents/Info.plist")).unwrap();
    assert!(plist.contains("<key>CFBundleIconFile</key>\n  <string>AppIcon</string>"));
    assert!(plist.contains("<key>CFBundleIconName</key>\n  <string>AppIcon</string>"));
}
