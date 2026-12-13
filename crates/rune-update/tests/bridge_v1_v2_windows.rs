//! Windows `v1 <-> v2` mixed-version compatibility bridge suite (`R-02`, `R-03`, `R-07`, `R-11`,
//! `R-12`, `R-17`).
//!
//! Proves:
//! 1. Verbatim strict `v1` `apply.rs` argv parser + `desktop-thin` `link_staged` simulator accept
//!    `v2`'s emitted Windows `--apply-update` argv with zero extra flags before `--`.
//! 2. 3-field `v1` <-> 5-field `v2` `BundleId` serde wire compatibility.
//! 3. Version-verified legacy `v1` `rune.stagedBundle` promotion -> full 5-field DLL
//!    `rune.installedBundle` (rejecting mismatched DLL versions despite identical frozen `.exe`).
//! 4. Dual-read consumption of legacy `v1` `apply-failed.json` and `v2` `apply-error.json`.
//! 5. `beta` `build_channel` `--version` banner verification and dual-channel `install.json`.

#![cfg(all(windows, feature = "in-app"))]
#![forbid(unsafe_code)]

mod support;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rune_update::apply::{WindowsApplyArgs, build_windows_apply_argv};
use rune_update::model::BuildChannel;
use rune_update::store::{MemoryUpdateStore, StoreData, UpdateStore};
use rune_update::windows::bundle::BundleId;
use rune_update::windows::receipt::{self, APPLY_ERROR_FILE, LEGACY_APPLY_FAILED_FILE, Release};

/// Verbatim strict `v1` Windows `apply.rs` CLI parser: rejects ANY unknown flag before `--`.
#[derive(Default, Debug, PartialEq, Eq)]
struct StrictV1Args {
    wait: u32,
    root: PathBuf,
    staged: PathBuf,
    exe: String,
    version: String,
    sha256: String,
    updates: PathBuf,
    cwd: PathBuf,
    relaunch: bool,
    rest: Vec<OsString>,
}

fn parse_strict_v1(argv: &[OsString]) -> Option<StrictV1Args> {
    let mut it = argv.iter();
    if it.next()?.to_str()? != "--apply-update" {
        return None;
    }
    let mut a = StrictV1Args::default();
    while let Some(flag_os) = it.next() {
        match flag_os.to_str()? {
            "--wait" => a.wait = it.next()?.to_str()?.parse().ok()?,
            "--root" => a.root = PathBuf::from(it.next()?),
            "--staged" => a.staged = PathBuf::from(it.next()?),
            "--exe" => a.exe = it.next()?.to_str()?.to_owned(),
            "--version" => a.version = it.next()?.to_str()?.to_owned(),
            "--sha256" => a.sha256 = it.next()?.to_str()?.to_owned(),
            "--updates" => a.updates = PathBuf::from(it.next()?),
            "--cwd" => a.cwd = PathBuf::from(it.next()?),
            "--relaunch" => a.relaunch = true,
            "--" => {
                a.rest = it.cloned().collect();
                break;
            }
            // Strict v1 rejects any unknown flag before `--` with exit code 2!
            _ => return None,
        }
    }
    (!a.root.as_os_str().is_empty() && !a.staged.as_os_str().is_empty() && !a.exe.is_empty())
        .then_some(a)
}

/// Verbatim `apps/desktop-thin/src/main.rs` `link_staged` simulator.
fn desktop_thin_link_staged(argv: &[OsString], helper_dll: &Path, dll_name: &str) -> Option<()> {
    let mut it = argv.iter();
    if it.next()? != "--apply-update" {
        return None;
    }
    let mut own = it.take_while(|a| *a != "--");
    own.find(|a| *a == "--staged")?;
    let staged = PathBuf::from(own.next()?).join(dll_name);
    std::fs::remove_file(helper_dll).ok();
    std::fs::hard_link(&staged, helper_dll)
        .or_else(|_| std::fs::copy(&staged, helper_dll).map(|_| ()))
        .ok()
}

#[test]
fn v1_strict_apply_argv_parser_and_desktop_thin_link_staged_on_v2_emitted_argv() {
    let sandbox = support::unique_sandbox("bridge-win-argv");
    let staged_dir = sandbox.join("updates").join("ready-v2");
    std::fs::create_dir_all(&staged_dir).unwrap();
    let dll_name = "opencode-desktop.dll";
    std::fs::write(staged_dir.join(dll_name), b"MZ-v2-library").unwrap();

    for relaunch in [true, false] {
        let v2_args = WindowsApplyArgs {
            wait: 1234,
            root: sandbox.join("install"),
            staged: staged_dir.clone(),
            exe: "opencode-desktop.exe".to_owned(),
            version: "2.1.0-beta.1".to_owned(),
            sha256: "e".repeat(64),
            updates: sandbox.join("updates"),
            cwd: sandbox.clone(),
            relaunch,
            rest: vec![
                OsString::from("--staged"),
                OsString::from(r"C:\decoy\after\sep"),
            ],
        };
        let argv = build_windows_apply_argv(&v2_args);
        let parsed = parse_strict_v1(&argv).expect("strict v1 parser must accept v2 argv");
        assert_eq!(parsed.wait, 1234);
        assert_eq!(parsed.root, v2_args.root);
        assert_eq!(parsed.staged, v2_args.staged);
        assert_eq!(parsed.exe, v2_args.exe);
        assert_eq!(parsed.version, v2_args.version);
        assert_eq!(parsed.sha256, v2_args.sha256);
        assert_eq!(parsed.updates, v2_args.updates);
        assert_eq!(parsed.cwd, v2_args.cwd);
        assert_eq!(parsed.relaunch, relaunch);
        assert_eq!(parsed.rest, v2_args.rest);

        let helper_dll = sandbox
            .join("updates")
            .join(format!("opencode-update-helper-{relaunch}.dll"));
        std::fs::write(&helper_dll, b"MZ-stale-v1-library").unwrap();
        assert_eq!(
            desktop_thin_link_staged(&argv, &helper_dll, dll_name),
            Some(())
        );
        assert_eq!(std::fs::read(&helper_dll).unwrap(), b"MZ-v2-library");
    }

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn bundle_id_3_field_v1_and_5_field_v2_serde_roundtrip() {
    // 3-field v1 JSON without `dll_len` / `dll_sha256`.
    let v1_json = r#"{"file_id":"0000000000001234:abcd/0000000000001234:ef01","exe_len":65536,"exe_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
    let id: BundleId = serde_json::from_str(v1_json).expect("deserialize 3-field v1 BundleId");
    assert_eq!(id.dll_len, None);
    assert_eq!(id.dll_sha256, None);
    let re_ser = serde_json::to_string(&id).unwrap();
    assert!(
        !re_ser.contains("dll_len") && !re_ser.contains("dll_sha256"),
        "absent DLL fields must be omitted on serialization: {re_ser}"
    );

    // 5-field v2 JSON deserializes cleanly into both v2 `BundleId` and a strict 3-field v1 reader.
    let v2_id = BundleId {
        file_id: Some("vol:dir/vol:exe/vol:dll".to_owned()),
        exe_len: 65536,
        exe_sha256: "a".repeat(64),
        dll_len: Some(150_000_000),
        dll_sha256: Some("b".repeat(64)),
    };
    let v2_json = serde_json::to_string(&v2_id).unwrap();
    let rt: BundleId = serde_json::from_str(&v2_json).unwrap();
    assert_eq!(rt, v2_id);

    #[derive(serde::Deserialize)]
    struct LegacyV1BundleId {
        file_id: Option<String>,
        exe_len: u64,
        exe_sha256: String,
    }
    let v1_view: LegacyV1BundleId = serde_json::from_str(&v2_json).unwrap();
    assert_eq!(v1_view.file_id, v2_id.file_id);
    assert_eq!(v1_view.exe_len, v2_id.exe_len);
    assert_eq!(v1_view.exe_sha256, v2_id.exe_sha256);
}

#[cfg(feature = "test-hooks")]
#[test]
fn legacy_v1_staged_bundle_promotion_upgrades_to_full_dll_installed_bundle() {
    let sandbox = support::unique_sandbox("bridge-win-promo");
    let root = sandbox.join("OpenCode");
    std::fs::create_dir_all(&root).unwrap();

    let exe_name = "opencode-desktop.exe";
    let dll_name = "opencode-desktop.dll";
    std::fs::copy(
        env!("CARGO_BIN_EXE_rune-update-thin-probe"),
        root.join(exe_name),
    )
    .unwrap();

    // Patch probe_shim_dll.dll to PE ProductVersion = "2.3.0".
    let mut dll_bytes = std::fs::read(env!("RUNE_UPDATE_PROBE_SHIM_DLL")).unwrap();
    patch_utf16_slot(&mut dll_bytes, "0.0.1-probe-dll", "2.3.0", 32);
    std::fs::write(root.join(dll_name), &dll_bytes).unwrap();

    let (exe_len, exe_sha) = rune_update::windows::bundle::hash_file(&root.join(exe_name)).unwrap();

    // Case A: legacy 3-field v1 staged receipt claiming version "1.0.0" MUST NOT promote against
    // a thin bundle whose companion DLL is PE version "2.3.0" (frozen .exe bytes match, DLL doesn't).
    let wrong_rel = Release {
        version: "1.0.0".to_owned(),
        sha256: "1".repeat(64),
        bundle: BundleId {
            file_id: None,
            exe_len,
            exe_sha256: exe_sha.clone(),
            dll_len: None,
            dll_sha256: None,
        },
        dir: None,
    };
    let store = MemoryUpdateStore::new(StoreData {
        staged_bundle: Some(serde_json::to_value(&wrong_rel).unwrap()),
        ..StoreData::default()
    });
    assert!(
        receipt::at(&root, exe_name, Some(dll_name), &store).is_none(),
        "mismatched DLL PE version must block legacy v1 receipt promotion"
    );

    // Case B: legacy 3-field v1 staged receipt matching DLL PE version "2.3.0" promotes AND
    // upgrades `installed_bundle` to full 5-field DLL identity (with 3-segment file_id)!
    let right_rel = Release {
        version: "2.3.0".to_owned(),
        sha256: "2".repeat(64),
        bundle: BundleId {
            file_id: None,
            exe_len,
            exe_sha256: exe_sha,
            dll_len: None,
            dll_sha256: None,
        },
        dir: None,
    };
    let store2 = MemoryUpdateStore::new(StoreData {
        staged_bundle: Some(serde_json::to_value(&right_rel).unwrap()),
        ..StoreData::default()
    });
    let promoted = receipt::at(&root, exe_name, Some(dll_name), &store2)
        .expect("matching legacy v1 staged receipt must promote");
    assert_eq!(promoted.version, "2.3.0");
    assert_eq!(promoted.bundle.dll_len, Some(dll_bytes.len() as u64));
    assert!(promoted.bundle.dll_sha256.is_some());
    if let Some(ref fid) = promoted.bundle.file_id {
        assert_eq!(
            fid.split('/').count(),
            3,
            "promoted thin file_id must have 3 segments"
        );
    }

    let persisted = store2.load().unwrap();
    assert!(persisted.staged_bundle.is_none());
    assert!(persisted.installed_bundle.is_some());
    assert_eq!(
        persisted
            .installed_release
            .as_ref()
            .map(|r| r.version.as_str()),
        Some("2.3.0")
    );

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn legacy_v1_apply_failed_json_and_v2_apply_error_json_consumption() {
    let sandbox = support::unique_sandbox("bridge-win-err");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&updates).unwrap();

    // Legacy v1 `apply-failed.json` is consumed and deleted.
    let legacy = updates.join(LEGACY_APPLY_FAILED_FILE);
    std::fs::write(
        &legacy,
        r#"{"version":"2.5.0","error":"sharing violation"}"#,
    )
    .unwrap();
    let msg = receipt::take_apply_failure(&updates, "2.4.0", None)
        .expect("must consume legacy apply-failed.json");
    assert!(msg.contains("2.5.0") && msg.contains("sharing violation"));
    assert!(!legacy.exists());

    // Suppressed when already running that version.
    std::fs::write(&legacy, r#"{"version":"2.5.0","error":"stale"}"#).unwrap();
    assert!(receipt::take_apply_failure(&updates, "2.5.0", None).is_none());
    assert!(!legacy.exists());

    // v2 `apply-error.json` takes precedence and cleans up both files.
    let v2_file = updates.join(APPLY_ERROR_FILE);
    std::fs::write(&v2_file, r#"{"version":"2.6.0","error":"v2 boom"}"#).unwrap();
    std::fs::write(&legacy, r#"{"version":"2.5.0","error":"v1 stale"}"#).unwrap();
    let msg2 = receipt::take_apply_failure(&updates, "2.4.0", None).expect("must read v2 error");
    assert!(msg2.contains("2.6.0") && msg2.contains("v2 boom"));
    assert!(!v2_file.exists() && !legacy.exists());

    std::fs::remove_dir_all(&sandbox).ok();
}

#[cfg(feature = "test-hooks")]
#[test]
fn beta_build_channel_version_banner_and_install_json_dual_channel_proof() {
    let sandbox = support::unique_sandbox("bridge-win-beta");
    let root = sandbox.join("OpenCode Beta");
    std::fs::create_dir_all(&root).unwrap();
    let exe = root.join("opencode-desktop.exe");

    support::probe_builder::stamp_probe_binary(
        Path::new(env!("CARGO_BIN_EXE_rune-update-probe")),
        &exe,
        &support::probe_builder::ProbeSpec {
            app: "opencode-rune",
            version: "1.5.0-beta.3",
            channel: "beta",
            mode: "happy",
            extra_u64: 0,
        },
    )
    .expect("stamp beta probe");

    // R-17: `--version` verifies `build_channel` (`beta`), NEVER `feed_channel` (`dev`).
    rune_update::windows::verify_version_banner(
        &exe,
        "opencode-rune",
        "OpenCode (Rune) Beta",
        "1.5.0-beta.3",
        BuildChannel::Beta,
    )
    .expect("BuildChannel::Beta must match beta banner");

    assert!(
        rune_update::windows::verify_version_banner(
            &exe,
            "opencode-rune",
            "OpenCode (Rune) Beta",
            "1.5.0-beta.3",
            BuildChannel::Dev,
        )
        .is_err(),
        "BuildChannel::Dev must reject beta banner"
    );

    // `install.json` accepts both `feed_channel` ("dev") and `build_channel` ("beta"), rejecting "stable".
    #[cfg(feature = "win-install")]
    {
        use rune_update::win_install::{ProductSpec, RECEIPT, has_receipt, write_receipt};

        let spec = ProductSpec::new(
            "OpenCode (Rune) Beta",
            "anomaly.opencode-rune.beta",
            "opencode-desktop.exe",
            "1.5.0-beta.3",
        )
        .with_app_artifact("opencode", "desktop-rune")
        .with_channels("beta", "dev");

        write_receipt(&spec, &root).expect("write install.json");
        assert!(
            has_receipt(&spec, &root),
            "feed_channel='dev' must validate"
        );

        let beta_json = serde_json::json!({
            "app": "opencode",
            "artifact": "desktop-rune",
            "channel": "beta",
            "method": "direct",
            "root": root.to_string_lossy(),
        });
        std::fs::write(root.join(RECEIPT), beta_json.to_string()).unwrap();
        assert!(
            has_receipt(&spec, &root),
            "build_channel='beta' must validate"
        );

        let stable_json = serde_json::json!({
            "app": "opencode",
            "artifact": "desktop-rune",
            "channel": "stable",
            "method": "direct",
            "root": root.to_string_lossy(),
        });
        std::fs::write(root.join(RECEIPT), stable_json.to_string()).unwrap();
        assert!(
            !has_receipt(&spec, &root),
            "unrelated channel='stable' must fail"
        );
    }

    std::fs::remove_dir_all(&sandbox).ok();
}

#[cfg(feature = "test-hooks")]
fn patch_utf16_slot(image: &mut [u8], needle: &str, replacement: &str, slot_units: usize) {
    let needle_bytes: Vec<u8> = needle.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut repl_units: Vec<u16> = replacement.encode_utf16().collect();
    repl_units.resize(slot_units, 0);
    let repl_bytes: Vec<u8> = repl_units.into_iter().flat_map(u16::to_le_bytes).collect();
    let slot_bytes = slot_units * 2;
    let mut pos = 0usize;
    while pos + slot_bytes <= image.len() {
        if let Some(rel) = image[pos..]
            .windows(needle_bytes.len())
            .position(|w| w == needle_bytes.as_slice())
        {
            let at = pos + rel;
            image[at..at + slot_bytes].copy_from_slice(&repl_bytes);
            pos = at + slot_bytes;
        } else {
            break;
        }
    }
}
