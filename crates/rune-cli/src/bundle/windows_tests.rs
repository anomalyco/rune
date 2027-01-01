//! Cross-OS unit tests for Windows `win-setup` (`RNWINSETUP_V1` PE overlay) packaging,
//! `<stem>.bundle.json` `target_key` receipts, updater ZIP limit enforcement, cross-OS signing
//! command builders (`signtool`, `osslsigncode`, `jsign`, `WINDOWS_SIGN_CMD`), and two-stage
//! mock signing.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::android::zip::{read_zip_entries, read_zip_entry_data};
use crate::args::{Command, help_text, parse};
use crate::bundle::archive::sha256;
use crate::bundle::config::{BundleEnv, resolve_bundle_config_with_env};
use crate::bundle::pipeline::{execute_bundle_for_host, receipt_path};
use rune_update::packaging::bundle_receipt::load_bundle_receipt;
use rune_update::win_install::overlay::read_overlay_from_bytes;

use crate::bundle::windows::setup::missing_win_install_marker_warning;
use crate::bundle::windows::{
    MAX_OVERLAY_PAYLOAD_BYTES, MAX_SETUP_ZIP_ENTRIES, MAX_SETUP_ZIP_ENTRY_BYTES,
    MAX_SETUP_ZIP_TOTAL_BYTES, OVERLAY_FOOTER_SIZE, OVERLAY_MAGIC, WIN_INSTALL_MARKER,
    WindowsSignMethod, WindowsSignTool, append_setup_overlay, build_custom_sign_command,
    build_jsign_command, build_osslsigncode_command, build_signtool_command,
    collect_win_dir_sign_targets, has_win_install_marker, parse_command_template,
    parse_pe_layout_reader, read_setup_overlay, resolve_windows_sign_method,
    resolve_windows_sign_tool, sign_windows_file, staged_unsigned_path, strip_pe_cert_table,
    validate_overlay_payload_len, validate_setup_archive_limits,
};
use crate::bundle::{BundleArch, BundleArgs, BundleFormat, BundleTargetOs};

static WIN_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = WIN_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-win-setup-test-{tag}-{}-{id}",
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

/// Builds a minimal syntactically valid unsigned PE32 (`pe32_plus = false`) or PE32+
/// (`pe32_plus = true`) binary with 16 data directory slots and an optional `RNWININSTALL_V1` marker.
fn make_minimal_pe(pe32_plus: bool, body_len: usize, with_marker: bool) -> Vec<u8> {
    let lfanew: usize = 0x80;
    let opt_size: usize = if pe32_plus { 240 } else { 224 };
    let headers_end = lfanew + 24 + opt_size;
    let effective_body = body_len.max(WIN_INSTALL_MARKER.len() + 16);
    let mut buf = vec![0u8; headers_end + effective_body];
    buf[0..2].copy_from_slice(b"MZ");
    buf[0x3C..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
    buf[lfanew..lfanew + 4].copy_from_slice(b"PE\0\0");
    buf[lfanew + 20..lfanew + 22].copy_from_slice(&(opt_size as u16).to_le_bytes());
    let opt = lfanew + 24;
    let magic: u16 = if pe32_plus { 0x020B } else { 0x010B };
    buf[opt..opt + 2].copy_from_slice(&magic.to_le_bytes());
    let num_rva_off = opt + if pe32_plus { 108 } else { 92 };
    buf[num_rva_off..num_rva_off + 4].copy_from_slice(&16u32.to_le_bytes());
    for (i, b) in buf[headers_end..].iter_mut().enumerate() {
        *b = ((i * 31 + 7) & 0xFF) as u8;
    }
    if with_marker {
        buf[headers_end + 8..headers_end + 8 + WIN_INSTALL_MARKER.len()]
            .copy_from_slice(&WIN_INSTALL_MARKER);
    }
    buf
}

/// Simulates Authenticode signing appending a `WIN_CERTIFICATE` table (with optional zero
/// alignment `pre_pad`) and updating `DataDirectory[4]` and `CheckSum`.
fn simulate_authenticode_sign(pe: &mut Vec<u8>, pre_pad: usize, cert_len: usize) -> u64 {
    let mut cursor = Cursor::new(pe.as_slice());
    let (layout, _) = parse_pe_layout_reader(&mut cursor).expect("parse PE before signing");
    pe.resize(pe.len() + pre_pad, 0);
    let cert_offset = pe.len() as u64;
    let mut cert = vec![0xA5u8; cert_len];
    if cert.len() >= 8 {
        cert[0..4].copy_from_slice(&(cert_len as u32).to_le_bytes());
        cert[4..6].copy_from_slice(&0x0200u16.to_le_bytes());
        cert[6..8].copy_from_slice(&0x0002u16.to_le_bytes());
    }
    pe.extend_from_slice(&cert);
    let sec_off = layout.security_dir_offset.expect("security dir slot") as usize;
    pe[sec_off..sec_off + 4].copy_from_slice(&(cert_offset as u32).to_le_bytes());
    pe[sec_off + 4..sec_off + 8].copy_from_slice(&(cert_len as u32).to_le_bytes());
    let cs_off = layout.checksum_offset as usize;
    pe[cs_off..cs_off + 4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    cert_offset
}

#[cfg(unix)]
fn write_mock_signer(dir: &Path, log_path: &Path) -> String {
    let script = dir.join("mock-signer.sh");
    let body = concat!(
        "#!/bin/sh\n",
        "set -eu\n",
        "log=\"$1\"\n",
        "target=\"$2\"\n",
        "printf '%s|%s\\n' \"$target\" \"$RUNE_SIGN_TARGET\" >> \"$log\"\n",
        "case \"$target\" in\n",
        "  *-setup.exe) ;;\n",
        "  *) printf 'SIGNED-INNER-STAGE1' >> \"$target\" ;;\n",
        "esac\n",
    );
    fs::write(&script, body).expect("write unix mock signer");
    crate::bundle::archive::set_executable_permissions(&script).expect("chmod mock signer");
    format!("'{}' '{}' {{file}}", script.display(), log_path.display())
}

#[cfg(windows)]
fn write_mock_signer(dir: &Path, log_path: &Path) -> String {
    let script = dir.join("mock-signer.cmd");
    let body = concat!(
        "@echo off\r\n",
        "setlocal\r\n",
        "set \"LOG=%~1\"\r\n",
        "set \"TARGET=%~2\"\r\n",
        ">>\"%LOG%\" echo %TARGET%^|%RUNE_SIGN_TARGET%\r\n",
        "if errorlevel 1 exit /b 1\r\n",
        "if /I \"%TARGET:~-10%\"==\"-setup.exe\" exit /b 0\r\n",
        "set \"BEFORE=\"\r\n",
        "for %%I in (\"%TARGET%\") do set \"BEFORE=%%~zI\"\r\n",
        "if not defined BEFORE exit /b 1\r\n",
        "<nul set /p \"=SIGNED-INNER-STAGE1\">>\"%TARGET%\"\r\n",
        "set \"AFTER=\"\r\n",
        "for %%I in (\"%TARGET%\") do set \"AFTER=%%~zI\"\r\n",
        "if not defined AFTER exit /b 1\r\n",
        "set /a \"DELTA=AFTER-BEFORE\"\r\n",
        // `set /p` reading from `nul` leaves `ERRORLEVEL=1` at EOF even after writing its prompt,
        // so verify the exact 19-byte append instead of masking write failures unconditionally.
        "if not \"%DELTA%\"==\"19\" exit /b 1\r\n",
        "exit /b 0\r\n",
    );
    fs::write(&script, body).expect("write windows mock signer");
    format!("\"{}\" \"{}\" {{file}}", script.display(), log_path.display())
}

#[test]
fn cli_parses_win_setup_format_shortcut_basename_and_target_keys() {
    let help = help_text(Some("bundle"));
    assert!(help.contains("win-setup"));
    assert!(help.contains("--shortcut-basename"));
    assert!(help.contains("WINDOWS_SIGN_TOOL"));
    assert!(help.contains("WINDOWS_SIGN_CMD"));

    let cmd = parse(&svec(&[
        "rune",
        "bundle",
        "--target",
        "x86_64-pc-windows-msvc",
        "--format",
        "win-dir,win-zip,win-setup",
        "--shortcut-basename",
        "Orbit Dev",
    ]))
    .expect("parse bundle args");

    match cmd {
        Command::Bundle(a) => {
            assert_eq!(
                a.formats,
                vec![
                    BundleFormat::WinDir,
                    BundleFormat::WinZip,
                    BundleFormat::WinSetup
                ]
            );
            assert_eq!(a.shortcut_basename.as_deref(), Some("Orbit Dev"));
        }
        other => panic!("expected Command::Bundle, got {other:?}"),
    }

    assert_eq!(
        BundleFormat::WinSetup.target_key(BundleArch::X86_64).as_deref(),
        Some("windows-x64-setup")
    );
    assert_eq!(
        BundleFormat::WinSetup.target_key(BundleArch::Aarch64).as_deref(),
        Some("windows-arm64-setup")
    );
    assert_eq!(
        BundleFormat::WinZip.target_key(BundleArch::X86_64).as_deref(),
        Some("windows-x86_64")
    );
    assert_eq!(
        BundleFormat::WinZip.target_key(BundleArch::Aarch64).as_deref(),
        Some("windows-aarch64")
    );
    assert_eq!(
        BundleFormat::Msix.target_key(BundleArch::X86_64).as_deref(),
        Some("windows-x86_64-msix")
    );
    assert_eq!(
        BundleFormat::AppZip.target_key(BundleArch::Aarch64).as_deref(),
        Some("darwin-aarch64")
    );
    assert_eq!(
        BundleFormat::AppImage.target_key(BundleArch::X86_64).as_deref(),
        Some("linux-x64-appimage")
    );
    assert_eq!(
        BundleFormat::AppImage.target_key(BundleArch::Aarch64).as_deref(),
        Some("linux-arm64-appimage")
    );
    assert_eq!(BundleFormat::WinDir.target_key(BundleArch::X86_64), None);
    assert_eq!(BundleFormat::App.target_key(BundleArch::Aarch64), None);
    assert_eq!(BundleFormat::LinuxDir.target_key(BundleArch::X86_64), None);
}

#[test]
fn win_setup_overlay_roundtrips_pe32_pe32_plus_strip_and_post_sign_cert() {
    let td = TempDir::new("overlay-roundtrip");
    write_test_project(
        td.path(),
        r#"[package]
name = "orbit"
version = "2.4.0"

[package.metadata.rune.bundle]
shortcut_basename = "Orbit From Cargo"
"#,
        Some("[bundle]\nshortcut_basename = \"Orbit Studio\"\n"),
    );

    let extra_res = td.path().join("README.txt");
    fs::write(&extra_res, b"hello from win-setup payload\n").unwrap();

    for (pe32_plus, target_triple, expected_target_key, expected_file) in [
        (
            true,
            "x86_64-pc-windows-msvc",
            "windows-x64-setup",
            "orbit-windows-x86_64-setup.exe",
        ),
        (
            false,
            "aarch64-pc-windows-msvc",
            "windows-arm64-setup",
            "orbit-windows-aarch64-setup.exe",
        ),
    ] {
        // Odd body length exercises 8-byte alignment padding; pre-sign the launcher to verify
        // `strip_pe_cert_table` cleans any pre-existing Authenticode certificate before overlay.
        let mut launcher = make_minimal_pe(pe32_plus, 137, true);
        assert!(has_win_install_marker(&launcher));
        let unsigned_launcher_len = launcher.len();
        simulate_authenticode_sign(&mut launcher, 0, 384);
        assert!(launcher.len() > unsigned_launcher_len);

        let bin_path = td.path().join(format!("orbit-{pe32_plus}.exe"));
        fs::write(&bin_path, &launcher).unwrap();

        let out_dir = td.path().join(format!("out-{pe32_plus}"));
        let cfg = resolve_bundle_config_with_env(
            &BundleArgs {
                target: Some(target_triple.to_string()),
                bin: Some("orbit".to_string()),
                bin_path: Some(bin_path.clone()),
                out_dir: Some(out_dir.clone()),
                name: Some("Orbit Studio".to_string()),
                id: Some("com.acme.orbit".to_string()),
                publisher: Some("CN=Acme Corp, O=Acme".to_string()),
                schemes: vec!["orbit".to_string(), "orbit-beta".to_string()],
                file_types: vec![
                    "orb:application/x-orbit:com.acme.orbit.doc:Editor".to_string(),
                ],
                resources: vec![format!("{}:docs/README.txt", extra_res.display())],
                formats: vec![BundleFormat::WinSetup],
                ..BundleArgs::default()
            },
            td.path(),
            &BundleEnv::default(),
        )
        .expect("resolve config");

        let receipt =
            execute_bundle_for_host(&cfg, BundleTargetOs::Linux).expect("build win-setup on linux");
        assert!(!receipt.signed);
        assert_eq!(receipt.artifacts.len(), 1);
        let art = &receipt.artifacts[0];
        assert_eq!(art.format, BundleFormat::WinSetup);
        assert_eq!(art.path, out_dir.join(expected_file));
        assert_eq!(art.target_key.as_deref(), Some(expected_target_key));
        assert!(art.sha256.is_some());

        // Producer-to-consumer check: ingest the emitted `<stem>.bundle.json` directly through
        // `rune-update`'s real `load_bundle_receipt` consumer and assert exact `TargetArtifactInput`.
        let rpath = receipt_path(&cfg);
        let ingested = load_bundle_receipt(&rpath, Some("https://releases.acme.test/stable"))
            .expect("rune-update must ingest emitted bundle.json");
        assert_eq!(ingested.receipt.schema, 1);
        assert_eq!(ingested.receipt.app_id, "com.acme.orbit");
        assert_eq!(ingested.receipt.version, "2.4.0");
        assert_eq!(ingested.targets.len(), 1);
        assert_eq!(ingested.targets[0].target_key, expected_target_key);
        assert_eq!(
            ingested.targets[0].url,
            format!("https://releases.acme.test/stable/{expected_file}")
        );
        assert_eq!(ingested.targets[0].size, art.bytes);
        assert_eq!(
            ingested.targets[0].checksum.to_hex(),
            art.sha256.as_deref().unwrap()
        );
        let receipt_json =
            rune_json::parse_owned(&fs::read_to_string(&rpath).unwrap()).unwrap();
        let art_obj = receipt_json.get("artifacts").and_then(|v| v.index(0)).expect("artifact object");
        assert!(art_obj.is_object() && art_obj.get("update_target").is_none());

        // Verify unsigned overlay layout, 8-byte alignment, footer magic, SetupMeta, and ZIP contents.
        let setup_bytes = fs::read(&art.path).unwrap();
        assert_eq!(setup_bytes.len() % 8, 0, "setup.exe must end 8-byte aligned");
        assert_eq!(
            &setup_bytes[setup_bytes.len() - OVERLAY_FOOTER_SIZE
                ..setup_bytes.len() - OVERLAY_FOOTER_SIZE + 16],
            &OVERLAY_MAGIC
        );

        let parsed = read_setup_overlay(&setup_bytes)
            .expect("parse unsigned setup overlay")
            .expect("overlay present");
        assert_eq!(parsed.overlay_end, setup_bytes.len() as u64);
        assert_eq!(parsed.footer.payload_offset % 8, 0);
        assert_eq!(parsed.footer.meta_offset % 8, 0);
        assert_eq!(
            parsed.footer.payload_offset as usize,
            (unsigned_launcher_len + 7) & !7,
            "pre-existing WIN_CERTIFICATE must be stripped from launcher base before overlay"
        );
        let meta_str = |k: &str| parsed.meta.get(k).and_then(rune_json::Value::as_str);
        assert_eq!(meta_str("name"), Some("Orbit Studio"));
        assert_eq!(meta_str("shortcut_basename"), Some("Orbit Studio"));
        assert_eq!(meta_str("app_id"), Some("com.acme.orbit"));
        assert_eq!(meta_str("version"), Some("2.4.0"));
        assert_eq!(meta_str("exe"), Some("orbit.exe"));
        assert_eq!(meta_str("publisher"), Some("Acme Corp"));
        assert_eq!(meta_str("scheme"), Some("orbit"));
        assert_eq!(parsed.meta.get("extra_schemes"), Some(&crate::json::json!(["orbit-beta"])));
        assert_eq!(meta_str("payload_format"), Some("zip"));
        let ft0 = parsed.meta.get("file_types").and_then(|v| v.index(0)).expect("file_types[0]");
        assert_eq!(ft0.get("ext").and_then(rune_json::Value::as_str), Some("orb"));
        assert_eq!(ft0.get("mime").and_then(rune_json::Value::as_str), Some("application/x-orbit"));
        assert_eq!(ft0.get("prog_id").and_then(rune_json::Value::as_str), Some("com.acme.orbit.doc"));
        assert_eq!(ft0.get("role").and_then(rune_json::Value::as_str), Some("Editor"));

        let payload_slice = &setup_bytes[parsed.footer.payload_offset as usize
            ..(parsed.footer.payload_offset + parsed.footer.payload_len) as usize];
        assert_eq!(sha256(payload_slice), parsed.footer.payload_sha256);
        let zip_entries = read_zip_entries(payload_slice).expect("read ZIP payload");
        let names: Vec<&str> = zip_entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["docs/README.txt", "orbit.exe"]);
        assert_eq!(
            read_zip_entry_data(payload_slice, &zip_entries[0].name).unwrap(),
            b"hello from win-setup payload\n"
        );

        // Cross-crate binary parity: verify `rune-update`'s real `read_overlay_from_bytes`
        // parses our unsigned setup executable and decodes `SetupMeta` identically.
        let upd_unsigned = read_overlay_from_bytes(&setup_bytes)
            .expect("rune-update parse unsigned overlay")
            .expect("rune-update overlay present");
        assert_eq!(upd_unsigned.meta.app_id, "com.acme.orbit");
        assert_eq!(upd_unsigned.meta.shortcut_basename.as_deref(), Some("Orbit Studio"));
        assert_eq!(upd_unsigned.meta.scheme, "orbit");
        assert_eq!(upd_unsigned.meta.extra_schemes, vec!["orbit-beta".to_string()]);
        assert_eq!(upd_unsigned.meta.file_types.len(), 1);
        assert_eq!(upd_unsigned.meta.file_types[0].prog_id, "com.acme.orbit.doc");

        // Simulate post-overlay Authenticode signing (both 0-byte and 4-byte padded certs).
        for pre_pad in [0usize, 4usize] {
            let mut signed = setup_bytes.clone();
            let cert_offset = simulate_authenticode_sign(&mut signed, pre_pad, 512);
            let signed_parsed = read_setup_overlay(&signed)
                .expect("parse signed setup overlay")
                .expect("signed overlay present");
            assert_eq!(signed_parsed.overlay_end, cert_offset);
            assert_eq!(signed_parsed.footer, parsed.footer);
            assert_eq!(signed_parsed.meta, parsed.meta);
            let upd_signed = read_overlay_from_bytes(&signed)
                .expect("rune-update parse signed overlay")
                .expect("rune-update signed overlay present");
            assert_eq!(upd_signed.overlay_end, cert_offset);
            assert_eq!(upd_signed.footer.payload_sha256, parsed.footer.payload_sha256);

            // Stripping the simulated post-overlay WIN_CERTIFICATE restores the exact length.
            let mut stripped = signed.clone();
            assert!(strip_pe_cert_table(&mut stripped).expect("strip post-overlay cert"));
            assert_eq!(stripped.len(), setup_bytes.len() + pre_pad);
            assert!(!strip_pe_cert_table(&mut stripped).expect("idempotent strip"));
        }

        // Tampering a single payload byte fails SHA-256 verification.
        let mut tampered = setup_bytes.clone();
        tampered[parsed.footer.payload_offset as usize] ^= 0xFF;
        assert!(read_setup_overlay(&tampered).is_err());
    }
}

#[test]
fn win_setup_handles_missing_marker_warning_and_rejects_non_pe_and_trailing_junk() {
    let td = TempDir::new("marker-and-errors");
    write_test_project(
        td.path(),
        "[package]\nname = \"probe\"\nversion = \"1.0.0\"\n",
        None,
    );

    // Valid PE without `RNWININSTALL_V1` marker still succeeds for `--bin-path` test packaging.
    let markerless = make_minimal_pe(true, 99, false);
    assert!(!has_win_install_marker(&markerless));
    let bin_ok = td.path().join("probe.exe");
    fs::write(&bin_ok, &markerless).unwrap();

    let cfg_ok = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            bin_path: Some(bin_ok.clone()),
            out_dir: Some(td.path().join("out-ok")),
            formats: vec![BundleFormat::WinSetup],
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    let receipt = execute_bundle_for_host(&cfg_ok, BundleTargetOs::Linux).unwrap();
    let setup_artifact = &receipt.artifacts[0].path;
    assert!(setup_artifact.is_file());
    let warning = missing_win_install_marker_warning(&bin_ok, setup_artifact);
    let setup_name = setup_artifact.file_name().unwrap().to_str().unwrap();
    assert!(warning.contains("RNWININSTALL_V1"), "{warning}");
    assert!(warning.contains("`rune-update`") && warning.contains("`win-install`"), "{warning}");
    assert!(warning.contains("rune_update::win_install::run_if_asked_with_product"), "{warning}");
    assert!(warning.contains(setup_name), "{warning}");
    assert!(!warning.contains("maybe_run_cli"), "{warning}");
    #[cfg(windows)]
    let _entry_point_exists =
        || rune_update::win_install::run_if_asked_with_product(|| None, || None);

    // Non-PE binary is rejected cleanly.
    let bad_bin = td.path().join("not-a-pe.exe");
    fs::write(&bad_bin, b"not a valid PE file").unwrap();
    let cfg_bad = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            bin_path: Some(bad_bin),
            out_dir: Some(td.path().join("out-bad")),
            formats: vec![BundleFormat::WinSetup],
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .unwrap();
    let err = execute_bundle_for_host(&cfg_bad, BundleTargetOs::Linux).unwrap_err();
    assert!(err.message.contains("PE") || err.message.contains("MZ"));

    // Non-zero bytes after WIN_CERTIFICATE are rejected by `strip_pe_cert_table`.
    let mut junk = make_minimal_pe(true, 64, true);
    simulate_authenticode_sign(&mut junk, 0, 128);
    junk.push(0x42);
    assert!(strip_pe_cert_table(&mut junk).is_err());

    // `append_setup_overlay` rejects empty payload and empty metadata.
    let mut pe = make_minimal_pe(true, 64, true);
    assert!(append_setup_overlay(&mut pe, b"", b"{}").is_err());
    assert!(append_setup_overlay(&mut pe, b"zip", b"").is_err());
}

#[test]
fn windows_sign_command_builders_cover_signtool_osslsigncode_jsign_and_custom_cmd() {
    let pfx = WindowsSignMethod::Pfx {
        pfx_path: PathBuf::from("certs/release.pfx"),
        has_password: true,
        timestamp_url: "http://ts.example".to_string(),
    };
    let sha1 = WindowsSignMethod::Sha1Thumbprint {
        sha1: "DEADBEEF".to_string(),
        timestamp_url: "http://ts.example".to_string(),
    };

    // signtool
    let st = build_signtool_command(Path::new("dist/app.exe"), &pfx, Some("pw"));
    assert_eq!(st.program, "signtool");
    assert!(st.args.windows(2).any(|w| w == ["/f", "certs/release.pfx"]));
    assert!(st.args.windows(2).any(|w| w == ["/p", "pw"]));
    assert_eq!(st.args.last().map(String::as_str), Some("dist/app.exe"));

    // osslsigncode staging path + args
    let target = Path::new("dist/app-windows-x86_64-setup.exe");
    let staged = staged_unsigned_path(target);
    assert_eq!(staged, PathBuf::from("dist/app-windows-x86_64-setup.exe.unsigned"));
    let ossl = build_osslsigncode_command(&staged, target, &pfx, Some("pw")).unwrap();
    assert_eq!(ossl.program, "osslsigncode");
    assert_eq!(
        ossl.args,
        vec![
            "sign",
            "-pkcs12",
            "certs/release.pfx",
            "-pass",
            "pw",
            "-h",
            "sha256",
            "-ts",
            "http://ts.example",
            "-in",
            "dist/app-windows-x86_64-setup.exe.unsigned",
            "-out",
            "dist/app-windows-x86_64-setup.exe",
        ]
    );
    assert!(build_osslsigncode_command(&staged, target, &sha1, None).is_err());

    // jsign args
    let js = build_jsign_command(target, &pfx, Some("pw")).unwrap();
    assert_eq!(js.program, "jsign");
    assert_eq!(
        js.args,
        vec![
            "--keystore",
            "certs/release.pfx",
            "--storetype",
            "PKCS12",
            "--storepass",
            "pw",
            "--alg",
            "SHA-256",
            "--tsaurl",
            "http://ts.example",
            "--tsmode",
            "RFC3161",
            "dist/app-windows-x86_64-setup.exe",
        ]
    );
    assert!(build_jsign_command(target, &sha1, None).is_err());

    // WINDOWS_SIGN_CMD: `{file}` substitution, inline `--target={file}`, appended target,
    // quoted Windows paths with backslashes, and error handling.
    let c1 = build_custom_sign_command(
        "my-signer --alg sha256 --in={file} --flag \"hello \\\"world\\\"\"",
        Path::new("/tmp/app.exe"),
    )
    .unwrap();
    assert_eq!(c1.program, "my-signer");
    assert_eq!(
        c1.args,
        vec!["--alg", "sha256", "--in=/tmp/app.exe", "--flag", "hello \"world\""]
    );

    let c2 = build_custom_sign_command(
        "\"C:\\Program Files\\Sign\\signer.exe\" --sha256",
        Path::new("C:\\out\\app.exe"),
    )
    .unwrap();
    assert_eq!(c2.program, "C:\\Program Files\\Sign\\signer.exe");
    assert_eq!(c2.args, vec!["--sha256", "C:\\out\\app.exe"]);

    assert!(parse_command_template("   ").is_err());
    assert!(parse_command_template("signer \"unterminated").is_err());
    assert_eq!(WindowsSignTool::parse("osslsigncode").unwrap(), WindowsSignTool::Osslsigncode);
    assert_eq!(WindowsSignTool::parse("JSIGN").unwrap(), WindowsSignTool::Jsign);
    assert!(WindowsSignTool::parse("unknown-tool").is_err());

    // Tool/host validation: signtool still requires Windows host.
    let err = sign_windows_file(
        target,
        &pfx,
        WindowsSignTool::Signtool,
        None,
        BundleTargetOs::Linux,
    )
    .unwrap_err();
    assert!(err.message.contains("signtool"));
    assert!(err.message.contains("WINDOWS_SIGN_TOOL"));

    // Resolve tool + incompatible SHA1 with osslsigncode fails early (including in dry-run).
    let td = TempDir::new("sign-resolve");
    write_test_project(td.path(), "[package]\nname = \"demo\"\nversion = \"1.0.0\"\n", None);
    let bad_env = BundleEnv {
        windows_sign_tool: Some("osslsigncode".to_string()),
        windows_sign_sha1: Some("DEADBEEF".to_string()),
        ..BundleEnv::default()
    };
    let bad_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            formats: vec![BundleFormat::WinSetup],
            dry_run: true,
            ..BundleArgs::default()
        },
        td.path(),
        &bad_env,
    )
    .unwrap();
    assert_eq!(resolve_windows_sign_tool(&bad_cfg).unwrap(), WindowsSignTool::Osslsigncode);
    assert!(resolve_windows_sign_method(&bad_cfg).is_err());
}

#[test]
fn mock_signer_executes_two_stage_signing_order_on_simulated_linux_host() {
    let td = TempDir::new("two-stage-sign");
    write_test_project(
        td.path(),
        "[package]\nname = \"orbit\"\nversion = \"3.0.0\"\n",
        None,
    );

    let launcher = make_minimal_pe(true, 160, true);
    let bin_path = td.path().join("orbit.exe");
    fs::write(&bin_path, &launcher).unwrap();

    let dll_path = td.path().join("companion.dll");
    fs::write(&dll_path, b"MZ-FAKE-DLL-PAYLOAD").unwrap();

    let sign_log = td.path().join("sign.log");
    let sign_cmd = write_mock_signer(td.path(), &sign_log);

    let out_dir = td.path().join("out");
    let env = BundleEnv {
        windows_sign_cmd: Some(sign_cmd),
        ..BundleEnv::default()
    };
    let cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            bin_path: Some(bin_path),
            out_dir: Some(out_dir.clone()),
            name: Some("Orbit".to_string()),
            id: Some("com.acme.orbit".to_string()),
            resources: vec![format!("{}:companion.dll", dll_path.display())],
            formats: vec![BundleFormat::WinDir, BundleFormat::WinSetup],
            ..BundleArgs::default()
        },
        td.path(),
        &env,
    )
    .unwrap();

    // Simulate Linux CI host — `WINDOWS_SIGN_CMD` must NOT hit a Windows-only host block.
    let receipt = execute_bundle_for_host(&cfg, BundleTargetOs::Linux)
        .expect("cross-OS two-stage signing must succeed");
    assert!(receipt.signed);
    assert_eq!(receipt.artifacts.len(), 2);

    let win_dir = out_dir.join("orbit-windows-x86_64");
    let expected_stage1 = collect_win_dir_sign_targets(&win_dir, "orbit.exe").unwrap();
    assert_eq!(
        expected_stage1,
        vec![win_dir.join("orbit.exe"), win_dir.join("companion.dll")]
    );

    let setup_path = out_dir.join("orbit-windows-x86_64-setup.exe");
    let log_text = fs::read_to_string(&sign_log).expect("read sign log");
    let log_lines: Vec<&str> = log_text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    assert_eq!(log_lines.len(), 3, "expected 3 signing calls: {log_lines:?}");

    let expected_targets = [
        win_dir.join("orbit.exe"),
        win_dir.join("companion.dll"),
        setup_path.clone(),
    ];
    for (idx, (line, expected_path)) in log_lines.iter().zip(expected_targets.iter()).enumerate() {
        let (arg_path, env_path) = line
            .split_once('|')
            .unwrap_or_else(|| panic!("malformed log line {idx}: {line:?}"));
        let expected_str = expected_path.to_string_lossy();
        assert_eq!(arg_path, expected_str.as_ref(), "stage {idx} argv mismatch");
        assert_eq!(
            env_path,
            expected_str.as_ref(),
            "stage {idx} RUNE_SIGN_TARGET mismatch"
        );
    }

    // Verify the ZIP payload inside setup.exe contains the Stage-1 signed inner exe and dll,
    // while the outer setup.exe launcher prefix came from the fresh unsigned base binary.
    let setup_bytes = fs::read(&setup_path).unwrap();
    let parsed = read_setup_overlay(&setup_bytes)
        .expect("parse signed setup overlay")
        .expect("overlay present");
    assert!(
        !setup_bytes[..parsed.footer.payload_offset as usize]
            .windows(b"SIGNED-INNER-STAGE1".len())
            .any(|w| w == b"SIGNED-INNER-STAGE1"),
        "launcher prefix must come from fresh base binary, not Stage-1 signed inner exe"
    );

    let payload = &setup_bytes[parsed.footer.payload_offset as usize
        ..(parsed.footer.payload_offset + parsed.footer.payload_len) as usize];
    let entries = read_zip_entries(payload).unwrap();
    let inner_exe = entries.iter().find(|e| e.name == "orbit.exe").unwrap();
    let inner_dll = entries.iter().find(|e| e.name == "companion.dll").unwrap();
    let inner_exe_bytes = read_zip_entry_data(payload, &inner_exe.name).unwrap();
    let inner_dll_bytes = read_zip_entry_data(payload, &inner_dll.name).unwrap();
    assert!(
        inner_exe_bytes.ends_with(b"SIGNED-INNER-STAGE1"),
        "inner exe inside win-setup ZIP must be signed in Stage 1 before overlay packing"
    );
    assert!(
        inner_dll_bytes.ends_with(b"SIGNED-INNER-STAGE1"),
        "inner dll inside win-setup ZIP must be signed in Stage 1 before overlay packing"
    );

    // Dry-run also succeeds on simulated Linux host with WINDOWS_SIGN_CMD and records signed=true.
    let dry_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("aarch64-pc-windows-msvc".to_string()),
            out_dir: Some(td.path().join("dry-out")),
            formats: vec![BundleFormat::WinSetup],
            dry_run: true,
            ..BundleArgs::default()
        },
        td.path(),
        &env,
    )
    .unwrap();
    let dry_receipt = execute_bundle_for_host(&dry_cfg, BundleTargetOs::Linux).unwrap();
    assert!(dry_receipt.signed);
    assert_eq!(
        dry_receipt.artifacts[0].target_key.as_deref(),
        Some("windows-arm64-setup")
    );
}

#[test]
fn win_setup_enforces_updater_zip_entry_and_byte_limits() {
    // Boundary pass: exact entry count, exact 1 GiB single entry, and exact 2 GiB total.
    let names: Vec<String> = (0..=MAX_SETUP_ZIP_ENTRIES).map(|i| format!("f{i}.bin")).collect();
    assert!(
        validate_setup_archive_limits(names[..MAX_SETUP_ZIP_ENTRIES].iter().map(|s| (s.as_str(), 1)))
            .is_ok()
    );
    assert!(
        validate_setup_archive_limits([
            ("part1.bin", MAX_SETUP_ZIP_ENTRY_BYTES),
            ("part2.bin", MAX_SETUP_ZIP_ENTRY_BYTES),
        ])
        .is_ok()
    );

    // Over 32,768 entries fails clearly.
    let err = validate_setup_archive_limits(names.iter().map(|s| (s.as_str(), 1))).unwrap_err();
    assert!(err.message.contains("32768"), "unexpected error: {}", err.message);

    // Over 1 GiB single entry fails clearly.
    let err = validate_setup_archive_limits([("huge.dll", MAX_SETUP_ZIP_ENTRY_BYTES + 1)])
        .unwrap_err();
    assert!(err.message.contains("huge.dll"), "unexpected error: {}", err.message);

    // Over 2 GiB total across multiple valid-sized entries fails clearly.
    let third = (MAX_SETUP_ZIP_TOTAL_BYTES / 3) + 1;
    let err = validate_setup_archive_limits([
        ("chunk1.pak", third),
        ("chunk2.pak", third),
        ("chunk3.pak", third),
    ])
    .unwrap_err();
    assert!(
        err.message.contains("total uncompressed size"),
        "unexpected error: {}",
        err.message
    );

    // Serialized ZIP archive ceiling (2 GiB) rejects empty and oversized payloads.
    assert!(validate_overlay_payload_len(1).is_ok());
    assert!(validate_overlay_payload_len(MAX_OVERLAY_PAYLOAD_BYTES).is_ok());
    assert!(validate_overlay_payload_len(0).is_err());
    let err = validate_overlay_payload_len(MAX_OVERLAY_PAYLOAD_BYTES + 1).unwrap_err();
    assert!(
        err.message.contains("maximum overlay archive size"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn apple_signing_identity_never_overrides_or_breaks_windows_signing() {
    let td = TempDir::new("apple-win-isolation");
    write_test_project(
        td.path(),
        r#"[package]
name = "orbit"
version = "1.0.0"

[package.metadata.rune.bundle]
sign_identity = "Developer ID Application: Acme (TEAM123)"
"#,
        None,
    );

    // 1. Apple identity in TOML + env alongside Windows PFX + osslsigncode resolves PFX cleanly.
    let ossl_env = BundleEnv {
        apple_sign_identity: Some("Developer ID Application: Acme (ENV)".to_string()),
        windows_sign_tool: Some("osslsigncode".to_string()),
        windows_sign_pfx: Some(PathBuf::from("certs/win.pfx")),
        windows_sign_pfx_pass: Some("secret".to_string()),
        ..BundleEnv::default()
    };
    let ossl_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            formats: vec![BundleFormat::WinSetup],
            dry_run: true,
            ..BundleArgs::default()
        },
        td.path(),
        &ossl_env,
    )
    .unwrap();
    assert!(matches!(
        resolve_windows_sign_method(&ossl_cfg).unwrap(),
        Some(WindowsSignMethod::Pfx { ref pfx_path, has_password: true, .. })
            if pfx_path == Path::new("certs/win.pfx")
    ));

    // 2. Same isolation holds for jsign and WINDOWS_SIGN_CMD.
    let jsign_env = BundleEnv {
        apple_sign_identity: Some("Developer ID Application: Acme (ENV)".to_string()),
        windows_sign_tool: Some("jsign".to_string()),
        windows_sign_pfx: Some(PathBuf::from("certs/win.pfx")),
        ..BundleEnv::default()
    };
    let jsign_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            formats: vec![BundleFormat::WinSetup],
            dry_run: true,
            ..BundleArgs::default()
        },
        td.path(),
        &jsign_env,
    )
    .unwrap();
    assert!(matches!(
        resolve_windows_sign_method(&jsign_cfg).unwrap(),
        Some(WindowsSignMethod::Pfx { .. })
    ));

    // 3. With ONLY Apple signing identity set and no Windows credentials, Windows stays unsigned
    //    (and `--sign` fails rather than passing the Apple identity as a Windows SHA1 thumbprint).
    let apple_only_env = BundleEnv {
        apple_sign_identity: Some("Developer ID Application: Acme (ENV)".to_string()),
        ..BundleEnv::default()
    };
    let unsigned_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            formats: vec![BundleFormat::WinSetup],
            dry_run: true,
            ..BundleArgs::default()
        },
        td.path(),
        &apple_only_env,
    )
    .unwrap();
    assert_eq!(resolve_windows_sign_method(&unsigned_cfg).unwrap(), None);

    let require_sign_cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            formats: vec![BundleFormat::WinSetup],
            sign: true,
            dry_run: true,
            ..BundleArgs::default()
        },
        td.path(),
        &apple_only_env,
    )
    .unwrap();
    assert!(resolve_windows_sign_method(&require_sign_cfg).is_err());
}

#[test]
fn pe_layout_counts_section_headers_and_rejects_overlap_and_truncation() {
    let section_count: usize = 3;
    let section_bytes = section_count * 40;
    for pe32_plus in [false, true] {
        let opt_end = (0x80 + 24 + if pe32_plus { 240 } else { 224 }) as u64;
        let mut pe = make_minimal_pe(pe32_plus, section_bytes + 64, true);
        pe[0x80 + 6..0x80 + 8].copy_from_slice(&(section_count as u16).to_le_bytes());

        let (layout, file_len) =
            parse_pe_layout_reader(&mut Cursor::new(pe.as_slice())).expect("parse PE with sections");
        assert_eq!(layout.headers_end, opt_end + section_bytes as u64);
        assert_eq!(file_len, pe.len() as u64);

        let mut bad_cert = pe.clone();
        let sec_off = layout.security_dir_offset.expect("security dir slot") as usize;
        bad_cert[sec_off..sec_off + 4].copy_from_slice(&((opt_end + 40) as u32).to_le_bytes());
        bad_cert[sec_off + 4..sec_off + 8].copy_from_slice(&16u32.to_le_bytes());
        let cert_err = strip_pe_cert_table(&mut bad_cert).unwrap_err();
        assert!(cert_err.message.contains("overlaps PE headers"), "got: {}", cert_err.message);

        let mut bad_overlay = pe.clone();
        let mut footer = append_setup_overlay(&mut bad_overlay, b"PK\x05\x06", b"{}").unwrap();
        footer.payload_offset = opt_end;
        let fstart = bad_overlay.len() - OVERLAY_FOOTER_SIZE;
        bad_overlay[fstart..].copy_from_slice(&footer.to_bytes());
        let overlay_err = read_setup_overlay(&bad_overlay).unwrap_err();
        assert!(overlay_err.message.contains("overlap PE headers"), "got: {}", overlay_err.message);

        let mut exact = make_minimal_pe(pe32_plus, section_bytes, false);
        exact[0x80 + 6..0x80 + 8].copy_from_slice(&(section_count as u16).to_le_bytes());
        let (exact_layout, exact_len) =
            parse_pe_layout_reader(&mut Cursor::new(exact.as_slice())).expect("exact EOF sections");
        assert_eq!(exact_layout.headers_end, exact_len);

        let mut truncated = make_minimal_pe(pe32_plus, section_bytes - 1, false);
        truncated[0x80 + 6..0x80 + 8].copy_from_slice(&(section_count as u16).to_le_bytes());
        let trunc_err = parse_pe_layout_reader(&mut Cursor::new(truncated.as_slice())).unwrap_err();
        assert_eq!(trunc_err.message, "PE section table extends past EOF");
    }
}

#[test]
fn win_setup_rejects_invalid_windows_paths_and_case_folded_collisions() {
    let valid = [
        "app.exe", "Sub/a.txt", "SUB/b.txt", "sub2/a.txt", ".hidden", "com10.bin", "console.txt",
        "caf\u{00e9}.txt", "\u{0130}.txt", "i\u{0307}.txt", "\u{00df}.txt", "ss.txt",
    ];
    assert!(validate_setup_archive_limits(valid.into_iter().map(|p| (p, 1))).is_ok());

    let bad = [
        "", "/", "/a", "a/", "a//b", ".", "..", "a/./b", "a/../b", "a\0b", "a\nb", "a\x1fb",
        "a\x7fb", "a\u{0085}b", "a\\b", "C:/a", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b",
        "a|b", "a.", "a ", "dir./a", "dir /a", "CON", "prn.txt", "AUX", "nul.dat", "conin$",
        "ConOut$.log", "con .txt", "nul   .tar.gz", "COM0", "com9.dll", "lpt0", "LPT9",
        "com\u{00b9}", "LPT\u{00b2}.txt", "lpt\u{00b3} .bin", "dir/con .txt",
    ];
    for p in bad {
        assert!(validate_setup_archive_limits([(p, 1)]).is_err(), "expected rejection for {p:?}");
    }

    let collisions = [
        ("a.txt", "a.txt"),
        ("Assets/Logo.png", "assets/logo.png"),
        ("Caf\u{00e9}.dll", "CAF\u{00c9}.dll"),
        ("dir/\u{00e4}.bin", "DIR/\u{00c4}.bin"),
        ("\u{03a9}.dat", "\u{03c9}.dat"),
        ("sub", "sub/a.txt"),
        ("sub/a.txt", "sub"),
        ("Sub", "SUB/a.txt"),
        ("CAF\u{00c9}", "caf\u{00e9}/a.txt"),
        ("a/b/c.txt", "A/B"),
    ];
    for (a, b) in collisions {
        assert!(
            validate_setup_archive_limits([(a, 1), (b, 1)]).is_err(),
            "expected collision for {a:?} vs {b:?}"
        );
    }
}
