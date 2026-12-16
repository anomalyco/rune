//! Final P1 regression tests:
//! 1. `UpdateEngine::stage_candidate` blocks quarantined runtime fallback payloads & allows non-quarantined ones.
//! 2. Same-version digest rebuild inside one running `UpdaterService` re-stages and replaces quarantined stage.
//! 3. Two independent `FileUpdateStore::new(same_path)` handles serialize concurrent `modify()`.
//! 4. Failed `UpdateStore::load()` retains apply-failure receipt on disk AND enforces in-memory quarantine.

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
use crate::store::{
    ApplyFailureKind, FileUpdateStore, InstalledRelease, MemoryUpdateStore, StoreData, UpdateStore,
};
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
        "rune-upd-dr3p1-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct ArchiveOnlyFeed;
impl Feed for ArchiveOnlyFeed {
    fn id(&self) -> &str {
        "archive-only-p1"
    }
    fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        Ok(FeedOutcome::UpToDate)
    }
}

struct OfflineTransport;
impl Transport for OfflineTransport {
    fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        Err(TransportError::Policy("offline".into()))
    }
}

struct FailingLoadStore;
impl UpdateStore for FailingLoadStore {
    fn load(&self) -> Result<StoreData, UpdateError> {
        Err(UpdateError::io("store temporarily unreadable"))
    }
    fn save(&self, _data: &StoreData) -> Result<(), UpdateError> {
        panic!("save must never run when load fails")
    }
}

fn manual_cfg(app: &str, ver: &str) -> UpdaterConfig {
    let mut cfg = UpdaterConfig::new(app, ver);
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    cfg
}

fn start_svc(
    cfg: &UpdaterConfig,
    plat: Arc<dyn Platform>,
    store: Arc<dyn UpdateStore>,
) -> UpdaterService {
    UpdaterService::start(
        cfg,
        Box::new(move || Some(plat)),
        Some(store),
        None,
        None,
        None,
    )
}

fn tar_zst_cand(
    target_key: &str,
    primary_sha: &str,
    size: u64,
    fb_sha: Option<&str>,
) -> FeedCandidate {
    FeedCandidate {
        offer: UpdateOffer {
            version: "2.0.0".to_owned(),
            channel: BuildChannel::Dev,
            sequence: None,
            notes: None,
            delivery: DeliveryMode::InAppRestart,
            payload: Some(Payload {
                url: "https://example.test/acme-2.0.0.tar.zst".to_owned(),
                checksum: Checksum::from_hex_sha256(primary_sha).unwrap(),
                size,
                format: PayloadFormat::TarZst,
                signature: None,
                deltas: Vec::new(),
            }),
        },
        app: "acme".to_owned(),
        artifact: "desktop".to_owned(),
        channel: "dev".to_owned(),
        target_key: target_key.to_owned(),
        fallback: fb_sha.map(|sha| Payload {
            url: "https://example.test/acme-2.0.0.zip".to_owned(),
            checksum: Checksum::from_hex_sha256(sha).unwrap(),
            size: 256,
            format: PayloadFormat::Zip,
            signature: None,
            deltas: Vec::new(),
        }),
        fallback_target_key: fb_sha.map(|_| "linux-x64-zip".to_owned()),
        alternate_sha256s: Vec::new(),
        required: false,
        rollout_percent: 100,
    }
}

#[cfg(all(
    any(target_os = "linux", target_os = "macos", windows),
    feature = "in-app",
    feature = "tar-zst"
))]
mod tar_zst_fixtures {
    use super::*;
    #[cfg(any(target_os = "macos", windows))]
    pub(super) fn pack_and_hash(src: &std::path::Path, out: &std::path::Path) -> (Vec<u8>, String) {
        use rune_sha::Sha256;
        crate::tar_zst::pack_dir(src, out, &crate::tar_zst::PackOptions::default()).unwrap();
        let bytes = std::fs::read(out).unwrap();
        let sha = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        (bytes, sha)
    }
    pub(super) struct BytesTransport(pub Vec<u8>);
    impl Transport for BytesTransport {
        fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: Box::new(std::io::Cursor::new(self.0.clone())),
            })
        }
    }
    pub(super) struct FixedTarZstFeed {
        pub target_key: &'static str,
        pub ext_key: &'static str,
        pub ext_url: &'static str,
        pub expected_sha: String,
        pub size: u64,
    }
    impl Feed for FixedTarZstFeed {
        fn id(&self) -> &str {
            "fixed-tar-zst-p1"
        }
        fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
            let cand = tar_zst_cand(self.target_key, &self.expected_sha, self.size, None);
            Ok(FeedOutcome::Available(Box::new(cand)))
        }
        fn external_artifact_url(&self, _ctx: &CheckCtx<'_>, slug: &str) -> Option<String> {
            (slug == self.ext_key).then(|| self.ext_url.to_owned())
        }
    }
}
#[cfg(all(
    any(target_os = "linux", target_os = "macos", windows),
    feature = "in-app",
    feature = "tar-zst"
))]
use tar_zst_fixtures::{BytesTransport, FixedTarZstFeed};
#[test]
fn engine_stage_candidate_blocks_quarantined_fallback_and_allows_non_quarantined_fallback() {
    use crate::engine::UpdateEngine;

    let mut cfg = UpdaterConfig::new("Acme", "1.0.0");
    cfg.trust.signature_mode = crate::trust::SignatureMode::Disabled;
    let primary_sha = "aa".repeat(32);
    let fb_bad_sha = "bb".repeat(32);
    let fb_good_sha = "cc".repeat(32);

    let mut initial = StoreData::default();
    initial.record_apply_failure(
        "2.0.0",
        Some(&fb_bad_sha),
        ApplyFailureKind::ReplacementCrashed,
    );
    let store = Arc::new(MemoryUpdateStore::new(initial));
    let engine = UpdateEngine::new(
        cfg,
        Arc::new(ArchiveOnlyFeed),
        Arc::new(OfflineTransport),
        store,
    );

    let make_cand = |fb_sha: &str| tar_zst_cand("linux-x64-zst", &primary_sha, 128, Some(fb_sha));

    // 1. Quarantined fallback B MUST be refused (stage_one never called with B!).
    let seen_bad = Mutex::new(Vec::new());
    let err = engine
        .stage_candidate(&make_cand(&fb_bad_sha), None, None, |payload, _| {
            let hex = payload.checksum.to_hex();
            seen_bad.lock().unwrap().push(hex);
            Err::<String, UpdateError>(UpdateError::io("primary zst failed"))
        })
        .unwrap_err();
    assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));
    assert_eq!(seen_bad.lock().unwrap().as_slice(), &[primary_sha.clone()]);

    // 2. Non-quarantined fallback B2 succeeds cleanly after primary failure!
    let seen_good = Mutex::new(Vec::new());
    let staged = engine
        .stage_candidate(&make_cand(&fb_good_sha), None, None, |payload, _| {
            let hex = payload.checksum.to_hex();
            seen_good.lock().unwrap().push(hex.clone());
            if payload.format == PayloadFormat::TarZst {
                Err(UpdateError::io("primary zst failed"))
            } else {
                Ok(hex)
            }
        })
        .unwrap();
    assert_eq!(staged, fb_good_sha);
    assert_eq!(
        seen_good.lock().unwrap().as_slice(),
        &[primary_sha, fb_good_sha]
    );
}

#[test]
fn same_version_rebuild_inside_single_service_restages_and_replaces_quarantined_stage() {
    struct RebuildPlatform {
        checked_digest: Mutex<String>,
        next_stage_digest: Mutex<String>,
        active_staged: Mutex<Option<String>>,
        stage_calls: AtomicUsize,
    }
    impl Platform for RebuildPlatform {
        fn version(&self) -> &str {
            "1.0.0"
        }
        fn check(&self) -> Result<Option<Target>, String> {
            Ok(Some(Target::Restart("2.0.0".to_owned())))
        }
        fn stage(&self, _r: Report<'_>) -> Result<(), String> {
            self.stage_calls.fetch_add(1, Ordering::SeqCst);
            let dig = self.next_stage_digest.lock().unwrap().clone();
            *self.active_staged.lock().unwrap() = Some(dig);
            Ok(())
        }
        fn install(&self) -> Result<(), String> {
            Ok(())
        }
        fn supports_install_on_quit(&self) -> bool {
            true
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
    let plat = Arc::new(RebuildPlatform {
        checked_digest: Mutex::new("digest-A".to_owned()),
        next_stage_digest: Mutex::new("digest-B".to_owned()),
        active_staged: Mutex::new(None),
        stage_calls: AtomicUsize::new(0),
    });
    let plat_ref = plat.clone();

    let mut cfg = manual_cfg("acme", "1.0.0");
    cfg.auto_install_on_ready = true;
    cfg.install_on_quit = true;

    let mut svc = start_svc(&cfg, plat, store);
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);

    // 1. Stage lands on quarantined `digest-B`: auto-install & IOQ stay suppressed.
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert_eq!(plat_ref.stage_calls.load(Ordering::SeqCst), 1);
    std::thread::sleep(Duration::from_millis(30));
    svc.poll();
    assert_eq!(svc.pending_quit_consent(), None);
    assert!(!svc.installs_on_quit());

    // 2. Inside the SAME running UpdaterService, feed now publishes rebuilt `digest-C` at v2.0.0!
    *plat_ref.checked_digest.lock().unwrap() = "digest-C".to_owned();
    *plat_ref.next_stage_digest.lock().unwrap() = "digest-C".to_owned();
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        plat_ref.stage_calls.load(Ordering::SeqCst) == 2 && s.pending_quit_consent().is_some()
    });
    let attempt = svc.pending_quit_consent().unwrap();
    svc.cancel_quit(attempt);
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert_eq!(plat_ref.staged_digest().as_deref(), Some("digest-C"));
    assert!(svc.installs_on_quit());
}

#[test]
fn two_independent_file_update_stores_serialize_concurrent_modify_on_same_path() {
    let dir = tmp_dir("shared-path-lock");
    let path = dir.join("updater-store.json");
    let store_a = Arc::new(FileUpdateStore::new(&path));
    let store_b = Arc::new(FileUpdateStore::new(&path));
    let mut handles = Vec::new();
    for i in 0..8 {
        let s = if i % 2 == 0 {
            store_a.clone()
        } else {
            store_b.clone()
        };
        handles.push(std::thread::spawn(move || {
            for _ in 0..5 {
                s.modify(&mut |data| {
                    data.record_apply_failure(
                        "2.0.0",
                        Some("sha-ab"),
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
    assert_eq!(store_a.load().unwrap().failed_apply.unwrap().count, 40);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn failed_store_load_retains_receipt_and_enforces_in_memory_quarantine_immediately() {
    struct ReceiptPlatform {
        cleared: AtomicBool,
        check_calls: AtomicUsize,
        stage_calls: AtomicUsize,
    }
    impl Platform for ReceiptPlatform {
        fn version(&self) -> &str {
            "1.0.0"
        }
        fn check(&self) -> Result<Option<Target>, String> {
            self.check_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Some(Target::Restart("2.0.0".to_owned())))
        }
        fn stage(&self, _r: Report<'_>) -> Result<(), String> {
            self.stage_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn install(&self) -> Result<(), String> {
            Ok(())
        }
        fn supports_install_on_quit(&self) -> bool {
            true
        }
        fn peek_last_apply_failure(&self) -> Option<LastApplyFailure> {
            (!self.cleared.load(Ordering::SeqCst)).then(|| LastApplyFailure {
                version: "2.0.0".to_owned(),
                digest: Some("sha-crash".to_owned()),
                kind: ApplyFailureKind::ReplacementCrashed,
                message: "crashed before ready".to_owned(),
            })
        }
        fn clear_last_apply_failure(&self) {
            self.cleared.store(true, Ordering::SeqCst);
        }
        fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
            Some(("2.0.0".to_owned(), Some("sha-crash".to_owned())))
        }
        fn staged_digest(&self) -> Option<String> {
            Some("sha-crash".to_owned())
        }
    }

    let mut cfg = UpdaterConfig::new("acme", "1.0.0");
    cfg.auto_check = true;
    cfg.initial_delay = Duration::ZERO;
    cfg.check_interval = Duration::from_secs(600);
    cfg.auto_install_on_ready = true;
    cfg.install_on_quit = true;

    // 1. Store load fails: receipt is RETAINED (`cleared == false`), yet in-memory quarantine holds!
    let plat = Arc::new(ReceiptPlatform {
        cleared: AtomicBool::new(false),
        check_calls: AtomicUsize::new(0),
        stage_calls: AtomicUsize::new(0),
    });
    let plat_ref = plat.clone();
    let mut svc = start_svc(&cfg, plat, Arc::new(FailingLoadStore));
    poll_until(&mut svc, |s| {
        plat_ref.check_calls.load(Ordering::SeqCst) >= 1 && s.snapshot().state == View::UpToDate
    });
    assert!(
        !plat_ref.cleared.load(Ordering::SeqCst),
        "receipt must stay on disk when store persist fails"
    );
    assert_eq!(
        plat_ref.stage_calls.load(Ordering::SeqCst),
        0,
        "in-memory quarantine must block auto-stage"
    );
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    std::thread::sleep(Duration::from_millis(30));
    svc.poll();
    assert_eq!(svc.pending_quit_consent(), None);
    assert!(!svc.installs_on_quit());
    drop(svc);

    // 2. Store succeeds: receipt IS cleared once persisted.
    let plat_ok = Arc::new(ReceiptPlatform {
        cleared: AtomicBool::new(false),
        check_calls: AtomicUsize::new(0),
        stage_calls: AtomicUsize::new(0),
    });
    let plat_ok_ref = plat_ok.clone();
    let good_store = Arc::new(MemoryUpdateStore::default());
    let mut svc_ok = start_svc(&cfg, plat_ok, good_store.clone());
    poll_until(&mut svc_ok, |_| plat_ok_ref.cleared.load(Ordering::SeqCst));
    assert!(
        good_store
            .load()
            .unwrap()
            .is_quarantined("2.0.0", Some("sha-crash"))
    );
}

#[test]
fn quarantined_fallback_stage_rejection_stays_stage_failed_and_never_download_required() {
    use crate::engine::UpdateEngine;

    struct QuarantinedFallbackPlatform {
        engine: UpdateEngine,
        primary_sha: String,
        fb_sha: String,
        allows_fallback: AtomicBool,
    }
    impl Platform for QuarantinedFallbackPlatform {
        fn version(&self) -> &str {
            "1.0.0"
        }
        fn check(&self) -> Result<Option<Target>, String> {
            Ok(Some(Target::Restart("2.0.0".to_owned())))
        }
        fn stage(&self, _r: Report<'_>) -> Result<(), String> {
            self.allows_fallback.store(true, Ordering::Release);
            let cand = tar_zst_cand("linux-x64-zst", &self.primary_sha, 128, Some(&self.fb_sha));
            self.engine
                .stage_candidate(&cand, None, None, |_p, _| {
                    Err::<(), UpdateError>(UpdateError::io("primary zst failed"))
                })
                .map_err(|e| {
                    self.allows_fallback.store(
                        crate::platform::stage_error_allows_fallback(&e),
                        Ordering::Release,
                    );
                    e.to_string()
                })
        }
        fn install(&self) -> Result<(), String> {
            Ok(())
        }
        fn external(&self) -> bool {
            true
        }
        fn fallback_download_url(&self) -> Option<String> {
            Some("https://example.test/acme-2.0.0-setup.exe".to_owned())
        }
        fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
            Some(("2.0.0".to_owned(), Some(self.primary_sha.clone())))
        }
        fn stage_allows_external_fallback(&self) -> bool {
            self.allows_fallback.load(Ordering::Acquire)
        }
    }

    let primary_sha = "aa".repeat(32);
    let fb_sha = "bb".repeat(32);
    let mut initial = StoreData::default();
    initial.record_apply_failure("2.0.0", Some(&fb_sha), ApplyFailureKind::ReplacementCrashed);
    let store = Arc::new(MemoryUpdateStore::new(initial));

    let mut cfg = manual_cfg("acme", "1.0.0");
    cfg.trust.signature_mode = crate::trust::SignatureMode::Disabled;
    let engine = UpdateEngine::new(
        cfg.clone(),
        Arc::new(ArchiveOnlyFeed),
        Arc::new(OfflineTransport),
        store.clone(),
    );
    let plat = Arc::new(QuarantinedFallbackPlatform {
        engine,
        primary_sha,
        fb_sha,
        allows_fallback: AtomicBool::new(true),
    });
    let mut svc = start_svc(&cfg, plat, store);
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Error(_)));
    assert!(
        !matches!(svc.snapshot().state, View::DownloadRequired(_)),
        "quarantined fallback rejection must NEVER enter View::DownloadRequired"
    );
}

#[test]
fn job_install_failed_store_retains_receipt_and_enforces_in_memory_quarantine() {
    struct InstallCrashReceiptPlatform {
        receipt: Mutex<Option<LastApplyFailure>>,
        cleared: AtomicBool,
    }
    impl Platform for InstallCrashReceiptPlatform {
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
            *self.receipt.lock().unwrap() = Some(LastApplyFailure {
                version: "2.0.0".to_owned(),
                digest: Some("sha-crash".to_owned()),
                kind: ApplyFailureKind::ReplacementCrashed,
                message: "replacement crashed".to_owned(),
            });
            Err("replacement crashed".to_owned())
        }
        fn supports_install_on_quit(&self) -> bool {
            true
        }
        fn peek_last_apply_failure(&self) -> Option<LastApplyFailure> {
            self.receipt.lock().unwrap().clone()
        }
        fn clear_last_apply_failure(&self) {
            self.cleared.store(true, Ordering::SeqCst);
            *self.receipt.lock().unwrap() = None;
        }
        fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
            Some(("2.0.0".to_owned(), Some("sha-crash".to_owned())))
        }
        fn staged_digest(&self) -> Option<String> {
            Some("sha-crash".to_owned())
        }
    }

    let mut cfg = manual_cfg("acme", "1.0.0");
    cfg.install_on_quit = true;
    let plat = Arc::new(InstallCrashReceiptPlatform {
        receipt: Mutex::new(None),
        cleared: AtomicBool::new(false),
    });
    let plat_ref = plat.clone();
    let mut svc = start_svc(&cfg, plat, Arc::new(FailingLoadStore));
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert!(svc.installs_on_quit());

    let t = svc.install();
    poll_until(&mut svc, |s| s.pending_quit_consent().is_some());
    let attempt = svc.pending_quit_consent().unwrap();
    svc.approve_quit(attempt);
    poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Ready(_)));
    assert!(svc.take_answer(t).is_some());

    assert!(!plat_ref.cleared.load(Ordering::SeqCst));
    assert!(plat_ref.peek_last_apply_failure().is_some());
    assert!(
        svc.failed_apply()
            .is_some_and(|f| f.is_quarantined("2.0.0", Some("sha-crash")))
    );
    assert!(!svc.installs_on_quit());
}

#[cfg(all(target_os = "linux", feature = "in-app", feature = "tar-zst"))]
#[test]
fn linux_real_backend_verification_failure_disables_stage_fallback_in_service() {
    use crate::hooks::DefaultHooks;
    use crate::linux::Linux;
    use crate::linux::detect::LinuxUpdateConfig;
    use crate::linux::unpacked::{INSTALL_SCHEMA, InstallReceipt, write_install_receipt};

    let root = tmp_dir("lin-real-ver");
    let updates = root.join("updates");
    let install = root.join("install");
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::create_dir_all(install.join("bin")).unwrap();
    let exe = install.join("bin/acme");
    std::fs::write(&exe, b"v1-bin").unwrap();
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

    // Serve real `.tar.zst` bytes that fail SHA-256 checksum verification (tampered payload)!
    let tampered = b"not-matching-sha256-payload-bytes".to_vec();
    let (target_key, ext_key) = if cfg!(target_arch = "aarch64") {
        ("linux-arm64-zst", "linux-arm64-appimage")
    } else {
        ("linux-x64-zst", "linux-x64-appimage")
    };
    let mut u = manual_cfg("Acme", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_updates_dir(&updates);
    u.trust.signature_mode = crate::trust::SignatureMode::Disabled;
    let cfg = LinuxUpdateConfig::from_updater(&u).with_package_name("acme");
    let store = Arc::new(MemoryUpdateStore::default());
    let feed = Arc::new(FixedTarZstFeed {
        target_key,
        ext_key,
        ext_url: "https://example.test/acme-2.0.0.AppImage",
        expected_sha: "ff".repeat(32),
        size: tampered.len() as u64,
    });
    let plat = Arc::new(
        Linux::new(
            &exe,
            cfg,
            feed,
            Arc::new(BytesTransport(tampered)),
            store.clone(),
            Arc::new(DefaultHooks),
        )
        .expect("real Linux unpacked backend"),
    );
    let plat_ref = plat.clone();
    assert!(plat_ref.fallback_download_url().is_some());

    let mut svc = start_svc(&u, plat, store);
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Error(_)));
    assert!(
        !plat_ref.stage_allows_external_fallback(),
        "real Linux backend checksum verification failure must disable StageFallback"
    );
    assert!(!matches!(svc.snapshot().state, View::DownloadRequired(_)));
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(all(
    target_os = "macos",
    feature = "in-app",
    feature = "tar-zst",
    feature = "packaging"
))]
#[test]
fn macos_real_backend_version_and_checksum_verification_failures_disable_stage_fallback() {
    use crate::engine::UpdateEngine;
    use crate::hooks::DefaultHooks;
    use crate::macos::{MacPlatform, MacUpdateConfig};

    let root = tmp_dir("mac-real-ver");
    let updates = root.join("updates");
    let app = root.join("Acme.app");
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    let exe = app.join("Contents/MacOS/Acme");
    std::fs::write(&exe, b"bin-v1").unwrap();
    let plist_xml = |ver: &str| {
        format!(
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
                "<plist version=\"1.0\"><dict>",
                "<key>CFBundleIdentifier</key><string>com.example.acme</string>",
                "<key>CFBundleShortVersionString</key><string>{ver}</string>",
                "<key>CFBundleExecutable</key><string>Acme</string>",
                "</dict></plist>"
            ),
            ver = ver
        )
    };
    std::fs::write(app.join("Contents/Info.plist"), plist_xml("1.0.0")).unwrap();

    // Build a real valid `.tar.zst` archive containing a mismatched version ("9.9.9" != "2.0.0")!
    let src_tree = root.join("bad-ver-tree");
    let bad_app = src_tree.join("Acme.app");
    std::fs::create_dir_all(bad_app.join("Contents/MacOS")).unwrap();
    std::fs::write(bad_app.join("Contents/MacOS/Acme"), b"bin-v9").unwrap();
    std::fs::write(bad_app.join("Contents/Info.plist"), plist_xml("9.9.9")).unwrap();
    let (archive_bytes, valid_sha) =
        tar_zst_fixtures::pack_and_hash(&src_tree, &root.join("bad-ver.tar.zst"));

    let ext_key = if cfg!(target_arch = "aarch64") {
        "macos-arm64-dmg"
    } else {
        "macos-x64-dmg"
    };

    // Case 1: valid checksum archive, but wrong bundle version ("9.9.9" vs expected "2.0.0") -> Error, NOT DownloadRequired!
    // Case 2: checksum mismatch -> Error, NOT DownloadRequired!
    for expected_sha in [valid_sha, "ee".repeat(32)] {
        let mut cfg = manual_cfg("Acme", "1.0.0").with_updates_dir(&updates);
        cfg.bundle_id = "com.example.acme".to_owned();
        cfg.trust.signature_mode = crate::trust::SignatureMode::Disabled;
        cfg.trust.mac_team = crate::trust::MacTeamPolicy::Disabled;
        let store = Arc::new(MemoryUpdateStore::default());
        let engine = Arc::new(UpdateEngine::new(
            cfg.clone(),
            Arc::new(FixedTarZstFeed {
                target_key: "macos-arm64-zst",
                ext_key,
                ext_url: "https://example.test/acme-2.0.0.dmg",
                expected_sha,
                size: archive_bytes.len() as u64,
            }),
            Arc::new(BytesTransport(archive_bytes.clone())),
            store.clone(),
        ));
        let mut mac_cfg = MacUpdateConfig::default();
        mac_cfg.skip_gatekeeper = true;
        let plat = Arc::new(
            MacPlatform::from_bundle(
                &exe,
                cfg.clone(),
                mac_cfg,
                Some(engine),
                store.clone(),
                Arc::new(DefaultHooks),
            )
            .expect("real MacPlatform"),
        );
        let plat_ref = plat.clone();
        assert!(plat_ref.fallback_download_url().is_some());

        let mut svc = start_svc(&cfg, plat, store);
        poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
        let _ = svc.check();
        poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Error(_)));
        assert!(
            !plat_ref.stage_allows_external_fallback(),
            "real MacPlatform verification failure must disable StageFallback"
        );
        assert!(!matches!(svc.snapshot().state, View::DownloadRequired(_)));
    }
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(all(windows, feature = "in-app", feature = "tar-zst"))]
#[test]
fn windows_thin_bundle_missing_companion_dll_fails_closed_and_legacy_exe_passes() {
    use crate::windows::{WindowsOptions, WindowsPlatform};

    let root = tmp_dir("win-thin-dll");
    let (app_root, updates, src_tree) =
        (root.join("Acme"), root.join("updates"), root.join("src-v2"));
    for d in [&app_root, &updates, &src_tree] {
        std::fs::create_dir_all(d).unwrap();
    }
    let exe = app_root.join("acme.exe");
    for (p, b) in [
        (exe.clone(), b"MZ-v1-thin".as_slice()),
        (app_root.join("acme.dll"), b"MZ-v1-dll"),
        (src_tree.join("acme.exe"), b"MZ-v2-thin"),
        (src_tree.join("acme.dll"), b"MZ-v2-dll"),
    ] {
        std::fs::write(p, b).unwrap();
    }

    let (bytes, sha) = tar_zst_fixtures::pack_and_hash(&src_tree, &root.join("v2.tar.zst"));
    let mut cfg = UpdaterConfig::new("Acme", "1.0.0").with_channels(BuildChannel::Dev, "dev")
        .with_companion_dll("acme.dll")
        .with_updates_dir(&updates);
    cfg.trust.signature_mode = crate::trust::SignatureMode::Disabled;
    cfg.trust.windows_publisher = crate::trust::WindowsPublisherPolicy::Disabled;
    let (target_key, ext_key) = if cfg!(target_arch = "aarch64") {
        ("windows-arm64-zst", "windows-arm64-setup")
    } else {
        ("windows-x64-zst", "windows-x64-setup")
    };
    let feed = Arc::new(FixedTarZstFeed {
        target_key,
        ext_key,
        ext_url: "https://example.test/acme-2.0.0-setup.exe",
        expected_sha: sha,
        size: bytes.len() as u64,
    });
    let opts = WindowsOptions {
        force_owned: true,
        ..Default::default()
    };
    let plat = WindowsPlatform::build(
        &exe,
        cfg,
        feed,
        Arc::new(BytesTransport(bytes)),
        Some(Arc::new(MemoryUpdateStore::default())),
        None,
        opts,
    )
    .expect("WindowsPlatform");
    assert_eq!(
        plat.check().unwrap(),
        Some(Target::Restart("2.0.0".to_owned()))
    );
    plat.stage(&|_, _, _| ()).unwrap();
    let staged_dir = plat.staged_dir().expect("staged_dir");
    assert!(staged_dir.join("acme.dll").is_file());
    std::fs::remove_file(staged_dir.join("acme.dll")).unwrap();

    // (a) Deleting companion DLL from a thin bundle (< 4 MiB exe) fails closed before handoff.
    let err = plat.install().unwrap_err();
    assert!(err.contains("lost"), "expected 'lost' error, got: {err}");
    assert!(
        std::fs::read_dir(&updates).unwrap().next().is_none(),
        "handoff must not spawn or stage a helper when companion DLL is lost"
    );
    assert!(plat.verify_quick(&staged_dir, false).is_err());

    // (b) Legacy standalone single-file exe (>= 4 MiB, no companion DLL) passes verify_quick.
    let legacy_dir = root.join("legacy-stage");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::File::create(legacy_dir.join("acme.exe"))
        .unwrap()
        .set_len(4 * 1024 * 1024)
        .unwrap();
    assert!(plat.verify_quick(&legacy_dir, false).is_ok());
    assert!(plat.verify_quick(&legacy_dir, true).is_err());
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn same_version_digest_rebuild_failure_quarantines_and_survives_startup() {
    struct SameVerPlatform {
        receipt: Mutex<Option<LastApplyFailure>>,
        cleared: AtomicBool,
    }
    impl Platform for SameVerPlatform {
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
        fn peek_last_apply_failure(&self) -> Option<LastApplyFailure> {
            self.receipt.lock().unwrap().clone()
        }
        fn clear_last_apply_failure(&self) {
            self.cleared.store(true, Ordering::SeqCst);
            *self.receipt.lock().unwrap() = None;
        }
    }

    let sha_a = "aa".repeat(32);
    let sha_b = "bb".repeat(32);
    let store = Arc::new(MemoryUpdateStore::new(StoreData {
        installed_release: Some(InstalledRelease {
            version: "1.0.0".to_owned(),
            sha256: sha_a.clone(),
            sequence: None,
        }),
        ..Default::default()
    }));
    let cfg = manual_cfg("acme", "1.0.0");

    // 1. Crashed same-version rebuild (1.0.0, SHA_B) persists into failed_apply & quarantines.
    let mk = |r| {
        Arc::new(SameVerPlatform {
            receipt: Mutex::new(r),
            cleared: AtomicBool::new(false),
        })
    };
    let crash = LastApplyFailure {
        version: "1.0.0".to_owned(),
        digest: Some(sha_b.clone()),
        kind: ApplyFailureKind::ReplacementCrashed,
        message: "same-ver rebuild crashed".to_owned(),
    };
    let (p1, p2) = (mk(Some(crash)), mk(None));
    let p1_ref = p1.clone();
    let mut svc1 = start_svc(&cfg, p1, store.clone());
    poll_until(&mut svc1, |s| {
        p1_ref.cleared.load(Ordering::SeqCst) && matches!(s.snapshot().state, View::Error(_))
    });
    assert!(store.load().unwrap().is_quarantined("1.0.0", Some(&sha_b)));
    assert!(
        svc1.failed_apply()
            .is_some_and(|f| f.is_quarantined("1.0.0", Some(&sha_b)))
    );
    drop(svc1);

    // 2. Subsequent startup on (1.0.0, SHA_A) does NOT clear failed_apply for (1.0.0, SHA_B).
    let mut svc2 = start_svc(&cfg, p2, store.clone());
    poll_until(&mut svc2, |s| s.snapshot().state == View::Idle);
    assert!(store.load().unwrap().is_quarantined("1.0.0", Some(&sha_b)));
    assert!(
        svc2.failed_apply()
            .is_some_and(|f| f.is_quarantined("1.0.0", Some(&sha_b)))
    );
    drop(svc2);

    // 3. Matching (1.0.0, SHA_A) IS treated as already running and cleared.
    let mut data = store.load().unwrap();
    assert!(!data.is_failure_already_running("1.0.0", "1.0.0", Some(&sha_b)));
    assert!(!data.clear_failed_apply_if_succeeded("1.0.0"));
    data.record_apply_failure("1.0.0", Some(&sha_a), ApplyFailureKind::ReplacementCrashed);
    assert!(data.is_failure_already_running("1.0.0", "1.0.0", Some(&sha_a)));
    assert!(data.clear_failed_apply_if_succeeded("1.0.0") && data.failed_apply.is_none());

    #[cfg(all(windows, feature = "in-app"))]
    {
        use crate::windows::receipt::{
            peek_apply_failure_info_with_digest as peek_win, record_apply_failure_classified as rec,
        };
        let updates = tmp_dir("win-same-ver-rcpt");
        rec(
            &updates,
            "1.0.0",
            Some(&sha_b),
            ApplyFailureKind::ReplacementCrashed,
            "crashed",
        );
        assert_eq!(
            peek_win(&updates, "1.0.0", None, Some(&sha_a), None)
                .unwrap()
                .digest
                .as_deref(),
            Some(sha_b.as_str())
        );
        rec(
            &updates,
            "1.0.0",
            Some(&sha_a),
            ApplyFailureKind::ReplacementCrashed,
            "crashed",
        );
        assert!(peek_win(&updates, "1.0.0", None, Some(&sha_a), None).is_none());
        std::fs::remove_dir_all(&updates).ok();
    }
}
