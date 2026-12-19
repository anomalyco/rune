//! Cross-channel staged receipt round-trip, legacy compatibility, adoption refusal, and apply
//! rejection tests across macOS (`staged-bundle.json`), Linux (`staged-linux.json`), and Windows
//! (`stage-receipt.json` + store `staged_bundle`).

#![forbid(unsafe_code)]

#[cfg(any(target_os = "linux", windows))]
use std::io::Cursor;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use std::sync::Arc;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use crate::config::UpdaterConfig;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use crate::store::MemoryUpdateStore;
#[cfg(any(target_os = "linux", windows))]
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};

#[cfg(any(target_os = "linux", windows))]
struct NoopTransport;

#[cfg(any(target_os = "linux", windows))]
impl Transport for NoopTransport {
    fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        Ok(HttpResponse {
            status: 404,
            headers: Vec::new(),
            body: Box::new(Cursor::new(Vec::new())),
        })
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_cross_channel_staged_receipt_rejected() {
    use crate::hooks::DefaultHooks;
    use crate::macos::receipt::{
        StagedBundle, StagedMeta, read_staged_receipt, write_staged_receipt_with_channel,
    };
    use crate::macos::{MacPlatform, MacUpdateConfig, Staged};
    use crate::platform::Platform as _;
    use crate::trust::{MacTeamPolicy, SignatureMode, TrustPolicy};

    let pid = std::process::id();
    let sb = std::env::temp_dir().join(format!("rune-update-mac-ch-reject-{pid}"));
    std::fs::remove_dir_all(&sb).ok();
    let app = sb.join("Demo.app");
    let exe = app.join("Contents/MacOS/Demo");
    let updates = sb.join("updates");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::write(&exe, b"#!/bin/sh\n").unwrap();
    let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.acme.demo</string>
<key>CFBundleShortVersionString</key><string>1.0.0</string>
<key>CFBundleExecutable</key><string>Demo</string>
</dict></plist>"#;
    std::fs::write(app.join("Contents/Info.plist"), plist).unwrap();

    let sha = "ab".repeat(32);
    let ready_name = format!("ready-{sha}-{pid}-1");
    let ready_dir = updates.join(&ready_name);
    let staged_app = ready_dir.join("unpacked/Demo.app");
    std::fs::create_dir_all(staged_app.join("Contents/MacOS")).unwrap();
    std::fs::write(staged_app.join("Contents/MacOS/Demo"), b"#!/bin/sh\n").unwrap();
    std::fs::write(staged_app.join("Contents/Info.plist"), plist).unwrap();

    let meta = StagedMeta {
        exe_dev: 1,
        exe_ino: 2,
        exe_size: 10,
        exe_ctime_nsec: 3,
        app_dev: 1,
        app_ino: 4,
    };
    write_staged_receipt_with_channel(
        &updates,
        &updates,
        &ready_name,
        meta,
        "2.0.0",
        &sha,
        Some("dev"),
    )
    .unwrap();
    let parsed = read_staged_receipt(&updates).expect("read staged-bundle.json");
    assert_eq!(parsed.channel.as_deref(), Some("dev"));
    assert!(parsed.matches_channel("dev"));
    assert!(!parsed.matches_channel("stable"));

    // Legacy v1 receipt without `channel` deserializes with `channel: None` and remains accepted.
    let legacy: StagedBundle = crate::json::from_str(&format!(
        r#"{{"version":"2.0.0","sha256":"{sha}","dir":"{ready_name}","exe_dev":1,"exe_ino":2}}"#
    ))
    .unwrap();
    assert_eq!(legacy.channel, None);
    assert!(legacy.matches_channel("stable"));

    let mut cfg = UpdaterConfig::new("Demo", "1.0.0")
        .with_updates_dir(&updates)
        .with_trust(TrustPolicy {
            signature_mode: SignatureMode::Disabled,
            mac_team: MacTeamPolicy::Disabled,
            ..TrustPolicy::default()
        });
    cfg.bundle_id = "com.acme.demo".to_owned();
    cfg.feed_channel = "stable".to_owned();
    cfg.prewarm = false;
    let mac_cfg = MacUpdateConfig {
        skip_gatekeeper: true,
        allow_any_bundle_id: true,
        ..MacUpdateConfig::default()
    };
    let plat = MacPlatform::from_bundle(
        &exe,
        cfg,
        mac_cfg,
        None,
        Arc::new(MemoryUpdateStore::default()),
        Arc::new(DefaultHooks),
    )
    .expect("build MacPlatform");

    // Cross-channel persisted receipt must NOT be adopted on `stable`.
    assert!(!plat.adopt_persisted_stage("2.0.0", &sha).unwrap());

    // Refuses to apply a staged bundle whose channel mismatches `stable`.
    *plat.staged.lock().unwrap() = Some(Staged {
        version: "2.0.0".to_owned(),
        dir: ready_dir,
        app: staged_app,
        sha256: sha,
        meta: Some(meta),
        channel: Some("dev".to_owned()),
    });
    let err = plat
        .apply_sync()
        .expect_err("apply_sync must refuse cross-channel staged bundle");
    assert!(err.contains("different channel"), "unexpected error: {err}");
    assert!(!plat.has_staged());
    assert!(read_staged_receipt(&updates).is_none());

    std::fs::remove_dir_all(&sb).ok();
}

#[cfg(target_os = "linux")]
#[test]
fn linux_cross_channel_staged_receipt_rejected() {
    use std::os::unix::fs::PermissionsExt as _;

    use crate::feed::AnomalyFeed;
    use crate::hooks::DefaultHooks;
    use crate::linux::receipt::{
        StagedKind, StagedLinux, StagedMeta, read_staged_receipt, write_staged_receipt,
    };
    use crate::linux::unpacked::{INSTALL_SCHEMA, InstallReceipt, write_install_receipt};
    use crate::linux::{Linux, LinuxUpdateConfig, Staged};
    use crate::model::BuildChannel;
    use crate::platform::Platform as _;

    let pid = std::process::id();
    let sb = std::env::temp_dir().join(format!("rune-update-lin-ch-reject-{pid}"));
    std::fs::remove_dir_all(&sb).ok();
    let root = sb.join("install");
    let exe = root.join("bin/demo");
    let updates = sb.join("updates");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::set_permissions(&updates, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(&exe, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    write_install_receipt(
        &root,
        &InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: "stable".to_owned(),
            installed_at: 1,
            xdg_registered: false,
            installed_icons: Vec::new(),
        },
    )
    .unwrap();

    let sha = "cd".repeat(32);
    let ready_name = format!("ready-{sha}-{pid}-1");
    let ready_dir = updates.join(&ready_name);
    let unpacked_dir = ready_dir.join("unpacked");
    std::fs::create_dir_all(unpacked_dir.join("bin")).unwrap();
    std::fs::write(unpacked_dir.join("bin/demo"), b"#!/bin/sh\n").unwrap();

    let rec = StagedLinux {
        kind: StagedKind::Unpacked,
        version: "2.0.0".to_owned(),
        sha256: sha.clone(),
        dir: ready_name.clone(),
        payload: "unpacked".to_owned(),
        root: None,
        channel: Some("dev".to_owned()),
        dev: 1,
        ino: 2,
        size: 10,
        ctime_nsec: 3,
        needs_extract_and_run: false,
    };
    write_staged_receipt(&updates, &rec).unwrap();
    let parsed = read_staged_receipt(&updates).expect("read staged-linux.json");
    assert_eq!(parsed.channel.as_deref(), Some("dev"));
    assert!(parsed.matches_channel("dev"));
    assert!(!parsed.matches_channel("stable"));

    // Legacy receipt without `channel` deserializes with `channel: None` and remains accepted.
    let legacy: StagedLinux = crate::json::from_str(&format!(
        r#"{{"kind":"unpacked","version":"2.0.0","sha256":"{sha}","dir":"{ready_name}","payload":"unpacked","dev":1,"ino":2,"size":10,"ctime_nsec":3}}"#
    ))
    .unwrap();
    assert_eq!(legacy.channel, None);
    assert!(legacy.matches_channel("stable"));

    let mut ucfg = UpdaterConfig::new("demo", "1.0.0").with_updates_dir(&updates);
    ucfg.build_channel = BuildChannel::Stable;
    ucfg.feed_channel = "stable".to_owned();
    let lcfg = LinuxUpdateConfig::from_updater(&ucfg);
    let feed = Arc::new(AnomalyFeed::new(
        "https://releases.example.com/release",
        "acme",
        "desktop",
        "stable",
    ));
    let plat = Linux::new(
        &exe,
        lcfg,
        feed,
        Arc::new(NoopTransport),
        Arc::new(MemoryUpdateStore::default()),
        Arc::new(DefaultHooks),
    )
    .expect("build Linux platform");

    *plat.staged.lock().unwrap() = Some(Staged {
        kind: StagedKind::Unpacked,
        version: "2.0.0".to_owned(),
        dir: ready_dir,
        path: unpacked_dir,
        sha256: sha,
        meta: StagedMeta {
            dev: 1,
            ino: 2,
            size: 10,
            ctime_nsec: 3,
        },
        needs_extract_and_run: false,
        channel: Some("dev".to_owned()),
    });
    let err = plat
        .install()
        .expect_err("Linux::install must refuse cross-channel staged bundle");
    assert!(err.contains("different channel"), "unexpected error: {err}");
    assert!(!plat.has_staged());
    assert!(read_staged_receipt(&updates).is_none());

    std::fs::remove_dir_all(&sb).ok();
}

#[cfg(windows)]
#[test]
fn windows_cross_channel_staged_receipt_rejected() {
    use crate::feed::AnomalyFeed;
    use crate::trust::SignatureMode;
    use crate::windows::{Staged, WindowsOptions, WindowsPlatform, beside, receipt};

    let pid = std::process::id();
    let sb = std::env::temp_dir().join(format!("rune-update-win-ch-reject-{pid}"));
    std::fs::remove_dir_all(&sb).ok();
    let root = sb.join("App");
    let updates = sb.join("updates");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    let exe = "demo.exe";
    std::fs::write(root.join(exe), b"MZ-v1").unwrap();

    let sha = "ef".repeat(32);
    let ready_dir = beside(&root, &format!("ready-{sha}-{pid}-1"));
    std::fs::create_dir_all(&ready_dir).unwrap();
    std::fs::write(ready_dir.join(exe), b"MZ-v2").unwrap();

    let store = Arc::new(MemoryUpdateStore::default());
    let rel = receipt::stage_with_channel(
        &root,
        &ready_dir,
        exe,
        None,
        "2.0.0",
        &sha,
        Some("dev"),
        store.as_ref(),
    )
    .expect("stage_with_channel");
    assert_eq!(rel.channel.as_deref(), Some("dev"));
    assert!(rel.matches_channel("dev"));
    assert!(!rel.matches_channel("stable"));

    #[cfg(feature = "win-install")]
    {
        let disk = crate::win_install::read_stage_receipt(&root)
            .expect("stage-receipt.json must be written");
        assert_eq!(disk.channel.as_deref(), Some("dev"));
        assert!(disk.matches_channel("dev"));
        assert!(!disk.matches_channel("stable"));
    }

    // Legacy Release JSON without `channel` deserializes cleanly and matches any channel.
    let legacy: receipt::Release = crate::json::from_str(&format!(
        r#"{{"version":"2.0.0","sha256":"{sha}","bundle":{{"exe_len":5,"exe_sha256":"{sha}"}}}}"#
    ))
    .unwrap();
    assert_eq!(legacy.channel, None);
    assert!(legacy.matches_channel("stable"));

    // Persisted adoption rejects `stable` while accepting `dev`.
    assert!(
        receipt::staged_dir_if_matches_channel(
            &root,
            exe,
            None,
            "2.0.0",
            &sha,
            Some("stable"),
            store.as_ref()
        )
        .is_none()
    );
    assert!(
        receipt::staged_dir_if_matches_channel(
            &root,
            exe,
            None,
            "2.0.0",
            &sha,
            Some("dev"),
            store.as_ref()
        )
        .is_some()
    );

    let mut cfg = UpdaterConfig::new("demo", "1.0.0").with_updates_dir(&updates);
    cfg.feed_channel = "stable".to_owned();
    cfg.trust.signature_mode = SignatureMode::Disabled;
    let feed = Arc::new(AnomalyFeed::new(
        "https://releases.example.com/release",
        "acme",
        "desktop",
        "stable",
    ));
    let opts = WindowsOptions {
        force_owned: true,
        ..WindowsOptions::default()
    };
    let plat = WindowsPlatform::build(
        &root.join(exe),
        cfg,
        feed,
        Arc::new(NoopTransport),
        Some(store.clone()),
        None,
        opts,
    )
    .expect("build WindowsPlatform");

    *plat.staged.lock().unwrap() = Some(Staged {
        version: "2.0.0".to_owned(),
        sha256: sha,
        dir: ready_dir,
        had_companion_dll: false,
        channel: Some("dev".to_owned()),
        verified_stamp: None,
    });
    let err = plat
        .hand_off_child(true)
        .expect_err("hand_off_child must refuse cross-channel staged bundle");
    assert!(err.contains("different channel"), "unexpected error: {err}");
    assert!(plat.staged_dir().is_none());
    assert!(receipt::staged(store.as_ref()).is_none());

    std::fs::remove_dir_all(&sb).ok();
}
