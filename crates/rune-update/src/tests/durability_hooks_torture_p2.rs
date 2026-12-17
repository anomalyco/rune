//! Additional regression tests for thin-bundle companion DLL staging/install-on-quit fail-closed
//! guards and fail-closed digest quarantine when the installed SHA-256 is unknown.

#![forbid(unsafe_code)]

#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::UpdaterConfig;
use crate::machine::{Target, View};
use crate::platform::{LastApplyFailure, Platform, Report};
use crate::service::UpdaterService;
use crate::store::{ApplyFailureKind, MemoryUpdateStore, StoreData, UpdateStore as _};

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

#[cfg(windows)]
fn tmp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!(
        "rune-upd-dr4p2-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(all(windows, feature = "tar-zst"))]
mod win_thin_tests {
    use std::io::Cursor;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use rune_sha::Sha256;

    use super::tmp_dir;
    use crate::config::UpdaterConfig;
    use crate::feed::{CheckCtx, Feed, FeedCandidate, FeedOutcome};
    use crate::machine::Target;
    use crate::model::{
        BuildChannel, Checksum, DeliveryMode, Payload, PayloadFormat, UpdateError, UpdateOffer,
    };
    use crate::platform::Platform as _;
    use crate::store::{ApplyFailureKind, MemoryUpdateStore};
    use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};
    use crate::windows::{WindowsOptions, WindowsPlatform, receipt};

    struct BytesTransport(Vec<u8>);
    impl Transport for BytesTransport {
        fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: Box::new(Cursor::new(self.0.clone())),
            })
        }
    }

    struct FixedFeed {
        expected_sha: String,
        size: u64,
    }
    impl Feed for FixedFeed {
        fn id(&self) -> &str {
            "win-thin-p2"
        }
        fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
            let target_key = if cfg!(target_arch = "aarch64") {
                "windows-arm64-zst"
            } else {
                "windows-x64-zst"
            };
            Ok(FeedOutcome::Available(Box::new(FeedCandidate {
                offer: UpdateOffer {
                    version: "2.0.0".to_owned(),
                    channel: BuildChannel::Dev,
                    sequence: None,
                    notes: None,
                    delivery: DeliveryMode::InAppRestart,
                    payload: Some(Payload {
                        url: "https://example.test/acme-2.0.0.tar.zst".to_owned(),
                        checksum: Checksum::from_hex_sha256(&self.expected_sha).unwrap(),
                        size: self.size,
                        format: PayloadFormat::TarZst,
                        signature: None,
                        deltas: Vec::new(),
                    }),
                },
                app: "acme".to_owned(),
                artifact: "desktop".to_owned(),
                channel: "dev".to_owned(),
                target_key: target_key.to_owned(),
                fallback: None,
                fallback_target_key: None,
                alternate_sha256s: Vec::new(),
                required: false,
                rollout_percent: 100,
            })))
        }
    }

    fn build_thin_platform(
        root: &Path,
        include_dll_in_archive: bool,
    ) -> (
        Arc<WindowsPlatform>,
        Arc<MemoryUpdateStore>,
        PathBuf,
        PathBuf,
    ) {
        let (app_root, updates, src_tree) =
            (root.join("Acme"), root.join("updates"), root.join("src-v2"));
        for d in [&app_root, &updates, &src_tree] {
            std::fs::create_dir_all(d).unwrap();
        }
        let exe = app_root.join("acme.exe");
        std::fs::write(&exe, b"MZ-v1-thin").unwrap();
        std::fs::write(app_root.join("acme.dll"), b"MZ-v1-dll").unwrap();
        std::fs::write(src_tree.join("acme.exe"), b"MZ-v2-thin").unwrap();
        if include_dll_in_archive {
            std::fs::write(src_tree.join("acme.dll"), b"MZ-v2-dll").unwrap();
        }
        let archive = root.join("v2.tar.zst");
        crate::tar_zst::pack_dir(&src_tree, &archive, &crate::tar_zst::PackOptions::default())
            .unwrap();
        let bytes = std::fs::read(&archive).unwrap();
        let sha: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut cfg = UpdaterConfig::new("Acme", "1.0.0")
            .with_channels(BuildChannel::Dev, "dev")
            .with_companion_dll("acme.dll")
            .with_updates_dir(&updates);
        cfg.trust.signature_mode = crate::trust::SignatureMode::Disabled;
        cfg.trust.windows_publisher = crate::trust::WindowsPublisherPolicy::Disabled;
        let store = Arc::new(MemoryUpdateStore::default());
        let plat = WindowsPlatform::build(
            &exe,
            cfg,
            Arc::new(FixedFeed {
                expected_sha: sha,
                size: bytes.len() as u64,
            }),
            Arc::new(BytesTransport(bytes)),
            Some(store.clone()),
            None,
            WindowsOptions {
                force_owned: true,
                ..Default::default()
            },
        )
        .expect("WindowsPlatform");
        (plat, store, app_root, updates)
    }

    #[test]
    fn windows_stage_thin_archive_missing_companion_dll_fails_closed_with_no_receipt() {
        let root = tmp_dir("win-stage-missing-dll");
        let (plat, store, app_root, _updates) = build_thin_platform(&root, false);
        assert_eq!(
            plat.check().unwrap(),
            Some(Target::Restart("2.0.0".to_owned()))
        );
        let err = plat.stage(&|_, _, _| ()).unwrap_err();
        assert!(err.contains("lost"), "expected 'lost' error, got: {err}");
        assert!(plat.staged_dir().is_none());
        assert!(receipt::staged(store.as_ref()).is_none());
        #[cfg(feature = "win-install")]
        assert!(crate::win_install::read_stage_receipt(&app_root).is_none());
        let _ = &app_root;
        assert!(!plat.stage_allows_external_fallback());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn windows_install_on_quit_refuses_handoff_when_companion_dll_deleted() {
        let root = tmp_dir("win-ioq-missing-dll");
        let (plat, _store, _app_root, updates) = build_thin_platform(&root, true);
        assert_eq!(
            plat.check().unwrap(),
            Some(Target::Restart("2.0.0".to_owned()))
        );
        plat.stage(&|_, _, _| ()).unwrap();
        let staged_dir = plat.staged_dir().expect("staged_dir");
        std::fs::remove_file(staged_dir.join("acme.dll")).unwrap();

        plat.install_on_quit();

        assert!(
            std::fs::read_dir(&updates).unwrap().next().is_none(),
            "install_on_quit must not spawn or stage a helper when companion DLL is lost"
        );
        let fail = plat
            .peek_last_apply_failure()
            .expect("verify_quick failure recorded");
        assert_eq!(fail.kind, ApplyFailureKind::VerificationFailed);
        assert!(fail.message.contains("lost"));
        std::fs::remove_dir_all(&root).ok();
    }
}

#[test]
fn unknown_installed_sha256_preserves_same_version_digest_quarantine_and_receipt() {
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

    let sha_b = "bb".repeat(32);
    // Unknown installed_sha256 (`installed_release: None`) MUST fail closed for `Some(sha_b)`.
    let store = Arc::new(MemoryUpdateStore::new(StoreData::default()));
    let mut cfg = UpdaterConfig::new("acme", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;

    let p1 = Arc::new(SameVerPlatform {
        receipt: Mutex::new(Some(LastApplyFailure {
            version: "1.0.0".to_owned(),
            digest: Some(sha_b.clone()),
            kind: ApplyFailureKind::ReplacementCrashed,
            message: "same-ver crash with unknown installed digest".to_owned(),
        })),
        cleared: AtomicBool::new(false),
    });
    let p1_ref = p1.clone();
    let mut svc1 = UpdaterService::start(
        &cfg,
        Box::new(move || Some(p1)),
        Some(store.clone()),
        None,
        None,
        None,
    );
    poll_until(&mut svc1, |s| {
        p1_ref.cleared.load(Ordering::SeqCst) && matches!(s.snapshot().state, View::Error(_))
    });
    assert!(store.load().unwrap().is_quarantined("1.0.0", Some(&sha_b)));
    drop(svc1);

    // Next startup with unknown installed_sha256 MUST NOT clear failed_apply or drop quarantine.
    let p2 = Arc::new(SameVerPlatform {
        receipt: Mutex::new(None),
        cleared: AtomicBool::new(false),
    });
    let mut svc2 = UpdaterService::start(
        &cfg,
        Box::new(move || Some(p2)),
        Some(store.clone()),
        None,
        None,
        None,
    );
    poll_until(&mut svc2, |s| s.snapshot().state == View::Idle);
    let mut data = store.load().unwrap();
    assert!(!data.is_failure_already_running("1.0.0", "1.0.0", Some(&sha_b)));
    assert!(!data.clear_failed_apply_if_succeeded("1.0.0"));
    assert!(data.is_quarantined("1.0.0", Some(&sha_b)));
    assert!(
        svc2.failed_apply()
            .is_some_and(|f| f.is_quarantined("1.0.0", Some(&sha_b)))
    );
    drop(svc2);

    #[cfg(windows)]
    {
        use crate::windows::receipt::{
            APPLY_ERROR_FILE, peek_apply_failure_info_with_digest, record_apply_failure_classified,
        };
        let updates = tmp_dir("win-unknown-inst-sha");
        record_apply_failure_classified(
            &updates,
            "1.0.0",
            Some(&sha_b),
            ApplyFailureKind::ReplacementCrashed,
            "crashed",
        );
        let kept = peek_apply_failure_info_with_digest(&updates, "1.0.0", None, None, None)
            .expect("unknown installed_sha256 must not discard receipt with digest");
        assert_eq!(kept.digest.as_deref(), Some(sha_b.as_str()));
        assert!(
            updates.join(APPLY_ERROR_FILE).is_file(),
            "apply-error.json must remain on disk when installed_sha256 is unknown"
        );
        std::fs::remove_dir_all(&updates).ok();
    }
}
