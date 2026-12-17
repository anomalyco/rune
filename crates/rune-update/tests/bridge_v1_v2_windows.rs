//! Windows `v1 <-> v2` mixed-version compatibility bridge suite (`R-02`, `R-03`, `R-07`, `R-11`,
//! `R-12`, `R-17`).
//!
//! Proves:
//! 1. Verbatim strict `v1` `apply.rs` argv parser + `desktop-thin` `link_staged` simulator accept
//!    `v2`'s emitted Windows `--apply-update` argv with zero extra flags before `--`.
//! 2. 3-field `v1` <-> 5-field `v2` `BundleId` wire JSON compatibility.
//! 3. Version-verified legacy `v1` `rune.stagedBundle` promotion -> full 5-field DLL
//!    `rune.installedBundle` (rejecting mismatched DLL versions despite identical frozen `.exe`).
//! 4. Dual-read consumption of legacy `v1` `apply-failed.json` and `v2` `apply-error.json`.
//! 5. `beta` `build_channel` `--version` banner verification and dual-channel `install.json`.

#![cfg(all(windows, feature = "in-app"))]
#![deny(unsafe_code)]

mod support;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rune_update::apply::{WindowsApplyArgs, build_windows_apply_argv};
use rune_update::windows::bundle::BundleId;
use rune_update::windows::receipt::{self, APPLY_ERROR_FILE, LEGACY_APPLY_FAILED_FILE};
#[cfg(feature = "test-hooks")]
use rune_update::{model::BuildChannel, store::{MemoryUpdateStore, StoreData, UpdateStore}, windows::receipt::Release};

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
        assert_eq!(
            (
                parsed.wait,
                parsed.root,
                parsed.staged,
                parsed.exe,
                parsed.version
            ),
            (
                1234,
                v2_args.root,
                v2_args.staged,
                v2_args.exe,
                v2_args.version
            )
        );
        assert_eq!(
            (
                parsed.sha256,
                parsed.updates,
                parsed.cwd,
                parsed.relaunch,
                parsed.rest
            ),
            (
                v2_args.sha256,
                v2_args.updates,
                v2_args.cwd,
                relaunch,
                v2_args.rest
            )
        );

        let h_dll = sandbox
            .join("updates")
            .join(format!("opencode-update-helper-{relaunch}.dll"));
        std::fs::write(&h_dll, b"MZ-stale-v1-library").unwrap();
        assert_eq!(desktop_thin_link_staged(&argv, &h_dll, dll_name), Some(()));
        assert_eq!(std::fs::read(&h_dll).unwrap(), b"MZ-v2-library");
    }

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn bundle_id_3_field_v1_and_5_field_v2_json_roundtrip() {
    // 3-field v1 JSON without `dll_len` / `dll_sha256`.
    let v1_json = r#"{"file_id":"0000000000001234:abcd/0000000000001234:ef01","exe_len":65536,"exe_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
    let id = BundleId::from_json_str(v1_json).expect("deserialize 3-field v1 BundleId");
    assert_eq!(id.dll_len, None);
    assert_eq!(id.dll_sha256, None);
    let re_ser = id.to_json_string().unwrap();
    assert!(
        !re_ser.contains("dll_len") && !re_ser.contains("dll_sha256"),
        "absent DLL fields must be omitted on serialization: {re_ser}"
    );

    let v2_id = BundleId {
        file_id: Some("vol:dir/vol:exe/vol:dll".to_owned()),
        exe_len: 65536,
        exe_sha256: "a".repeat(64),
        dll_len: Some(150_000_000),
        dll_sha256: Some("b".repeat(64)),
    };
    let v2_json = v2_id.to_json_string().unwrap();
    assert_eq!(BundleId::from_json_str(&v2_json).unwrap(), v2_id);
    let v1_doc = rune_json::parse(&v2_json).unwrap();
    let v1_root = v1_doc.root();
    assert_eq!(
        (
            v1_root.get("file_id").and_then(rune_json::Node::as_str).map(str::to_owned),
            v1_root.get("exe_len").and_then(rune_json::Node::as_u64).unwrap(),
            v1_root.get("exe_sha256").and_then(rune_json::Node::as_str).unwrap().to_owned(),
        ),
        (v2_id.file_id, v2_id.exe_len, v2_id.exe_sha256)
    );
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

    let mk_v1_rel = |ver: &str, ch: &str| Release {
        version: ver.to_owned(),
        sha256: ch.repeat(64),
        bundle: BundleId {
            file_id: None,
            exe_len,
            exe_sha256: exe_sha.clone(),
            dll_len: None,
            dll_sha256: None,
        },
        dir: None,
        channel: None,
    };
    let store = MemoryUpdateStore::new(StoreData {
        staged_bundle: Some(mk_v1_rel("1.0.0", "1").to_json_value().unwrap()),
        ..StoreData::default()
    });
    assert!(receipt::at(&root, exe_name, Some(dll_name), &store).is_none());
    let right_rel = mk_v1_rel("2.3.0", "2");
    let store2 = MemoryUpdateStore::new(StoreData {
        staged_bundle: Some(right_rel.to_json_value().unwrap()),
        ..StoreData::default()
    });
    let promoted = receipt::at(&root, exe_name, Some(dll_name), &store2)
        .expect("matching legacy v1 staged receipt must promote");
    assert_eq!(
        (promoted.version.as_str(), promoted.bundle.dll_len),
        ("2.3.0", Some(dll_bytes.len() as u64))
    );
    assert!(promoted.bundle.dll_sha256.is_some());
    if let Some(ref fid) = promoted.bundle.file_id {
        assert_eq!(fid.split('/').count(), 3);
    }
    let persisted = store2.load().unwrap();
    assert!(persisted.staged_bundle.is_none() && persisted.installed_bundle.is_some());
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

    let (legacy, v2_file) = (
        updates.join(LEGACY_APPLY_FAILED_FILE),
        updates.join(APPLY_ERROR_FILE),
    );
    std::fs::write(
        &legacy,
        r#"{"version":"2.5.0","error":"sharing violation"}"#,
    )
    .unwrap();
    let msg = receipt::take_apply_failure(&updates, "2.4.0", None).unwrap();
    assert!(msg.contains("2.5.0") && msg.contains("sharing violation") && !legacy.exists());
    std::fs::write(&legacy, r#"{"version":"2.5.0","error":"stale"}"#).unwrap();
    assert!(receipt::take_apply_failure(&updates, "2.5.0", None).is_none() && !legacy.exists());
    std::fs::write(&v2_file, r#"{"version":"2.6.0","error":"v2 boom"}"#).unwrap();
    std::fs::write(&legacy, r#"{"version":"2.5.0","error":"v1 stale"}"#).unwrap();
    let msg2 = receipt::take_apply_failure(&updates, "2.4.0", None).unwrap();
    assert!(
        msg2.contains("2.6.0") && msg2.contains("v2 boom") && !v2_file.exists() && !legacy.exists()
    );

    std::fs::remove_dir_all(&sandbox).ok();
}

#[cfg(feature = "test-hooks")]
#[test]
fn beta_build_channel_version_banner_and_install_json_dual_channel_proof() {
    let sandbox = support::unique_sandbox("bridge-win-beta");
    let root = sandbox.join("OpenCode Beta");
    std::fs::create_dir_all(&root).unwrap();
    let exe = root.join("opencode-desktop.exe");

    stamp_probe(&exe, "opencode-rune", "1.5.0-beta.3", "beta", "happy");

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

        for (ch, want) in [("beta", true), ("stable", false)] {
            let j = rune_json::json!({
                "app": "opencode", "artifact": "desktop-rune", "channel": ch,
                "method": "direct", "root": root.to_string_lossy().into_owned(),
            });
            std::fs::write(root.join(RECEIPT), rune_json::to_vec(&j).unwrap()).unwrap();
            assert_eq!(has_receipt(&spec, &root), want, "channel={ch}");
        }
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

#[cfg(feature = "test-hooks")]
fn iso_sup_cfg(
    _tag: &str,
    store: Option<std::sync::Arc<dyn UpdateStore>>,
    ready_timeout: Option<std::time::Duration>,
) -> rune_update::windows::supervisor::SupervisorConfig {
    rune_update::windows::supervisor::SupervisorConfig {
        #[cfg(feature = "win-install")]
        registry_base: Some(format!(
            r"Software\RuneUpdateTest\{_tag}-{}",
            std::process::id()
        )),
        store,
        ready_timeout,
        ..Default::default()
    }
}

#[cfg(feature = "test-hooks")]
fn stamp_probe(dst: &Path, app: &str, ver: &str, ch: &str, mode: &str) {
    let spec = support::probe_builder::ProbeSpec {
        app,
        version: ver,
        channel: ch,
        mode,
        extra_u64: 0,
    };
    support::probe_builder::stamp_probe_binary(
        Path::new(env!("CARGO_BIN_EXE_rune-update-probe")),
        dst,
        &spec,
    )
    .unwrap();
}

#[cfg(feature = "test-hooks")]
fn mk_apply(
    root: &Path,
    staged: &Path,
    exe: &str,
    version: &str,
    updates: &Path,
    relaunch: bool,
    rest: Vec<OsString>,
) -> WindowsApplyArgs {
    WindowsApplyArgs {
        wait: 0,
        root: root.to_path_buf(),
        staged: staged.to_path_buf(),
        exe: exe.to_owned(),
        version: version.to_owned(),
        sha256: "a".repeat(64),
        updates: updates.to_path_buf(),
        cwd: root.parent().unwrap_or(root).to_path_buf(),
        relaunch,
        rest,
    }
}

#[cfg(all(feature = "test-hooks", feature = "packaging"))]
#[test]
fn windows_platform_relaunches_false_external_setup_url_no_target_and_streaming_stage() {
    use rune_update::{
        config::UpdaterConfig,
        feed::AnomalyFeed,
        hooks::UpdateHooks,
        machine::Target,
        platform::{Platform, StageStep},
        transport::{HttpRequest, HttpResponse, Transport, TransportError},
        trust::{SignatureMode, TrustPolicy, WindowsPublisherPolicy},
        windows::{WindowsOptions, WindowsPlatform, bundle},
    };
    use std::collections::HashMap;
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    struct MapTransport {
        routes: HashMap<String, Vec<u8>>,
        hits: Mutex<Vec<String>>,
    }
    impl Transport for MapTransport {
        fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.hits.lock().unwrap().push(req.url.clone());
            let (status, body) = self
                .routes
                .get(&req.url)
                .map_or((404, Vec::new()), |b| (200, b.clone()));
            Ok(HttpResponse {
                status,
                headers: Vec::new(),
                body: Box::new(Cursor::new(body)),
            })
        }
    }
    struct PrefixHooks;
    impl UpdateHooks for PrefixHooks {
        fn format_error(&self, err: &str) -> String {
            format!("HOOK[{err}]")
        }
    }

    assert_eq!(
        bundle::tar_exe_path_from(None),
        PathBuf::from(r"C:\Windows\System32\tar.exe")
    );
    assert_eq!(
        bundle::tar_exe_path_from(Some(std::ffi::OsStr::new(""))),
        PathBuf::from(r"C:\Windows\System32\tar.exe")
    );

    let sb = support::unique_sandbox("bridge-win-plat");
    let (root, updates, v2_src) = (sb.join("DemoApp"), sb.join("updates"), sb.join("v2-src"));
    [&root, &updates, &v2_src]
        .iter()
        .for_each(|d| std::fs::create_dir_all(d).unwrap());
    let exe = "demo-app.exe";
    stamp_probe(&root.join(exe), "demo-app", "1.0.0", "dev", "happy");
    stamp_probe(&v2_src.join(exe), "demo-app", "2.0.0", "beta", "happy");

    let v2_exe = v2_src.join(exe);
    let chk = |any| {
        rune_update::windows::verify_version_banner_with_options(
            &v2_exe,
            "demo-app",
            "Demo App",
            "2.0.0",
            BuildChannel::Dev,
            any,
        )
    };
    chk(true).unwrap();
    assert!(chk(false).is_err());

    let archive = sb.join("v2.tar.zst");
    let pack_opts = rune_update::tar_zst::PackOptions::default();
    rune_update::tar_zst::pack_dir(&v2_src, &archive, &pack_opts).unwrap();
    let bytes = std::fs::read(&archive).unwrap();
    let (arch_key, setup_slug) = if cfg!(target_arch = "aarch64") {
        ("windows-arm64-zst", "windows-arm64-setup")
    } else {
        ("windows-x64-zst", "windows-x64-setup")
    };
    let sha = rune_update::packaging::manifest::sha256_checksum(&bytes).to_hex();
    let p_url = "https://updates.example/demo/desktop/files/v2.tar.zst";
    let m_url = "https://updates.example/demo/desktop/dev.json";
    let manifest = rune_json::to_string(&rune_json::json!({
        "schema": 1, "app": "demo", "artifact": "desktop", "channel": "dev", "sequence": 2,
        "release": {
            "version": "2.0.0", "rollout_percent": 100,
            "targets": { arch_key: { "url": p_url, "size": bytes.len(), "sha256": sha.as_str() } }
        }
    }))
    .unwrap();
    let empty_m = rune_json::to_string(&rune_json::json!({
        "schema": 1, "app": "demo", "artifact": "desktop", "channel": "dev", "sequence": 2,
        "release": { "version": "2.0.0", "rollout_percent": 100, "targets": {} }
    }))
    .unwrap();

    let tr = Arc::new(MapTransport {
        routes: HashMap::from([
            (m_url.to_owned(), manifest.into_bytes()),
            (p_url.to_owned(), bytes),
        ]),
        hits: Mutex::new(Vec::new()),
    });
    let feed = Arc::new(AnomalyFeed::new(
        "https://updates.example",
        "demo",
        "desktop",
        "dev",
    ));
    let mut cfg = UpdaterConfig::new("Demo App", "1.0.0");
    cfg.app_slug = "demo-app".into();
    cfg.feed_channel = "dev".into();
    cfg.build_channel = BuildChannel::Dev;
    cfg.updates_dir = Some(updates.clone());
    cfg.prewarm = false;
    cfg.trust = TrustPolicy {
        signature_mode: SignatureMode::Disabled,
        windows_publisher: WindowsPublisherPolicy::Disabled,
        ..TrustPolicy::default()
    };
    let opts = WindowsOptions {
        force_owned: true,
        policy_key: Some(format!(
            r"SOFTWARE\RuneUpdateTest\plat-{}",
            std::process::id()
        )),
        ..WindowsOptions::default()
    };
    let plat = WindowsPlatform::build(
        &root.join(exe),
        cfg.clone(),
        feed.clone(),
        tr.clone(),
        Some(Arc::new(MemoryUpdateStore::default())),
        Some(Arc::new(PrefixHooks)),
        opts.clone(),
    )
    .unwrap();

    // WIN-01: relaunches() MUST be false; check() returns Restart; fallback URL ends with `-setup`.
    assert!(!plat.relaunches());
    assert_eq!(plat.check().unwrap(), Some(Target::Restart("2.0.0".into())));
    assert!(
        plat.fallback_download_url()
            .as_deref()
            .is_some_and(|u| u.ends_with(setup_slug))
    );

    // Zero-temp streaming stage + in_mem reuse (0 extra requests on 2nd call).
    let steps = Mutex::new(Vec::new());
    plat.stage(&|s, _, _| steps.lock().unwrap().push(s))
        .unwrap();
    assert!(
        steps
            .lock()
            .unwrap()
            .contains(&StageStep::Downloading { delta: false })
    );
    assert!(steps.lock().unwrap().contains(&StageStep::Verifying));
    assert!(std::fs::read_dir(&updates).unwrap().next().is_none());
    let hits_1 = tr.hits.lock().unwrap().len();
    plat.stage(&|_, _, _| {}).unwrap();
    assert_eq!(tr.hits.lock().unwrap().len(), hits_1);

    // hand_off_child returns Ok(None) when staged bundle is already installed at root.
    let staged_dir = plat.staged_dir().unwrap();
    let root_bak = sb.join("root-bak");
    std::fs::rename(&root, &root_bak).unwrap();
    std::fs::rename(&staged_dir, &root).unwrap();
    assert!(plat.hand_off_child(true).unwrap().is_none());
    assert!(plat.install().is_ok());
    std::fs::remove_dir_all(&root).ok();
    std::fs::rename(&root_bak, &root).unwrap();

    // Dual-write + hooks.format_error + `(os error N)` stripping.
    receipt::record_apply_failure(&updates, "2.0.0", "Access is denied. (os error 5)");
    assert!(
        updates.join(APPLY_ERROR_FILE).is_file()
            && updates.join(LEGACY_APPLY_FAILED_FILE).is_file()
    );
    let err = plat.take_last_error().unwrap();
    assert!(
        err.starts_with("HOOK[")
            && err.contains("Access is denied.")
            && !err.contains("os error 5")
    );

    // NoTarget returns Err (never Ok(None)).
    let empty_tr = Arc::new(MapTransport {
        routes: HashMap::from([(m_url.to_owned(), empty_m.into_bytes())]),
        hits: Mutex::new(Vec::new()),
    });
    assert!(
        WindowsPlatform::build(&root.join(exe), cfg, feed, empty_tr, None, None, opts)
            .unwrap()
            .check()
            .is_err()
    );
    std::fs::remove_dir_all(&sb).ok();
}

#[cfg(feature = "test-hooks")]
#[test]
fn publish_failed_preserves_stage_and_crash_rollback_retires_discard_and_clears_receipt() {
    use rune_update::fault::{FaultAction, FaultPlan, FaultSite, with_fault_plan};
    use rune_update::windows::{beside, supervisor, sweep};
    use std::sync::Arc;
    use supervisor::{FAULT_WIN_PUBLISH_SHARING_VIOLATION, TEST_UNINSTALL_KEY_ENV};

    let sb = support::unique_sandbox("bridge-win-stage-retain");
    let (root, updates, exe) = (sb.join("StageApp"), sb.join("updates"), "stage-app.exe");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    stamp_probe(&root.join(exe), "stage-app", "1.0.0", "dev", "happy");

    // 1. Fault-injected PublishFailed preserves healthy stage + dual-writes apply errors.
    let healthy = beside(&root, "ready-healthy-v2");
    std::fs::create_dir_all(&healthy).unwrap();
    stamp_probe(&healthy.join(exe), "stage-app", "2.0.0", "dev", "happy");
    let a1 = mk_apply(&root, &healthy, exe, "2.0.0", &updates, false, vec![]);
    let plan = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_PUBLISH_SHARING_VIOLATION.to_owned()),
        FaultAction::Fail("ERROR_SHARING_VIOLATION".to_owned()),
    );
    let iso_plain = iso_sup_cfg("bridge-share", None, None);
    assert_eq!(
        with_fault_plan(plan, || supervisor::run_apply_args(&a1, &iso_plain)),
        1
    );
    assert!(healthy.join(exe).is_file());
    assert!(
        updates.join(APPLY_ERROR_FILE).is_file()
            && updates.join(LEGACY_APPLY_FAILED_FILE).is_file()
    );
    receipt::clear_apply_failure(&updates);

    // 2. Crash rollback preserves a DIFFERENT staged dir's receipt (concurrent profile safety).
    let sha_other = "9".repeat(64);
    let other_st = beside(&root, &format!("ready-{sha_other}-888-1"));
    std::fs::create_dir_all(&other_st).unwrap();
    stamp_probe(&other_st.join(exe), "stage-app", "3.0.0", "dev", "happy");
    let store = Arc::new(MemoryUpdateStore::default());
    receipt::stage(
        &root,
        &other_st,
        exe,
        None,
        "3.0.0",
        &sha_other,
        store.as_ref(),
    )
    .unwrap();

    let crash_st = beside(&root, &format!("ready-{}-999-1", "b".repeat(64)));
    std::fs::create_dir_all(&crash_st).unwrap();
    stamp_probe(
        &crash_st.join(exe),
        "stage-app",
        "2.1.0",
        "dev",
        "crash_before_m",
    );
    let a2 = mk_apply(&root, &crash_st, exe, "2.1.0", &updates, true, vec![]);
    let cfg = iso_sup_cfg("bridge-crash", Some(store.clone()), None);
    assert_eq!(supervisor::run_apply_args(&a2, &cfg), 1);
    assert!(!crash_st.exists() && store.load().unwrap().staged_bundle.is_some());
    #[cfg(feature = "win-install")]
    assert!(rune_update::win_install::read_stage_receipt(&root).is_some());

    // 3. Matching stage receipt IS cleared, and a real hardlinked helper crash-rollback leaves zero
    //    `.failed-*` directories once the helper exits and `sweep::sweep` runs.
    let sha_c = "c".repeat(64);
    let crash_hl = beside(&root, &format!("ready-{sha_c}-999-2"));
    std::fs::create_dir_all(&crash_hl).unwrap();
    stamp_probe(
        &crash_hl.join(exe),
        "stage-app",
        "2.2.0",
        "dev",
        "crash_before_m",
    );
    receipt::stage(&root, &crash_hl, exe, None, "2.2.0", &sha_c, store.as_ref()).unwrap();
    let helper = updates.join(format!("rune-update-helper-{}.exe", std::process::id()));
    std::fs::hard_link(crash_hl.join(exe), &helper).unwrap();
    let argv = build_windows_apply_argv(&mk_apply(
        &root,
        &crash_hl,
        exe,
        "2.2.0",
        &updates,
        true,
        vec![],
    ));
    let null = std::process::Stdio::null;
    let iso_hl = format!(r"Software\RuneUpdateTest\bridge-hl-{}", std::process::id());
    let st = std::process::Command::new(&helper)
        .args(&argv)
        .current_dir(&updates)
        .env(TEST_UNINSTALL_KEY_ENV, &iso_hl)
        .stdin(null())
        .stdout(null())
        .stderr(null())
        .status()
        .unwrap();
    assert!(!st.success());
    assert!(updates.join(LEGACY_APPLY_FAILED_FILE).is_file());
    #[cfg(feature = "win-install")]
    assert!(rune_update::win_install::read_stage_receipt(&root).is_none());
    sweep::sweep(&root, &updates, "1.0.0", exe, None, &[], None, None);
    let failed_prefix = ".stageapp.failed-";
    assert!(
        std::fs::read_dir(root.parent().unwrap())
            .unwrap()
            .flatten()
            .all(|e| !e
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with(failed_prefix)),
        "sweep must retire any .failed-<pid> left by a hardlinked helper"
    );
    std::fs::remove_dir_all(&sb).ok();
}

#[cfg(feature = "test-hooks")]
#[test]
fn v1_to_v2_thin_launcher_auto_infers_companion_dll_and_sweeps_superseded_and_ready_pid() {
    use rune_update::windows::{beside, supervisor, sweep};

    let sb = support::unique_sandbox("bridge-win-v1-thin");
    let (root, updates, exe, dll) = (
        sb.join("ThinV1"),
        sb.join("updates"),
        "thin-v1.exe",
        "thin-v1.dll",
    );
    std::fs::create_dir_all(&updates).unwrap();
    let make_thin = |dir: &Path, ver: &str| {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_rune-update-thin-probe"), dir.join(exe)).unwrap();
        let mut raw = std::fs::read(env!("RUNE_UPDATE_PROBE_SHIM_DLL")).unwrap();
        patch_utf16_slot(&mut raw, "0.0.1-probe-dll", ver, 32);
        std::fs::write(dir.join(dll), raw).unwrap();
    };
    make_thin(&root, "1.0.0");
    let staged_v2 = beside(&root, &format!("ready-{}-1-1", "c".repeat(64)));
    make_thin(&staged_v2, "2.0.0");

    let mut exited = std::process::Command::new(env!("CARGO_BIN_EXE_rune-update-probe"))
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let dead_pid = exited.id();
    assert!(exited.wait().unwrap().success());

    let superseded = beside(&root, &format!("ready-{}-{dead_pid}-1", "d".repeat(64)));
    make_thin(&superseded, "1.5.0");
    // Discriminating check: frozen 1.1.0 launcher .exe + NEWER 2.5.0 DLL MUST be preserved!
    let newer = beside(&root, &format!("ready-{}-{dead_pid}-2", "e".repeat(64)));
    make_thin(&newer, "2.5.0");
    let dead_ready = updates.join(format!("ready-{dead_pid}-1"));
    std::fs::create_dir_all(&dead_ready).unwrap();

    let args = mk_apply(&root, &staged_v2, exe, "2.0.0", &updates, false, vec![]);
    assert_eq!(
        supervisor::run_apply_args(&args, &iso_sup_cfg("bridge-thin", None, None)),
        0
    );
    #[cfg(feature = "win-install")]
    {
        assert_eq!(
            rune_update::win_install::bundle_version(&root, exe, Some(dll)).as_deref(),
            Some("2.0.0")
        );
        assert!(
            !superseded.exists() && newer.is_dir(),
            "superseded retired, newer 2.5.0 preserved"
        );
    }
    sweep::sweep(&root, &updates, "2.0.0", exe, Some(dll), &[], None, None);
    assert!(!dead_ready.exists());
    std::fs::remove_dir_all(&sb).ok();
}

#[ignore = "subprocess helper for v2_supervisor_accepts_v1_child_visible_window_and_single_instance"]
#[test]
fn v1_sim_visible_window_child() {
    #[allow(unsafe_code)]
    fn show() {
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            CW_USEDEFAULT, CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
            PeekMessageW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, WS_OVERLAPPEDWINDOW,
            WS_VISIBLE,
        };
        let cls: Vec<u16> = "STATIC".encode_utf16().chain([0]).collect();
        let ttl: Vec<u16> = "v1-sim".encode_utf16().chain([0]).collect();
        let (n, np) = (core::ptr::null_mut(), core::ptr::null());
        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
        // SAFETY: `"STATIC"` is a built-in Win32 class; pointers are NUL-terminated UTF-16.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                cls.as_ptr(),
                ttl.as_ptr(),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                160,
                90,
                n,
                n,
                n,
                np,
            )
        };
        if !hwnd.is_null() {
            // SAFETY: `hwnd` is an owned window created on this thread above.
            unsafe {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let mut msg: MSG = core::mem::zeroed();
                for _ in 0..80 {
                    while PeekMessageW(&raw mut msg, core::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                        TranslateMessage(&raw const msg);
                        DispatchMessageW(&raw const msg);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                DestroyWindow(hwnd);
            }
        }
    }
    show();
}

#[ignore = "subprocess helper for v2_supervisor_accepts_v1_child_visible_window_and_single_instance"]
#[test]
fn v1_sim_sleeper_primary_child() {
    std::thread::sleep(std::time::Duration::from_secs(10));
}

#[allow(clippy::zombie_processes)]
fn spawn_sleeper_exe(target: &Path) {
    use std::os::windows::process::CommandExt as _;
    let _ = std::process::Command::new(target)
        .args([
            "--exact",
            "v1_sim_sleeper_primary_child",
            "--ignored",
            "--nocapture",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0000_0008)
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(120));
}

#[ignore = "subprocess helper for v2_supervisor_accepts_v1_child_visible_window_and_single_instance"]
#[test]
fn v1_sim_single_instance_forward_child() {
    spawn_sleeper_exe(&std::env::current_exe().unwrap());
}

#[ignore = "subprocess helper for v2_supervisor_accepts_v1_child_visible_window_and_single_instance"]
#[test]
fn v1_sim_unrelated_sidecar_forward_child() {
    spawn_sleeper_exe(
        &std::env::current_exe()
            .unwrap()
            .with_file_name("unrelated-sidecar.exe"),
    );
}

#[cfg(feature = "test-hooks")]
#[test]
fn v2_supervisor_accepts_v1_child_visible_window_and_single_instance() {
    use rune_update::windows::{beside, supervisor};

    let sb = support::unique_sandbox("bridge-win-v1-hwnd");
    let (root, updates, exe) = (sb.join("V1GuiApp"), sb.join("updates"), "v1-gui.exe");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    let self_bin = std::env::current_exe().unwrap();
    std::fs::copy(&self_bin, root.join(exe)).unwrap();
    let cfg = iso_sup_cfg("bridge-hwnd", None, Some(std::time::Duration::from_secs(5)));
    let rest_for = |name: &str| {
        ["--exact", name, "--ignored", "--nocapture"]
            .into_iter()
            .map(OsString::from)
            .collect()
    };

    // Case 1: Simulated v1 child opens visible top-level Win32 window (writes NO receipt).
    let st1 = beside(&root, "ready-v1-hwnd");
    std::fs::create_dir_all(&st1).unwrap();
    std::fs::copy(&self_bin, st1.join(exe)).unwrap();
    let a1 = mk_apply(
        &root,
        &st1,
        exe,
        "1.9.0",
        &updates,
        true,
        rest_for("v1_sim_visible_window_child"),
    );
    assert_eq!(supervisor::run_apply_args(&a1, &cfg), 0);
    #[cfg(feature = "win-install")]
    rune_update::win_install::close_for_install(
        &root,
        None,
        std::time::Duration::from_secs(2),
        true,
    );

    #[cfg(feature = "win-install")]
    {
        let close = || {
            rune_update::win_install::close_for_install(
                &root,
                None,
                std::time::Duration::from_secs(1),
                false,
            )
        };
        let st2 = beside(&root, "ready-v1-si");
        std::fs::create_dir_all(&st2).unwrap();
        std::fs::copy(&self_bin, st2.join(exe)).unwrap();
        let a2 = mk_apply(
            &root,
            &st2,
            exe,
            "1.9.1",
            &updates,
            true,
            rest_for("v1_sim_single_instance_forward_child"),
        );
        assert_eq!(supervisor::run_apply_args(&a2, &cfg), 0);
        assert!(!rune_update::win_install::running_exe(&root.join(exe)).is_empty() && close());

        let st3 = beside(&root, "ready-v1-sidecar");
        std::fs::create_dir_all(&st3).unwrap();
        std::fs::copy(&self_bin, st3.join(exe)).unwrap();
        std::fs::copy(&self_bin, st3.join("unrelated-sidecar.exe")).unwrap();
        let a3 = mk_apply(
            &root,
            &st3,
            exe,
            "1.9.2",
            &updates,
            true,
            rest_for("v1_sim_unrelated_sidecar_forward_child"),
        );
        assert_eq!(supervisor::run_apply_args(&a3, &cfg), 1);
        close();
    }
    std::fs::remove_dir_all(&sb).ok();
}
