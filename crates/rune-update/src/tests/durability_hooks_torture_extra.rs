//! Discriminating regression tests for PR D-R3 review hardening:
//! - Checked primary digest `A` vs staged fallback digest `B` quarantine separation.
//! - 2-strike `MechanismBlocked` gating on `RestartFallback` + intact install + strict installer URL.
//! - Strict canonical installer URL (never substituting `.tar.zst` archive URLs).
//! - `ProductSpec::shortcut_file_name()` Windows filename validation (override + fallback).
//! - `UpdateStore::modify` never overwrites persisted state on failed `load()` + thread-safe `FileUpdateStore`.
//! - Windows rollback path does NOT invoke `on_post_publish_refresh` and classifies `ReplacementCrashed`.
//! - Typed `UpdateError::rollback_failed` / strict canonical installer checks across Linux, macOS, Windows.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::UpdaterConfig;
use crate::feed::{CheckCtx, Feed, FeedCandidate, FeedOutcome};
use crate::machine::{Target, View};
use crate::model::{
    BuildChannel, Checksum, DeliveryMode, Payload, PayloadFormat, UpdateError, UpdateErrorKind,
    UpdateOffer,
};
use crate::platform::{LastApplyFailure, Platform, Report};
use crate::service::UpdaterService;
use crate::store::{ApplyFailureKind, FileUpdateStore, MemoryUpdateStore, StoreData, UpdateStore};
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};

fn poll_until(svc: &mut UpdaterService, pred: impl Fn(&UpdaterService) -> bool) {
    let deadline = rune_core::time::now() + Duration::from_secs(5);
    loop {
        svc.poll();
        if pred(svc) {
            return;
        }
        assert!(
            rune_core::time::now() < deadline,
            "timed out waiting for UpdaterService; state={:?}",
            svc.snapshot().state
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn tmp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!(
        "rune-upd-dr3x-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn product_spec_shortcut_file_name_rejects_invalid_and_reserved_names() {
    let valid_base = crate::win_install::ProductSpec::new(
        "Acme Dev",
        "com.example.acme.dev",
        "acme.exe",
        "1.0.0",
    );
    let invalid_cases = [
        "",
        "   ",
        ".",
        "..",
        "../evil",
        r"a\b",
        "a/b",
        "CON",
        "con",
        "CON.txt",
        "PRN",
        "AUX",
        "NUL",
        "COM1",
        "com9.lnk",
        "LPT1",
        "lpt9",
        "bad:name",
        "bad*name",
        "bad?name",
        "bad\"name",
        "bad<name",
        "bad>name",
        "bad|name",
        "trailing.",
        "trailing ",
        "has\0nul",
        "ctrl\x07bell",
    ];
    for bad in invalid_cases {
        let with_override = valid_base.clone().with_shortcut_basename(bad);
        assert!(
            with_override.shortcut_file_name().is_err(),
            "override {bad:?} must be rejected"
        );
        let with_fallback =
            crate::win_install::ProductSpec::new(bad, "com.example.acme", "acme.exe", "1.0.0");
        assert!(
            with_fallback.shortcut_file_name().is_err(),
            "fallback name {bad:?} must be rejected"
        );
    }
}

#[test]
fn update_store_modify_never_overwrites_on_failed_load_and_is_concurrent_safe() {
    struct FailingLoadStore {
        saves: AtomicUsize,
    }
    impl UpdateStore for FailingLoadStore {
        fn load(&self) -> Result<StoreData, UpdateError> {
            Err(UpdateError::io("transient disk read error"))
        }
        fn save(&self, _data: &StoreData) -> Result<(), UpdateError> {
            self.saves.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let failing = Arc::new(FailingLoadStore {
        saves: AtomicUsize::new(0),
    });
    assert!(failing.modify(&mut |_| true).is_err());
    assert_eq!(failing.saves.load(Ordering::SeqCst), 0);

    let dir = tmp_dir("corrupt-store");
    let store_path = dir.join("updater-store.json");
    let original_corrupt = "{corrupt-not-json";
    std::fs::write(&store_path, original_corrupt).unwrap();
    let fstore = Arc::new(FileUpdateStore::new(&store_path));

    struct OneFailPlatform(Mutex<Option<LastApplyFailure>>);
    impl Platform for OneFailPlatform {
        fn version(&self) -> &str {
            "1.0.0"
        }
        fn check(&self) -> Result<Option<Target>, String> {
            Ok(None)
        }
        fn stage(&self, _r: Report<'_>) -> Result<(), String> {
            Ok(())
        }
        fn install(&self) -> Result<(), String> {
            Ok(())
        }
        fn take_last_apply_failure(&self) -> Option<LastApplyFailure> {
            self.0.lock().unwrap().take()
        }
    }

    let mut cfg = UpdaterConfig::new("acme", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    let plat = Arc::new(OneFailPlatform(Mutex::new(Some(LastApplyFailure {
        version: "2.0.0".to_owned(),
        digest: Some("abc".to_owned()),
        kind: ApplyFailureKind::MechanismBlocked,
        message: "blocked".to_owned(),
    }))));
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(fstore.clone()),
        None,
        None,
        None,
    );
    poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Error(_)));
    drop(svc);
    assert_eq!(
        std::fs::read_to_string(&store_path).unwrap(),
        original_corrupt,
        "corrupt store on disk must never be overwritten when load() fails"
    );

    let good_path = dir.join("good-store.json");
    let good_store = Arc::new(FileUpdateStore::new(&good_path));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let s = good_store.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..5 {
                s.modify(&mut |data| {
                    data.record_apply_failure(
                        "2.0.0",
                        Some("sha-concurrent"),
                        ApplyFailureKind::MechanismBlocked,
                    );
                    true
                })
                .unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(good_store.load().unwrap().failed_apply.unwrap().count, 40);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn differing_checked_primary_vs_staged_fallback_digest_quarantines_actual_staged_payload() {
    struct SplitDigestPlatform {
        checked_digest: Mutex<String>,
        staged_digest_on_stage: Mutex<String>,
        active_staged: Mutex<Option<String>>,
        stage_calls: AtomicUsize,
        install_calls: AtomicUsize,
        ioq_calls: AtomicUsize,
    }

    impl Platform for SplitDigestPlatform {
        fn version(&self) -> &str {
            "1.0.0"
        }
        fn check(&self) -> Result<Option<Target>, String> {
            Ok(Some(Target::Restart("2.0.0".to_owned())))
        }
        fn stage(&self, _report: Report<'_>) -> Result<(), String> {
            self.stage_calls.fetch_add(1, Ordering::SeqCst);
            let actual = self.staged_digest_on_stage.lock().unwrap().clone();
            *self.active_staged.lock().unwrap() = Some(actual);
            Ok(())
        }
        fn install(&self) -> Result<(), String> {
            self.install_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn supports_install_on_quit(&self) -> bool {
            true
        }
        fn installs_on_quit(&self) -> bool {
            true
        }
        fn install_on_quit(&self) {
            self.ioq_calls.fetch_add(1, Ordering::SeqCst);
        }
        fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
            Some((
                "2.0.0".to_owned(),
                Some(self.checked_digest.lock().unwrap().clone()),
            ))
        }
        fn staged_digest(&self) -> Option<String> {
            self.active_staged.lock().unwrap().clone()
        }
    }

    let mut initial = StoreData::default();
    initial.record_apply_failure(
        "2.0.0",
        Some("digest-B"),
        ApplyFailureKind::ReplacementCrashed,
    );
    let store = Arc::new(MemoryUpdateStore::new(initial));

    let plat = Arc::new(SplitDigestPlatform {
        checked_digest: Mutex::new("digest-A".to_owned()),
        staged_digest_on_stage: Mutex::new("digest-B".to_owned()),
        active_staged: Mutex::new(None),
        stage_calls: AtomicUsize::new(0),
        install_calls: AtomicUsize::new(0),
        ioq_calls: AtomicUsize::new(0),
    });
    let plat_ref = plat.clone();

    let mut cfg = UpdaterConfig::new("acme", "1.0.0");
    cfg.auto_check = true;
    cfg.initial_delay = Duration::ZERO;
    cfg.check_interval = Duration::from_secs(600);
    cfg.auto_install_on_ready = true;
    cfg.install_on_quit = true;

    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(store.clone()),
        None,
        None,
        None,
    );

    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert_eq!(plat_ref.stage_calls.load(Ordering::SeqCst), 1);
    std::thread::sleep(Duration::from_millis(40));
    svc.poll();
    assert_eq!(
        svc.pending_quit_consent(),
        None,
        "actual staged fallback digest-B is quarantined; auto_install_on_ready must be suppressed"
    );
    assert_eq!(plat_ref.install_calls.load(Ordering::SeqCst), 0);
    assert!(
        !svc.installs_on_quit(),
        "actual staged fallback digest-B is quarantined; install_on_quit must be suppressed"
    );
    assert!(!svc.quitting());
    svc.finish_quit();
    assert_eq!(plat_ref.ioq_calls.load(Ordering::SeqCst), 0);

    let plat2 = Arc::new(SplitDigestPlatform {
        checked_digest: Mutex::new("digest-A".to_owned()),
        staged_digest_on_stage: Mutex::new("digest-C".to_owned()),
        active_staged: Mutex::new(None),
        stage_calls: AtomicUsize::new(0),
        install_calls: AtomicUsize::new(0),
        ioq_calls: AtomicUsize::new(0),
    });
    let mut svc2 = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat2)),
        Some(store),
        None,
        None,
        None,
    );
    poll_until(&mut svc2, |s| s.pending_quit_consent().is_some());
    let attempt = svc2.pending_quit_consent().unwrap();
    svc2.cancel_quit(attempt);
    poll_until(&mut svc2, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert!(svc2.installs_on_quit());
}

#[test]
fn restart_fallback_requires_two_mechanism_blocked_strikes_intact_install_and_canonical_url() {
    struct FailingInstallPlatform {
        fail_kind: Mutex<Option<ApplyFailureKind>>,
        intact: AtomicBool,
        url: Mutex<Option<String>>,
        last_failure: Mutex<Option<LastApplyFailure>>,
    }
    impl Platform for FailingInstallPlatform {
        fn version(&self) -> &str {
            "1.0.0"
        }
        fn check(&self) -> Result<Option<Target>, String> {
            Ok(Some(Target::Restart("2.0.0".to_owned())))
        }
        fn stage(&self, _r: Report<'_>) -> Result<(), String> {
            Ok(())
        }
        fn install(&self) -> Result<(), String> {
            if let Some(kind) = *self.fail_kind.lock().unwrap() {
                *self.last_failure.lock().unwrap() = Some(LastApplyFailure {
                    version: "2.0.0".to_owned(),
                    digest: Some("sha-200".to_owned()),
                    kind,
                    message: "failed".to_owned(),
                });
            }
            Err("install failed".to_owned())
        }
        fn fallback_download_url(&self) -> Option<String> {
            self.url.lock().unwrap().clone()
        }
        fn is_install_intact(&self) -> bool {
            self.intact.load(Ordering::SeqCst)
        }
        fn take_last_apply_failure(&self) -> Option<LastApplyFailure> {
            self.last_failure.lock().unwrap().take()
        }
        fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
            Some(("2.0.0".to_owned(), Some("sha-200".to_owned())))
        }
        fn staged_digest(&self) -> Option<String> {
            Some("sha-200".to_owned())
        }
    }

    let run_install = |svc: &mut UpdaterService| {
        let t = svc.install();
        poll_until(svc, |s| s.pending_quit_consent().is_some());
        let a = svc.pending_quit_consent().unwrap();
        svc.approve_quit(a);
        poll_until(svc, |s| !matches!(s.snapshot().state, View::Installing(_)));
        let _ = svc.take_answer(t);
    };

    let store = Arc::new(MemoryUpdateStore::default());
    let plat = Arc::new(FailingInstallPlatform {
        fail_kind: Mutex::new(Some(ApplyFailureKind::MechanismBlocked)),
        intact: AtomicBool::new(true),
        url: Mutex::new(Some("https://example.test/acme-setup.exe".to_owned())),
        last_failure: Mutex::new(None),
    });
    let mut cfg = UpdaterConfig::new("acme", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(store.clone()),
        None,
        None,
        None,
    );
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });

    run_install(&mut svc);
    assert_eq!(
        svc.snapshot().state,
        View::Ready("2.0.0".to_owned()),
        "Strike 1 MUST NOT emit RestartFallback"
    );
    assert_eq!(store.load().unwrap().failed_apply.unwrap().count, 1);

    run_install(&mut svc);
    assert_eq!(
        svc.snapshot().state,
        View::DownloadRequired("2.0.0".to_owned()),
        "Strike 2 MechanismBlocked with intact install + URL MUST emit RestartFallback"
    );
    assert_eq!(store.load().unwrap().failed_apply.unwrap().count, 2);
    drop(svc);

    let store2 = Arc::new(MemoryUpdateStore::default());
    let plat2 = Arc::new(FailingInstallPlatform {
        fail_kind: Mutex::new(Some(ApplyFailureKind::VerificationFailed)),
        intact: AtomicBool::new(true),
        url: Mutex::new(Some("https://example.test/acme-setup.exe".to_owned())),
        last_failure: Mutex::new(None),
    });
    let mut svc2 = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat2)),
        Some(store2),
        None,
        None,
        None,
    );
    poll_until(&mut svc2, |s| s.snapshot().state == View::Idle);
    let _ = svc2.check();
    poll_until(&mut svc2, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    run_install(&mut svc2);
    run_install(&mut svc2);
    assert_eq!(svc2.snapshot().state, View::Ready("2.0.0".to_owned()));
    drop(svc2);

    for (intact, url) in [
        (
            false,
            Some("https://example.test/acme-setup.exe".to_owned()),
        ),
        (true, Some("   ".to_owned())),
        (true, None),
    ] {
        let st = Arc::new(MemoryUpdateStore::default());
        let p = Arc::new(FailingInstallPlatform {
            fail_kind: Mutex::new(Some(ApplyFailureKind::MechanismBlocked)),
            intact: AtomicBool::new(intact),
            url: Mutex::new(url),
            last_failure: Mutex::new(None),
        });
        let mut s =
            UpdaterService::start(&cfg, Box::new(move || Some(p)), Some(st), None, None, None);
        poll_until(&mut s, |u| u.snapshot().state == View::Idle);
        let _ = s.check();
        poll_until(&mut s, |u| {
            u.snapshot().state == View::Ready("2.0.0".to_owned())
        });
        run_install(&mut s);
        run_install(&mut s);
        assert_eq!(s.snapshot().state, View::Ready("2.0.0".to_owned()));
    }
}

struct ArchiveOnlyFeed(&'static str);
impl Feed for ArchiveOnlyFeed {
    fn id(&self) -> &str {
        "archive-only"
    }
    fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        Ok(FeedOutcome::Available(Box::new(FeedCandidate {
            offer: UpdateOffer {
                version: "2.0.0".to_owned(),
                channel: BuildChannel::Dev,
                sequence: None,
                notes: None,
                delivery: DeliveryMode::InAppRestart,
                payload: Some(Payload {
                    url: "https://example.test/acme-2.0.0.tar.zst".to_owned(),
                    checksum: Checksum::from_hex_sha256(&"11".repeat(32)).unwrap(),
                    size: 128,
                    format: PayloadFormat::TarZst,
                    signature: None,
                    deltas: Vec::new(),
                }),
            },
            app: "acme".to_owned(),
            artifact: "desktop".to_owned(),
            channel: "dev".to_owned(),
            target_key: self.0.to_owned(),
            fallback: None,
            fallback_target_key: None,
            alternate_sha256s: Vec::new(),
            required: false,
            rollout_percent: 100,
        })))
    }
}

struct OfflineTransport;
impl Transport for OfflineTransport {
    fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        Err(TransportError::Policy("offline".into()))
    }
}

#[test]
fn rollback_failed_error_kind_is_distinct_from_handoff() {
    let err = UpdateError::rollback_failed("could not restore previous bundle");
    assert!(matches!(err.kind(), UpdateErrorKind::RollbackFailed(_)));
    assert_eq!(err.to_string(), "could not restore previous bundle");
}

#[cfg(all(target_os = "linux", feature = "in-app"))]
#[test]
fn linux_strict_canonical_installer_url_never_degrades_to_tar_zst() {
    use crate::hooks::DefaultHooks;
    use crate::linux::Linux;
    use crate::linux::detect::LinuxUpdateConfig;
    use crate::linux::unpacked::{INSTALL_SCHEMA, InstallReceipt, write_install_receipt};

    let root = tmp_dir("lin-strict-url");
    let updates = root.join("updates");
    let install = root.join("install");
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::create_dir_all(install.join("bin")).unwrap();
    let exe = install.join("bin/acme");
    std::fs::write(&exe, b"bin").unwrap();
    write_install_receipt(
        &install,
        &InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: "dev".to_owned(),
            installed_at: 1,
            xdg_registered: false,
            installed_icons: Vec::new(),
        },
    )
    .unwrap();

    let mut u = UpdaterConfig::new("Acme", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_updates_dir(&updates);
    u.trust.signature_mode = crate::trust::SignatureMode::Disabled;
    let cfg = LinuxUpdateConfig::from_updater(&u).with_package_name("acme");
    let mut data = StoreData::default();
    data.record_apply_failure("2.0.0", None, ApplyFailureKind::MechanismBlocked);
    data.record_apply_failure("2.0.0", None, ApplyFailureKind::MechanismBlocked);
    let store = Arc::new(MemoryUpdateStore::new(data));
    let target_key = if cfg!(target_arch = "aarch64") {
        "linux-arm64-zst"
    } else {
        "linux-x64-zst"
    };
    let plat = Linux::new(
        &exe,
        cfg,
        Arc::new(ArchiveOnlyFeed(target_key)),
        Arc::new(OfflineTransport),
        store,
        Arc::new(DefaultHooks),
    )
    .unwrap();
    assert_eq!(
        plat.check().unwrap(),
        Some(Target::Restart("2.0.0".to_owned()))
    );
    assert_eq!(plat.fallback_download_url(), None);
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(all(target_os = "macos", feature = "in-app"))]
#[test]
fn macos_strict_canonical_installer_url_never_degrades_to_tar_zst() {
    use crate::engine::UpdateEngine;
    use crate::hooks::DefaultHooks;
    use crate::macos::{MacPlatform, MacUpdateConfig};

    let root = tmp_dir("mac-strict-url");
    let updates = root.join("updates");
    let app = root.join("Acme.app");
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    let exe = app.join("Contents/MacOS/Acme");
    std::fs::write(&exe, b"bin").unwrap();
    std::fs::write(
        app.join("Contents/Info.plist"),
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
            "<plist version=\"1.0\"><dict>",
            "<key>CFBundleIdentifier</key><string>com.example.acme</string>",
            "<key>CFBundleShortVersionString</key><string>1.0.0</string>",
            "<key>CFBundleExecutable</key><string>Acme</string>",
            "</dict></plist>"
        ),
    )
    .unwrap();

    let mut cfg = UpdaterConfig::new("Acme", "1.0.0").with_updates_dir(&updates);
    cfg.bundle_id = "com.example.acme".to_owned();
    cfg.trust.signature_mode = crate::trust::SignatureMode::Disabled;
    let mut data = StoreData::default();
    data.record_apply_failure("2.0.0", None, ApplyFailureKind::MechanismBlocked);
    data.record_apply_failure("2.0.0", None, ApplyFailureKind::MechanismBlocked);
    let store = Arc::new(MemoryUpdateStore::new(data));
    let engine = Arc::new(UpdateEngine::new(
        cfg.clone(),
        Arc::new(ArchiveOnlyFeed("macos-arm64-zst")),
        Arc::new(OfflineTransport),
        store.clone(),
    ));
    let mut mac_cfg = MacUpdateConfig::default();
    mac_cfg.skip_gatekeeper = true;
    let plat = MacPlatform::from_bundle(
        &exe,
        cfg,
        mac_cfg,
        Some(engine),
        store,
        Arc::new(DefaultHooks),
    )
    .unwrap();
    assert_eq!(
        plat.check().unwrap(),
        Some(Target::Restart("2.0.0".to_owned()))
    );
    assert_eq!(plat.fallback_download_url(), None);
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(all(windows, feature = "in-app"))]
#[test]
fn windows_strict_canonical_url_and_rollback_skips_post_publish_refresh_hook() {
    use crate::apply::WindowsApplyArgs;
    use crate::windows::receipt::take_apply_failure_info;
    use crate::windows::supervisor::{SupervisorConfig, run_apply_args};
    use crate::windows::{WindowsOptions, WindowsPlatform};

    let root = tmp_dir("win-strict-and-rb");
    let app_root = root.join("Acme");
    let updates = root.join("updates");
    std::fs::create_dir_all(&app_root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    let exe = app_root.join("acme.exe");
    std::fs::write(&exe, b"MZ-v1").unwrap();

    let mut cfg = UpdaterConfig::new("Acme", "1.0.0").with_updates_dir(&updates);
    cfg.trust.signature_mode = crate::trust::SignatureMode::Disabled;
    cfg.trust.windows_publisher = crate::trust::WindowsPublisherPolicy::Disabled;
    let mut data = StoreData::default();
    data.record_apply_failure("2.0.0", None, ApplyFailureKind::MechanismBlocked);
    data.record_apply_failure("2.0.0", None, ApplyFailureKind::MechanismBlocked);
    let store = Arc::new(MemoryUpdateStore::new(data));
    let plat = WindowsPlatform::build(
        &exe,
        cfg,
        Arc::new(ArchiveOnlyFeed("windows-x64-zst")),
        Arc::new(OfflineTransport),
        Some(store),
        None,
        WindowsOptions {
            force_owned: true,
            external_installer_url: Some("   ".to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        plat.check().unwrap(),
        Some(Target::Restart("2.0.0".to_owned()))
    );
    assert_eq!(plat.fallback_download_url(), None);

    // Real replacement crash rollback: spawn copied `cmd.exe /C exit 1` -> NewFailedBeforeReady -> rollback!
    let staged = root.join(".Acme.ready-99-2.0.0");
    std::fs::create_dir_all(&staged).unwrap();
    let cmd_exe = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));
    std::fs::copy(&cmd_exe, staged.join("acme.exe")).unwrap();

    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hook_calls_cb = hook_calls.clone();
    let sup_cfg = SupervisorConfig {
        on_post_publish_refresh: Some(Arc::new(move |_| {
            hook_calls_cb.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        })),
        ready_timeout: Some(Duration::from_secs(3)),
        ..Default::default()
    };
    let args = WindowsApplyArgs {
        wait: 0,
        root: app_root.clone(),
        staged,
        exe: "acme.exe".to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "crash-sha-99".to_owned(),
        updates: updates.clone(),
        cwd: root.clone(),
        relaunch: true,
        rest: vec!["/C".into(), "exit".into(), "1".into()],
    };
    assert_eq!(run_apply_args(&args, &sup_cfg), 1);
    assert_eq!(
        hook_calls.load(Ordering::SeqCst),
        0,
        "rollback path must NEVER invoke on_post_publish_refresh"
    );
    assert_eq!(
        std::fs::read(&exe).unwrap(),
        b"MZ-v1",
        "rollback must restore previous executable"
    );
    let failure = take_apply_failure_info(&updates, "1.0.0", None, None).unwrap();
    assert_eq!(failure.kind, ApplyFailureKind::ReplacementCrashed);
    assert_eq!(failure.digest.as_deref(), Some("crash-sha-99"));

    std::fs::remove_dir_all(&root).ok();
}
