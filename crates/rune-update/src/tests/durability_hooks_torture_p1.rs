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

    let make_cand = |fb_sha: &str| FeedCandidate {
        offer: UpdateOffer {
            version: "2.0.0".to_owned(),
            channel: BuildChannel::Dev,
            sequence: None,
            notes: None,
            delivery: DeliveryMode::InAppRestart,
            payload: Some(Payload {
                url: "https://example.test/acme-2.0.0.tar.zst".to_owned(),
                checksum: Checksum::from_hex_sha256(&primary_sha).unwrap(),
                size: 128,
                format: PayloadFormat::TarZst,
                signature: None,
                deltas: Vec::new(),
            }),
        },
        app: "acme".to_owned(),
        artifact: "desktop".to_owned(),
        channel: "dev".to_owned(),
        target_key: "linux-x64-zst".to_owned(),
        fallback: Some(Payload {
            url: "https://example.test/acme-2.0.0.zip".to_owned(),
            checksum: Checksum::from_hex_sha256(fb_sha).unwrap(),
            size: 256,
            format: PayloadFormat::Zip,
            signature: None,
            deltas: Vec::new(),
        }),
        fallback_target_key: Some("linux-x64-zip".to_owned()),
        alternate_sha256s: Vec::new(),
        required: false,
        rollout_percent: 100,
    };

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

    let mut cfg = UpdaterConfig::new("acme", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    cfg.auto_install_on_ready = true;
    cfg.install_on_quit = true;

    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(store),
        None,
        None,
        None,
    );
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
    struct FailingLoadStore;
    impl UpdateStore for FailingLoadStore {
        fn load(&self) -> Result<StoreData, UpdateError> {
            Err(UpdateError::io("store temporarily unreadable"))
        }
        fn save(&self, _data: &StoreData) -> Result<(), UpdateError> {
            panic!("save must never run when load fails")
        }
    }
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
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(Arc::new(FailingLoadStore)),
        None,
        None,
        None,
    );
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
    let mut svc_ok = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_ok)),
        Some(good_store.clone()),
        None,
        None,
        None,
    );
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
            let cand = FeedCandidate {
                offer: UpdateOffer {
                    version: "2.0.0".to_owned(),
                    channel: BuildChannel::Dev,
                    sequence: None,
                    notes: None,
                    delivery: DeliveryMode::InAppRestart,
                    payload: Some(Payload {
                        url: "https://example.test/acme-2.0.0.tar.zst".to_owned(),
                        checksum: Checksum::from_hex_sha256(&self.primary_sha).unwrap(),
                        size: 128,
                        format: PayloadFormat::TarZst,
                        signature: None,
                        deltas: Vec::new(),
                    }),
                },
                app: "acme".to_owned(),
                artifact: "desktop".to_owned(),
                channel: "dev".to_owned(),
                target_key: "linux-x64-zst".to_owned(),
                fallback: Some(Payload {
                    url: "https://example.test/acme-2.0.0.zip".to_owned(),
                    checksum: Checksum::from_hex_sha256(&self.fb_sha).unwrap(),
                    size: 256,
                    format: PayloadFormat::Zip,
                    signature: None,
                    deltas: Vec::new(),
                }),
                fallback_target_key: Some("linux-x64-zip".to_owned()),
                alternate_sha256s: Vec::new(),
                required: false,
                rollout_percent: 100,
            };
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

    let mut cfg = UpdaterConfig::new("acme", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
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
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(store),
        None,
        None,
        None,
    );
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
    struct FailingLoadStore;
    impl UpdateStore for FailingLoadStore {
        fn load(&self) -> Result<StoreData, UpdateError> {
            Err(UpdateError::io("store temporarily unreadable"))
        }
        fn save(&self, _data: &StoreData) -> Result<(), UpdateError> {
            panic!("save must never run when load fails")
        }
    }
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

    let mut cfg = UpdaterConfig::new("acme", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    cfg.install_on_quit = true;
    let plat = Arc::new(InstallCrashReceiptPlatform {
        receipt: Mutex::new(None),
        cleared: AtomicBool::new(false),
    });
    let plat_ref = plat.clone();
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(Arc::new(FailingLoadStore)),
        None,
        None,
        None,
    );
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
