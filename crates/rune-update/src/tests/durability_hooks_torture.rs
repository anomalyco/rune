//! Focused regression & torture suite for `rune-update` durability and host-parity hooks:
//! 1. Windows Attempt-1 KTM/TxF `6700..=6899` error-range fallback.
//! 2. `ApplyFailureKind` + `FailedApply` persistence, crash quarantine, and 2-strike
//!    `MechanismBlocked` manual installer escape hatch across Linux, macOS, and Windows.
//! 3. Linux mount-only `package_name` sibling check (`is_positive_gui_exe`).
//! 4. Linux per-channel receipt ownership and legacy receipt-backed `$XDG_DATA_HOME/<pkg>-app`.
//! 5. Windows `SupervisorConfig::on_post_publish_refresh` and `ProductSpec::shortcut_basename`.
//! 6. `initial_delay == Duration::ZERO` immediate first scheduled tick.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::UpdaterConfig;
use crate::feed::{CheckCtx, Feed, FeedCandidate, FeedOutcome};
use crate::machine::{Target, View};
use crate::model::{
    BuildChannel, Checksum, DeliveryMode, Payload, PayloadFormat, UpdateError, UpdateOffer,
};
use crate::platform::{LastApplyFailure, Platform, Report};
use crate::service::UpdaterService;
use crate::store::{ApplyFailureKind, FailedApply, MemoryUpdateStore, StoreData, UpdateStore};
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
            "timed out waiting for UpdaterService state; current={:?}",
            svc.snapshot().state
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn tmp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!(
        "rune-upd-dr3-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct StaticTestFeed {
    target_key: &'static str,
    ext_key: &'static str,
    ext_url: &'static str,
}

impl Feed for StaticTestFeed {
    fn id(&self) -> &str {
        "static-dr3-test"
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
                    checksum: Checksum::from_hex_sha256(&"ab".repeat(32)).unwrap(),
                    size: 128,
                    format: PayloadFormat::TarZst,
                    signature: None,
                    deltas: Vec::new(),
                }),
            },
            app: "acme".to_owned(),
            artifact: "desktop".to_owned(),
            channel: "dev".to_owned(),
            target_key: self.target_key.to_owned(),
            fallback: None,
            fallback_target_key: None,
            alternate_sha256s: Vec::new(),
            required: false,
            rollout_percent: 100,
        })))
    }
    fn external_artifact_url(&self, _ctx: &CheckCtx<'_>, target_slug: &str) -> Option<String> {
        (target_slug == self.ext_key).then(|| self.ext_url.to_owned())
    }
}

struct DummyTransport;
impl Transport for DummyTransport {
    fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        Err(TransportError::Policy("offline".into()))
    }
}

fn assert_two_strike_policy(plat: &dyn Platform, store: &MemoryUpdateStore, expected_url: &str) {
    // Strike 1 (`MechanismBlocked`, count=1) stays Target::Restart.
    let mut d = StoreData::default();
    d.record_apply_failure("2.0.0", None, ApplyFailureKind::MechanismBlocked);
    store.save(&d).unwrap();
    assert_eq!(
        plat.check().unwrap(),
        Some(Target::Restart("2.0.0".to_owned()))
    );

    // Strike 2 (`MechanismBlocked`, count=2) with intact install + canonical URL -> Target::External.
    d.record_apply_failure("2.0.0", None, ApplyFailureKind::MechanismBlocked);
    store.save(&d).unwrap();
    assert_eq!(
        plat.check().unwrap(),
        Some(Target::External {
            version: "2.0.0".to_owned(),
            url: expected_url.to_owned(),
        })
    );

    // ReplacementCrashed, VerificationFailed, RollbackFailed NEVER degrade to Target::External.
    for kind in [
        ApplyFailureKind::ReplacementCrashed,
        ApplyFailureKind::VerificationFailed,
        ApplyFailureKind::RollbackFailed,
    ] {
        let mut other = StoreData::default();
        other.record_apply_failure("2.0.0", None, kind);
        other.record_apply_failure("2.0.0", None, kind);
        store.save(&other).unwrap();
        assert_eq!(
            plat.check().unwrap(),
            Some(Target::Restart("2.0.0".to_owned())),
            "{kind:?} must never degrade to Target::External"
        );
    }
}

#[test]
fn store_data_failed_apply_json_compat_and_policy() {
    let v1: StoreData = crate::json::from_str(r#"{"ready_version":"1.2.3"}"#).unwrap();
    assert_eq!(v1.failed_apply, None);

    let legacy: FailedApply = crate::json::from_str(r#"{"version":"2.0.0","count":2}"#).unwrap();
    assert_eq!(legacy.kind, ApplyFailureKind::MechanismBlocked);
    assert_eq!(legacy.digest, None);
    assert!(legacy.is_mechanism_blocked("2.0.0"));
    assert!(!legacy.is_quarantined("2.0.0", None));

    let mut data = StoreData::default();
    data.record_apply_failure("2.0.0", Some("aaa"), ApplyFailureKind::MechanismBlocked);
    assert!(!data.is_mechanism_blocked("2.0.0"));
    data.record_apply_failure("2.0.0", Some("AAA"), ApplyFailureKind::MechanismBlocked);
    assert!(data.is_mechanism_blocked("2.0.0"));
    assert_eq!(data.failed_apply.as_ref().unwrap().count, 2);

    // Different digest resets count to 1.
    data.record_apply_failure("2.0.0", Some("bbb"), ApplyFailureKind::MechanismBlocked);
    assert_eq!(data.failed_apply.as_ref().unwrap().count, 1);
    assert!(!data.is_mechanism_blocked("2.0.0"));

    // ReplacementCrashed quarantines exact (version, digest) at count >= 1.
    data.record_apply_failure("2.0.0", Some("ccc"), ApplyFailureKind::ReplacementCrashed);
    assert!(data.is_quarantined("2.0.0", Some("ccc")));
    assert!(data.is_quarantined("2.0.0", Some("CCC")));
    assert!(!data.is_quarantined("2.0.0", Some("ddd")));
    assert!(!data.is_quarantined("2.0.1", Some("ccc")));
    assert!(!data.is_mechanism_blocked("2.0.0"));

    for kind in [
        ApplyFailureKind::VerificationFailed,
        ApplyFailureKind::RollbackFailed,
    ] {
        data.record_apply_failure("2.0.0", Some("ccc"), kind);
        data.record_apply_failure("2.0.0", Some("ccc"), kind);
        assert!(!data.is_quarantined("2.0.0", Some("ccc")));
        assert!(!data.is_mechanism_blocked("2.0.0"));
    }

    assert!(!data.clear_failed_apply_if_succeeded("1.0.0"));
    // Unknown installed digest must fail closed when failed_apply carries a digest.
    assert!(!data.clear_failed_apply_if_succeeded("2.0.0"));
    data.installed_release = Some(crate::store::InstalledRelease {
        version: "2.0.0".to_owned(),
        sha256: "ccc".to_owned(),
        sequence: None,
    });
    assert!(data.clear_failed_apply_if_succeeded("2.0.0"));
    assert_eq!(data.failed_apply, None);
}

#[test]
fn product_spec_shortcut_basename_avoids_sibling_collision() {
    let base = crate::win_install::ProductSpec::new(
        "Acme Dev",
        "com.example.acme.dev",
        "acme-desktop.exe",
        "1.0.0",
    );
    assert_eq!(base.shortcut_basename, None);
    assert_eq!(base.shortcut_file_name().unwrap(), "Acme Dev.lnk");

    let local = base
        .clone()
        .with_app_id("com.example.acme.local")
        .with_shortcut_basename("Acme Dev (Local)");
    assert_eq!(local.shortcut_basename.as_deref(), Some("Acme Dev (Local)"));
    assert_eq!(local.shortcut_file_name().unwrap(), "Acme Dev (Local).lnk");
    assert_ne!(
        local.shortcut_file_name().unwrap(),
        base.shortcut_file_name().unwrap()
    );

    let blank = base.clone().with_shortcut_basename("   ");
    assert!(blank.shortcut_file_name().is_err());
}

#[cfg(all(windows, feature = "local-tx"))]
#[test]
fn windows_txf_error_range_fallback_covers_6700_to_6899() {
    use crate::tx::windows::{tx_not_supported, tx_not_supported_code};

    for code in [1_u32, 50, 6700, 6704, 6706, 6716, 6722, 6805, 6899] {
        assert!(tx_not_supported_code(code), "code {code} must fall back");
        assert!(tx_not_supported(&std::io::Error::from_raw_os_error(
            code as i32
        )));
    }
    // 6705 (ERROR_TRANSACTION_ALREADY_COMMITTED) + non-KTM errors must NOT trigger Plain fallback!
    for code in [5_u32, 32, 33, 6699, 6705, 6900] {
        assert!(
            !tx_not_supported_code(code),
            "code {code} must NOT trigger TxF fallback"
        );
        assert!(!tx_not_supported(&std::io::Error::from_raw_os_error(
            code as i32
        )));
    }
}

struct MockOfferPlatform {
    current: String,
    offer: Mutex<Option<(String, String)>>,
    last_failure: Mutex<Option<LastApplyFailure>>,
    fail_install: AtomicBool,
    check_calls: AtomicUsize,
    stage_calls: AtomicUsize,
    install_calls: AtomicUsize,
    ioq_calls: AtomicUsize,
}

impl MockOfferPlatform {
    fn new(version: &str, digest: &str, failure: Option<LastApplyFailure>) -> Arc<Self> {
        Arc::new(Self {
            current: "1.0.0".to_owned(),
            offer: Mutex::new(Some((version.to_owned(), digest.to_owned()))),
            last_failure: Mutex::new(failure),
            fail_install: AtomicBool::new(false),
            check_calls: AtomicUsize::new(0),
            stage_calls: AtomicUsize::new(0),
            install_calls: AtomicUsize::new(0),
            ioq_calls: AtomicUsize::new(0),
        })
    }

    fn set_offer(&self, version: &str, digest: &str) {
        *self.offer.lock().unwrap() = Some((version.to_owned(), digest.to_owned()));
    }
}

impl Platform for MockOfferPlatform {
    fn version(&self) -> &str {
        &self.current
    }
    fn check(&self) -> Result<Option<Target>, String> {
        self.check_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .offer
            .lock()
            .unwrap()
            .as_ref()
            .map(|(v, _)| Target::Restart(v.clone())))
    }
    fn stage(&self, _report: Report<'_>) -> Result<(), String> {
        self.stage_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn install(&self) -> Result<(), String> {
        self.install_calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_install.load(Ordering::SeqCst) {
            return Err("locked target".to_owned());
        }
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
    fn take_last_apply_failure(&self) -> Option<LastApplyFailure> {
        self.last_failure.lock().unwrap().take()
    }
    fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
        self.offer
            .lock()
            .unwrap()
            .as_ref()
            .map(|(v, d)| (v.clone(), Some(d.clone())))
    }
}

#[test]
fn initial_delay_zero_fires_immediate_scheduled_check_while_auto_check_false_stays_disabled() {
    let mut cfg = UpdaterConfig::new("acme", "1.0.0");
    cfg.auto_check = true;
    cfg.initial_delay = Duration::ZERO;
    cfg.check_interval = Duration::from_secs(600);
    let plat = MockOfferPlatform::new("2.0.0", "sha-200", None);
    let plat_ref = plat.clone();
    let mut svc = UpdaterService::start(&cfg, Box::new(move || Some(plat)), None, None, None, None);
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert_eq!(plat_ref.check_calls.load(Ordering::SeqCst), 1);
    assert_eq!(plat_ref.stage_calls.load(Ordering::SeqCst), 1);
    drop(svc);

    let mut cfg_off = UpdaterConfig::new("acme", "1.0.0");
    cfg_off.auto_check = false;
    cfg_off.initial_delay = Duration::ZERO;
    cfg_off.check_interval = Duration::from_secs(600);
    let plat_off = MockOfferPlatform::new("2.0.0", "sha-200", None);
    let plat_off_ref = plat_off.clone();
    let mut svc_off = UpdaterService::start(
        &cfg_off,
        Box::new(move || Some(plat_off)),
        None,
        None,
        None,
        None,
    );
    poll_until(&mut svc_off, |s| s.snapshot().state == View::Idle);
    std::thread::sleep(Duration::from_millis(60));
    svc_off.poll();
    assert_eq!(plat_off_ref.check_calls.load(Ordering::SeqCst), 0);
    assert_eq!(svc_off.snapshot().state, View::Idle);
}

#[test]
fn crash_quarantine_suppresses_auto_stage_auto_install_and_ioq_but_accepts_new_digest_and_version()
{
    let store = Arc::new(MemoryUpdateStore::default());
    let plat = MockOfferPlatform::new(
        "2.0.0",
        "sha-crash",
        Some(LastApplyFailure {
            version: "2.0.0".to_owned(),
            digest: Some("sha-crash".to_owned()),
            kind: ApplyFailureKind::ReplacementCrashed,
            message: "Could not install 2.0.0: replacement exited before Frame 1".to_owned(),
        }),
    );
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
        plat_ref.check_calls.load(Ordering::SeqCst) >= 1 && s.snapshot().state == View::UpToDate
    });
    assert_eq!(plat_ref.stage_calls.load(Ordering::SeqCst), 0);
    assert_eq!(plat_ref.install_calls.load(Ordering::SeqCst), 0);
    assert!(
        store
            .load()
            .unwrap()
            .is_quarantined("2.0.0", Some("sha-crash"))
    );

    // Manual check stages to Ready, yet auto_install_on_ready & install_on_quit stay suppressed.
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    std::thread::sleep(Duration::from_millis(40));
    svc.poll();
    assert_eq!(svc.pending_quit_consent(), None);
    assert_eq!(plat_ref.install_calls.load(Ordering::SeqCst), 0);
    assert!(!svc.installs_on_quit());
    assert!(!svc.quitting());
    svc.finish_quit();
    assert_eq!(plat_ref.ioq_calls.load(Ordering::SeqCst), 0);

    // Same version with a DIFFERENT digest ("sha-fixed") is accepted cleanly.
    let plat2 = MockOfferPlatform::new("2.0.0", "sha-fixed", None);
    let plat2_ref = plat2.clone();
    let mut svc2 = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat2)),
        Some(store.clone()),
        None,
        None,
        None,
    );
    poll_until(&mut svc2, |s| s.pending_quit_consent().is_some());
    assert_eq!(plat2_ref.stage_calls.load(Ordering::SeqCst), 1);
    let attempt = svc2.pending_quit_consent().unwrap();
    svc2.cancel_quit(attempt);
    poll_until(&mut svc2, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert!(svc2.installs_on_quit());
    drop(svc2);

    // Newer version ("2.0.1") with any digest is accepted cleanly.
    let plat3 = MockOfferPlatform::new("2.0.1", "sha-crash", None);
    let plat3_ref = plat3.clone();
    let mut svc3 = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat3)),
        Some(store),
        None,
        None,
        None,
    );
    poll_until(&mut svc3, |s| s.pending_quit_consent().is_some());
    assert_eq!(plat3_ref.stage_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn in_process_install_failure_increments_mechanism_blocked_strikes() {
    let store = Arc::new(MemoryUpdateStore::default());
    let plat = MockOfferPlatform::new("2.0.0", "sha-200", None);
    plat.fail_install.store(true, Ordering::SeqCst);
    let plat_ref = plat.clone();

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

    for expected in [1_u8, 2] {
        let t = svc.install();
        poll_until(&mut svc, |s| s.pending_quit_consent().is_some());
        let a = svc.pending_quit_consent().unwrap();
        svc.approve_quit(a);
        poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Ready(_)));
        assert!(svc.take_answer(t).is_some());
        assert_eq!(
            store.load().unwrap().failed_apply.as_ref().unwrap().count,
            expected
        );
    }
    assert!(store.load().unwrap().is_mechanism_blocked("2.0.0"));

    // Newer version resets strike counter on failure.
    plat_ref.set_offer("2.1.0", "sha-210");
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.1.0".to_owned())
    });
    let t3 = svc.install();
    poll_until(&mut svc, |s| s.pending_quit_consent().is_some());
    let a3 = svc.pending_quit_consent().unwrap();
    svc.approve_quit(a3);
    poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Ready(_)));
    assert!(svc.take_answer(t3).is_some());
    let fa = store.load().unwrap().failed_apply.unwrap();
    assert_eq!(fa.version, "2.1.0");
    assert_eq!(fa.count, 1);
}

#[cfg(all(target_os = "linux", feature = "in-app"))]
mod linux_tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::{DummyTransport, StaticTestFeed, assert_two_strike_policy, tmp_dir};
    use crate::config::UpdaterConfig;
    use crate::hooks::DefaultHooks;
    use crate::linux::Linux;
    use crate::linux::detect::{LinuxUpdateConfig, is_positive_gui_exe};
    use crate::linux::receipt::{
        APPLY_ERROR_RECEIPT, record_apply_failure_classified, take_apply_failure_info,
    };
    use crate::linux::unpacked::{
        INSTALL_SCHEMA, InstallReceipt, carry_install_receipt, detect_unpacked, install_linux_in,
        read_install_receipt, uninstall_linux_in, write_install_receipt,
    };
    use crate::linux::xdg::XdgPaths;
    use crate::model::BuildChannel;
    use crate::store::{ApplyFailureKind, MemoryUpdateStore};

    fn receipt(channel: &str) -> InstallReceipt {
        InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: channel.to_owned(),
            installed_at: 1,
            xdg_registered: false,
            installed_icons: Vec::new(),
        }
    }

    #[test]
    fn linux_mount_only_package_name_sibling_check() {
        let mut u = UpdaterConfig::new("Acme", "1.0.0");
        u.gui_exe_names = vec!["acme-desktop".to_owned()];
        u.excluded_sibling_binaries = vec!["acme-cli".to_owned()];
        let cfg = LinuxUpdateConfig::from_updater(&u)
            .with_package_name("acme")
            .with_appimage_inner_bin(Some("acme".to_owned()));

        // Standalone CLI sharing package_name MUST NEVER match!
        assert!(!is_positive_gui_exe(
            Path::new("/home/user/.acme/bin/acme"),
            None,
            &cfg
        ));
        assert!(!is_positive_gui_exe(
            Path::new("/usr/local/bin/acme"),
            None,
            &cfg
        ));

        // AppImage mount/extraction trees MUST match!
        assert!(is_positive_gui_exe(
            Path::new("/tmp/.mount_abc123/usr/bin/acme"),
            None,
            &cfg
        ));
        assert!(is_positive_gui_exe(
            Path::new("/tmp/appimage_extracted_xyz/usr/bin/acme"),
            None,
            &cfg
        ));

        // Explicit gui_exe_names and exact unpacked canonical_dest MUST match!
        assert!(is_positive_gui_exe(
            Path::new("/opt/custom/acme-desktop"),
            None,
            &cfg
        ));
        let unpacked = Path::new("/home/user/.local/lib/acme/bin/acme");
        assert!(is_positive_gui_exe(unpacked, Some(unpacked), &cfg));
        assert!(!is_positive_gui_exe(
            Path::new("/tmp/.mount_abc123/usr/bin/acme-cli"),
            None,
            &cfg
        ));
    }

    #[test]
    fn linux_channel_ownership_and_legacy_xdg_data_app_dir() {
        let root = tmp_dir("linux-ch");
        let xdg = XdgPaths::from_root(&root);
        std::fs::create_dir_all(&xdg.data_home).unwrap();
        std::fs::create_dir_all(&xdg.local_bin).unwrap();
        let src_exe = std::env::current_exe().unwrap();

        let make_cfg = |ch: BuildChannel| {
            let u = UpdaterConfig::new("Acme", "1.0.0").with_channels(ch, ch.as_str());
            LinuxUpdateConfig::from_updater(&u)
                .with_package_name("acme")
                .with_forbidden_data_dir("acme")
                .with_legacy_xdg_data_app_dir("acme-app")
        };

        let stable_cfg = make_cfg(BuildChannel::Stable);
        let installed =
            install_linux_in(&stable_cfg, None, Some(&src_exe), false, Some(&xdg)).unwrap();
        assert_eq!(read_install_receipt(&installed).unwrap().channel, "stable");

        // Cross-channel `dev` refuses replace, uninstall, detect, and carry-forward.
        let dev_cfg = make_cfg(BuildChannel::Dev);
        assert!(install_linux_in(&dev_cfg, None, Some(&src_exe), false, Some(&xdg)).is_err());
        assert!(uninstall_linux_in(&dev_cfg, None, Some(&xdg)).is_err());
        assert!(detect_unpacked(&installed.join("bin/acme"), &dev_cfg).is_none());
        let staged_tmp = root.join("staged-carry");
        std::fs::create_dir_all(&staged_tmp).unwrap();
        assert!(carry_install_receipt(&installed, &staged_tmp, &dev_cfg).is_err());

        // Legacy alias `("beta", "dev")` accepts legacy `"beta"` receipt for `dev`.
        write_install_receipt(&installed, &receipt("beta")).unwrap();
        let dev_alias = dev_cfg.clone().with_legacy_channel_alias("beta", "dev");
        assert!(detect_unpacked(&installed.join("bin/acme"), &dev_alias).is_some());
        carry_install_receipt(&installed, &staged_tmp, &dev_alias).unwrap();
        assert_eq!(read_install_receipt(&staged_tmp).unwrap().channel, "dev");
        install_linux_in(&dev_alias, None, Some(&src_exe), false, Some(&xdg)).unwrap();
        assert_eq!(read_install_receipt(&installed).unwrap().channel, "dev");
        uninstall_linux_in(&dev_alias, None, Some(&xdg)).unwrap();

        // Fresh install into `$XDG_DATA_HOME/acme-app` (missing or unreceipted) is REFUSED.
        let legacy_dir = xdg.data_home.join("acme-app");
        assert!(
            install_linux_in(
                &dev_alias,
                Some(&legacy_dir),
                Some(&src_exe),
                false,
                Some(&xdg)
            )
            .is_err()
        );
        std::fs::create_dir_all(&legacy_dir).unwrap();
        assert!(
            install_linux_in(
                &dev_alias,
                Some(&legacy_dir),
                Some(&src_exe),
                false,
                Some(&xdg)
            )
            .is_err()
        );

        // Wrong-channel receipt in `$XDG_DATA_HOME/acme-app` is REFUSED.
        write_install_receipt(&legacy_dir, &receipt("stable")).unwrap();
        assert!(
            install_linux_in(
                &dev_alias,
                Some(&legacy_dir),
                Some(&src_exe),
                false,
                Some(&xdg)
            )
            .is_err()
        );
        assert!(uninstall_linux_in(&dev_alias, Some(&legacy_dir), Some(&xdg)).is_err());

        // Receipt-only `$XDG_DATA_HOME/acme-app` (missing regular owned `bin/acme`) MUST be REFUSED!
        write_install_receipt(&legacy_dir, &receipt("beta")).unwrap();
        assert!(
            install_linux_in(
                &dev_alias,
                Some(&legacy_dir),
                Some(&src_exe),
                false,
                Some(&xdg),
            )
            .is_err()
        );
        assert!(uninstall_linux_in(&dev_alias, Some(&legacy_dir), Some(&xdg)).is_err());

        // Real legacy install (`install.json` + regular owned `bin/acme`) updates & uninstalls cleanly.
        std::fs::create_dir_all(legacy_dir.join("bin")).unwrap();
        std::fs::copy(&src_exe, legacy_dir.join("bin/acme")).unwrap();
        install_linux_in(
            &dev_alias,
            Some(&legacy_dir),
            Some(&src_exe),
            false,
            Some(&xdg),
        )
        .unwrap();
        assert_eq!(read_install_receipt(&legacy_dir).unwrap().channel, "dev");
        uninstall_linux_in(&dev_alias, Some(&legacy_dir), Some(&xdg)).unwrap();
        assert!(!legacy_dir.exists());

        // Forbidden user-data dir `$XDG_DATA_HOME/acme` stays REFUSED even with a matching receipt.
        let forbidden = xdg.data_home.join("acme");
        std::fs::create_dir_all(&forbidden).unwrap();
        write_install_receipt(&forbidden, &receipt("dev")).unwrap();
        assert!(
            install_linux_in(
                &dev_alias,
                Some(&forbidden),
                Some(&src_exe),
                false,
                Some(&xdg)
            )
            .is_err()
        );
        assert!(uninstall_linux_in(&dev_alias, Some(&forbidden), Some(&xdg)).is_err());

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn linux_receipt_compat_and_two_strike_mechanism_blocked_escape_hatch() {
        let root = tmp_dir("linux-2strike");
        let updates = root.join("updates");
        std::fs::create_dir_all(&updates).unwrap();

        std::fs::write(
            updates.join(APPLY_ERROR_RECEIPT),
            r#"{"version":"2.0.0","message":"busy"}"#,
        )
        .unwrap();
        let v1 = take_apply_failure_info(&updates).unwrap();
        assert_eq!(v1.kind, ApplyFailureKind::MechanismBlocked);
        assert_eq!(v1.digest, None);

        record_apply_failure_classified(
            &updates,
            "2.0.0",
            Some("deadbeef"),
            ApplyFailureKind::ReplacementCrashed,
            "exited 139",
        );
        let v2 = take_apply_failure_info(&updates).unwrap();
        assert_eq!(v2.kind, ApplyFailureKind::ReplacementCrashed);
        assert_eq!(v2.digest.as_deref(), Some("deadbeef"));

        let install_root = root.join("install");
        std::fs::create_dir_all(install_root.join("bin")).unwrap();
        let exe = install_root.join("bin/acme");
        std::fs::write(&exe, b"bin").unwrap();
        write_install_receipt(&install_root, &receipt("dev")).unwrap();

        let mut u = UpdaterConfig::new("Acme", "1.0.0")
            .with_channels(BuildChannel::Dev, "dev")
            .with_updates_dir(&updates);
        u.trust.signature_mode = crate::trust::SignatureMode::Disabled;
        let cfg = LinuxUpdateConfig::from_updater(&u).with_package_name("acme");
        let store = Arc::new(MemoryUpdateStore::default());
        let (target_key, ext_key) = if cfg!(target_arch = "aarch64") {
            ("linux-arm64-zst", "linux-arm64-appimage")
        } else {
            ("linux-x64-zst", "linux-x64-appimage")
        };
        let feed = Arc::new(StaticTestFeed {
            target_key,
            ext_key,
            ext_url: "https://example.test/acme-2.0.0.AppImage",
        });
        let plat = Linux::new(
            &exe,
            cfg,
            feed,
            Arc::new(DummyTransport),
            store.clone(),
            Arc::new(DefaultHooks),
        )
        .expect("unpacked Linux platform");
        assert_two_strike_policy(&plat, &store, "https://example.test/acme-2.0.0.AppImage");
        std::fs::remove_dir_all(&root).ok();
    }
}

#[cfg(all(target_os = "macos", feature = "in-app"))]
mod macos_tests {
    use std::sync::Arc;

    use super::{DummyTransport, StaticTestFeed, assert_two_strike_policy, tmp_dir};
    use crate::config::UpdaterConfig;
    use crate::engine::UpdateEngine;
    use crate::hooks::DefaultHooks;
    use crate::macos::receipt::{
        APPLY_ERROR_RECEIPT, record_apply_failure_classified, take_apply_failure_info,
    };
    use crate::macos::{MacPlatform, MacUpdateConfig};
    use crate::store::{ApplyFailureKind, MemoryUpdateStore};

    #[test]
    fn macos_receipt_compat_and_two_strike_mechanism_blocked_escape_hatch() {
        let root = tmp_dir("mac-2strike");
        let updates = root.join("updates");
        std::fs::create_dir_all(&updates).unwrap();

        std::fs::write(
            updates.join(APPLY_ERROR_RECEIPT),
            r#"{"version":"2.0.0","message":"locked"}"#,
        )
        .unwrap();
        let v1 = take_apply_failure_info(&updates).unwrap();
        assert_eq!(v1.kind, ApplyFailureKind::MechanismBlocked);
        assert_eq!(v1.digest, None);

        record_apply_failure_classified(
            &updates,
            "2.0.0",
            Some("cafe1234"),
            ApplyFailureKind::ReplacementCrashed,
            "crashed",
        );
        let v2 = take_apply_failure_info(&updates).unwrap();
        assert_eq!(v2.kind, ApplyFailureKind::ReplacementCrashed);
        assert_eq!(v2.digest.as_deref(), Some("cafe1234"));

        let app = root.join("Acme.app");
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
        let store = Arc::new(MemoryUpdateStore::default());
        let ext_key = if cfg!(target_arch = "aarch64") {
            "macos-arm64-dmg"
        } else {
            "macos-x64-dmg"
        };
        let engine = Arc::new(UpdateEngine::new(
            cfg.clone(),
            Arc::new(StaticTestFeed {
                target_key: "macos-arm64-zst",
                ext_key,
                ext_url: "https://example.test/acme-2.0.0.dmg",
            }),
            Arc::new(DummyTransport),
            store.clone(),
        ));
        let mut mac_cfg = MacUpdateConfig::default();
        mac_cfg.skip_gatekeeper = true;
        let plat = MacPlatform::from_bundle(
            &exe,
            cfg,
            mac_cfg,
            Some(engine),
            store.clone(),
            Arc::new(DefaultHooks),
        )
        .expect("MacPlatform");
        assert_two_strike_policy(&plat, &store, "https://example.test/acme-2.0.0.dmg");
        std::fs::remove_dir_all(&root).ok();
    }
}

#[cfg(all(windows, feature = "in-app"))]
mod windows_tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use super::{DummyTransport, StaticTestFeed, assert_two_strike_policy, tmp_dir};
    use crate::apply::WindowsApplyArgs;
    use crate::config::UpdaterConfig;
    use crate::store::{ApplyFailureKind, MemoryUpdateStore};
    use crate::windows::receipt::{
        APPLY_ERROR_FILE, record_apply_failure_classified, take_apply_failure_info,
    };
    use crate::windows::supervisor::{SupervisorConfig, run_apply_args};
    use crate::windows::{WindowsOptions, WindowsPlatform};

    #[test]
    fn windows_receipt_compat_and_two_strike_mechanism_blocked_escape_hatch() {
        let root = tmp_dir("win-2strike");
        let app_root = root.join("Acme");
        let updates = root.join("updates");
        std::fs::create_dir_all(&app_root).unwrap();
        std::fs::create_dir_all(&updates).unwrap();
        let exe = app_root.join("acme.exe");
        std::fs::write(&exe, b"MZ-bin").unwrap();

        std::fs::write(
            updates.join(APPLY_ERROR_FILE),
            r#"{"version":"2.0.0","error":"sharing violation"}"#,
        )
        .unwrap();
        let v1 = take_apply_failure_info(&updates, "1.0.0", None, None).unwrap();
        assert_eq!(v1.kind, ApplyFailureKind::MechanismBlocked);
        assert_eq!(v1.digest, None);

        record_apply_failure_classified(
            &updates,
            "2.0.0",
            Some("bead5678"),
            ApplyFailureKind::ReplacementCrashed,
            "exited early",
        );
        let v2 = take_apply_failure_info(&updates, "1.0.0", None, None).unwrap();
        assert_eq!(v2.kind, ApplyFailureKind::ReplacementCrashed);
        assert_eq!(v2.digest.as_deref(), Some("bead5678"));

        let mut cfg = UpdaterConfig::new("Acme", "1.0.0").with_updates_dir(&updates);
        cfg.trust.signature_mode = crate::trust::SignatureMode::Disabled;
        cfg.trust.windows_publisher = crate::trust::WindowsPublisherPolicy::Disabled;
        let store = Arc::new(MemoryUpdateStore::default());
        let ext_key = if cfg!(target_arch = "aarch64") {
            "windows-arm64-setup"
        } else {
            "windows-x64-setup"
        };
        let plat = WindowsPlatform::build(
            &exe,
            cfg,
            Arc::new(StaticTestFeed {
                target_key: "windows-x64-zst",
                ext_key,
                ext_url: "https://example.test/acme-2.0.0-setup.exe",
            }),
            Arc::new(DummyTransport),
            Some(store.clone()),
            None,
            WindowsOptions {
                force_owned: true,
                ..Default::default()
            },
        )
        .expect("WindowsPlatform");
        assert_two_strike_policy(
            plat.as_ref(),
            &store,
            "https://example.test/acme-2.0.0-setup.exe",
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn windows_supervisor_on_post_publish_refresh_hook_runs_only_on_success() {
        let root = tmp_dir("win-hook");
        let app_root = root.join("Acme");
        let staged = root.join(".Acme.ready-1-2.0.0");
        let updates = root.join("updates");
        std::fs::create_dir_all(&app_root).unwrap();
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::create_dir_all(&updates).unwrap();
        std::fs::write(app_root.join("acme.exe"), b"v1").unwrap();
        std::fs::write(staged.join("acme.exe"), b"v2").unwrap();

        let seen: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = seen.clone();
        let cfg = SupervisorConfig {
            on_post_publish_refresh: Some(Arc::new(move |p| {
                seen_cb.lock().unwrap().push(p.to_path_buf());
                Ok(true)
            })),
            ..Default::default()
        };

        let fail_args = WindowsApplyArgs {
            wait: 0,
            root: app_root.clone(),
            staged: root.join("missing-stage"),
            exe: "acme.exe".to_owned(),
            version: "2.0.0".to_owned(),
            sha256: "abc123".to_owned(),
            updates: updates.clone(),
            cwd: root.clone(),
            relaunch: false,
            rest: Vec::new(),
        };
        assert_eq!(run_apply_args(&fail_args, &cfg), 1);
        assert!(seen.lock().unwrap().is_empty());
        let failed = take_apply_failure_info(&updates, "1.0.0", None, None).unwrap();
        assert_eq!(failed.kind, ApplyFailureKind::MechanismBlocked);
        assert_eq!(failed.digest.as_deref(), Some("abc123"));

        let ok_args = WindowsApplyArgs {
            staged,
            ..fail_args
        };
        assert_eq!(run_apply_args(&ok_args, &cfg), 0);
        assert_eq!(seen.lock().unwrap().as_slice(), &[app_root.clone()]);
        assert_eq!(std::fs::read(app_root.join("acme.exe")).unwrap(), b"v2");

        std::fs::remove_dir_all(&root).ok();
    }
}
