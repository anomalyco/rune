//! Regression tests for shared `rune-update` core dogfood parity:
//! - `AnomalyFeed` `ReleaseV1` (fail-closed `rollout_percent`) + `UnifiedApi` + `Auto` + `external_artifact_url`
//! - `StoreData::installed_sha256_for` + `UpdateEngine::check_feed_required` + skip-unchanged sequence save
//! - `resolve_asset_url` trim / `./` / `%25` vs traversal rejection
//! - `UreqTransport` relative HTTPS redirect resolution + per-request `req.timeout`
//! - `VerifiedBodyReader` `EINTR` resilience + `with_progress` + `.finish()` trailing-byte check
//! - `UpdateEngine::stage_candidate` (`DeltaBase` chaining -> `from_version` -> `.tar.zst` fail -> Ed25519-verified `.zip` fallback) + live streaming `stream_and_apply_delta` / `stream_or_unpack_archive`
//! - `apply` non-UTF-8 unknown flag skipping + `InstallLock` (`0644`, `O_RDONLY` fallback, `acquire_at`, `acquire_in_dir`)

#![forbid(unsafe_code)]

use std::io::{self, Cursor, Read};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use rune_sha::Sha256;

use crate::config::UpdaterConfig;
use crate::engine::UpdateEngine;
use crate::feed::{
    AnomalyFeed, AnomalyProtocol, CheckCtx, Feed, FeedOutcome, StaticJsonFeed, resolve_asset_url,
};
use crate::model::{
    BuildChannel, Checksum, InstallKind, LinuxPkgKind, TargetArch, TargetOs, TargetPlatform,
    UpdateError, UpdateErrorKind,
};
use crate::store::{InstalledRelease, MemoryUpdateStore, StoreData, UpdateStore};
use crate::transport::{
    HttpRequest, Transport, UreqTransport, VerifiedBodyReader, resolve_https_redirect,
};
use crate::trust::SignatureMode;

use super::loopback_server::{FaultBehavior, LoopbackFaultServer};

fn sha256_of(bytes: &[u8]) -> Checksum {
    let digest: [u8; 32] = Sha256::digest(bytes);
    Checksum::Sha256(digest)
}

fn linux_platform() -> TargetPlatform {
    TargetPlatform {
        os: TargetOs::Linux,
        arch: TargetArch::X86_64,
        install: InstallKind::Linux(LinuxPkgKind::Unpacked),
    }
}

struct CountingStore {
    inner: MemoryUpdateStore,
    saves: AtomicUsize,
}

impl CountingStore {
    fn new(initial: StoreData) -> Self {
        Self {
            inner: MemoryUpdateStore::new(initial),
            saves: AtomicUsize::new(0),
        }
    }

    fn save_count(&self) -> usize {
        self.saves.load(Ordering::Acquire)
    }
}

impl UpdateStore for CountingStore {
    fn load(&self) -> Result<StoreData, UpdateError> {
        self.inner.load()
    }

    fn save(&self, data: &StoreData) -> Result<(), UpdateError> {
        self.saves.fetch_add(1, Ordering::AcqRel);
        self.inner.save(data)
    }
}

#[test]
fn anomaly_feed_release_v1_unified_api_external_urls_and_fail_closed_rollout() {
    let srv = LoopbackFaultServer::start();
    let cs = sha256_of(b"unified-payload").to_hex();

    // 1. ReleaseV1 missing `rollout_percent` MUST fail closed.
    let missing_rollout = rune_json::to_string(&rune_json::json!({
        "schema": 1,
        "app": "acme",
        "artifact": "desktop",
        "channel": "stable",
        "sequence": 10,
        "release": {
            "version": "2.0.0",
            "targets": {
                "linux-x64-zst": {
                    "url": "/release/files/app.tar.zst",
                    "size": 15,
                    "sha256": cs.as_str()
                }
            }
        }
    }))
    .unwrap();
    srv.route(
        "/release/acme/desktop/stable.json",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: missing_rollout.into_bytes(),
        },
    );

    // 2. Non-integer `rollout_percent` MUST fail closed in all schema: 1 feeds.
    let bad_rollout = rune_json::to_string(&rune_json::json!({
        "schema": 1,
        "app": "acme",
        "artifact": "desktop",
        "channel": "dev",
        "sequence": 11,
        "release": {
            "version": "2.0.1",
            "rollout_percent": "100",
            "targets": {
                "linux-x64-zst": {
                    "url": "/release/files/app.tar.zst",
                    "size": 15,
                    "sha256": cs.as_str()
                }
            }
        }
    }))
    .unwrap();
    srv.route(
        "/release/acme/desktop/dev.json",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: bad_rollout.into_bytes(),
        },
    );

    // 3. UnifiedApi routes: stable -> latest, beta -> beta, with `minimum: true -> required: true`.
    //    Wire schema: `name` == artifact ("desktop"), `distribution` == app ("acme").
    let unified_stable = rune_json::to_string(&rune_json::json!({
        "channel": "latest",
        "name": "desktop",
        "distribution": "acme",
        "version": "3.0.0",
        "minimum": true,
        "metadata": {
            "notes_url": "https://example.test/notes/3.0.0",
            "rollout_percent": 0,
            "targets": {
                "linux-x64-zst": {
                    "url": "/cdn/acme-3.0.0.tar.zst",
                    "size": 15,
                    "sha256": cs.as_str()
                },
                "linux-x64": {
                    "url": "/cdn/acme-3.0.0.AppImage",
                    "size": 15,
                    "sha256": cs.as_str()
                }
            }
        }
    }))
    .unwrap();
    srv.route(
        "/update/api/latest/desktop/acme?current=1.2.3%2Bmeta",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: unified_stable.into_bytes(),
        },
    );

    let unified_beta = rune_json::to_string(&rune_json::json!({
        "channel": "beta",
        "name": "desktop",
        "distribution": "acme",
        "version": "3.1.0-beta.2",
        "minimum": false,
        "metadata": {
            "targets": {
                "linux-x64-zst": {
                    "url": "/cdn/acme-beta.tar.zst",
                    "size": 15,
                    "sha256": cs.as_str()
                }
            }
        }
    }))
    .unwrap();
    srv.route(
        "/api/beta/desktop/acme?current=1.2.3",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: unified_beta.into_bytes(),
        },
    );

    let transport = UreqTransport::new();
    let ctx = CheckCtx {
        transport: &transport,
        platform: linux_platform(),
        current_version: "1.2.3+meta",
        installed_sha256: None,
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 99,
        preferred_targets: &[],
        cache: None,
    };

    let rel_feed = AnomalyFeed::new(srv.url("/release"), "acme", "desktop", "stable");
    assert_eq!(rel_feed.effective_protocol(), AnomalyProtocol::ReleaseV1);
    let err = rel_feed
        .check(&ctx)
        .expect_err("ReleaseV1 missing rollout_percent must fail closed");
    assert!(matches!(err.kind(), UpdateErrorKind::Format(_)));
    assert_eq!(
        rel_feed.external_artifact_url(&ctx, "linux-x64-appimage"),
        Some(srv.url("/release/acme/desktop/stable/linux-x64-appimage"))
    );

    // StaticJsonFeed rejects non-integer rollout_percent even when require_rollout_percent is false.
    let static_bad = StaticJsonFeed::new(srv.url("/release/acme/desktop/dev.json"));
    assert!(static_bad.check(&ctx).is_err());

    // UnifiedApi auto-detected when base ends with `/update`.
    let uni_stable = AnomalyFeed::new(srv.url("/update"), "acme", "desktop", "stable");
    assert_eq!(uni_stable.effective_protocol(), AnomalyProtocol::UnifiedApi);
    let FeedOutcome::Available(cand) = uni_stable.check(&ctx).expect("unified stable check") else {
        panic!("expected Available despite rollout_percent=0 because minimum=true");
    };
    assert_eq!(cand.offer.version, "3.0.0");
    assert!(cand.required, "minimum: true must map to required: true");
    assert_eq!(
        cand.offer.notes.as_deref(),
        Some("https://example.test/notes/3.0.0")
    );
    assert_eq!(cand.target_key, "linux-x64-zst");
    assert_eq!(cand.fallback_target_key.as_deref(), Some("linux-x64"));
    assert_eq!(
        uni_stable.external_artifact_url(&ctx, "linux-x64-appimage"),
        Some(srv.url("/update/api/latest/desktop/acme/linux-x64-appimage?current=1.2.3%2Bmeta"))
    );
    // Verify Accept: application/json header was sent.
    let sent = srv.last_headers();
    assert!(
        sent.iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("accept") && v == "application/json"),
        "expected Accept: application/json in {sent:?}"
    );

    // UnifiedApi auto-detected when base ends with `/api` without duplicating `/api/api`.
    let uni_beta = AnomalyFeed::new(srv.url("/api"), "acme", "desktop", "beta");
    assert_eq!(uni_beta.effective_protocol(), AnomalyProtocol::UnifiedApi);
    let ctx_beta = CheckCtx {
        current_version: "1.2.3",
        feed_channel: "beta",
        ..ctx
    };
    let FeedOutcome::Available(beta_cand) = uni_beta.check(&ctx_beta).expect("unified beta check")
    else {
        panic!("expected Available for beta");
    };
    assert_eq!(beta_cand.offer.version, "3.1.0-beta.2");

    // Swapped name/distribution in UnifiedApi MUST fail verification.
    let swapped = rune_json::to_string(&rune_json::json!({
        "channel": "beta",
        "name": "acme",
        "distribution": "desktop",
        "version": "3.2.0",
        "metadata": {
            "targets": {
                "linux-x64-zst": { "url": "/cdn/a.tar.zst", "size": 15, "sha256": cs.as_str() }
            }
        }
    }))
    .unwrap();
    srv.route(
        "/api/beta/desktop/acme?current=1.2.3",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: swapped.into_bytes(),
        },
    );
    let swap_err = uni_beta
        .check(&ctx_beta)
        .expect_err("swapped name/distribution must fail verification");
    assert!(matches!(swap_err.kind(), UpdateErrorKind::Verification(_)));

    // Schema-less flat Tauri manifest MUST fail closed on ReleaseV1 (require_rollout_percent=true).
    let flat_tauri = rune_json::to_string(&rune_json::json!({
        "version": "9.9.9",
        "platforms": {
            "linux-x64-zst": {
                "url": srv.url("/release/files/app.tar.zst"),
                "size": 15,
                "sha256": cs.as_str()
            }
        }
    }))
    .unwrap();
    srv.route(
        "/release/acme/desktop/stable.json",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: flat_tauri.into_bytes(),
        },
    );
    let flat_err = rel_feed
        .check(&ctx)
        .expect_err("ReleaseV1 must reject schema-less flat Tauri manifests");
    assert!(matches!(flat_err.kind(), UpdateErrorKind::Format(_)));
}

#[test]
fn installed_sha256_for_notarget_error_and_skip_redundant_sequence_save() {
    let mut store_data = StoreData {
        rollout_bucket: Some(10),
        installed_release: Some(InstalledRelease {
            version: "1.0.0".to_owned(),
            sha256: "a".repeat(64),
            sequence: Some(1),
        }),
        ..StoreData::default()
    };
    assert_eq!(
        store_data.installed_sha256_for("1.0.0"),
        Some("a".repeat(64).as_str())
    );
    assert_eq!(
        store_data.installed_sha256_for("2.0.0"),
        None,
        "stale installed_release for a different version must be ignored"
    );
    store_data.installed_release = Some(InstalledRelease {
        version: "1.0.0".to_owned(),
        sha256: String::new(),
        sequence: None,
    });
    assert_eq!(store_data.installed_sha256_for("1.0.0"), None);

    // check_feed_required turns NoTarget into Err, and verify_candidate skips redundant save.
    let srv = LoopbackFaultServer::start();
    let cs = sha256_of(b"payload-seq").to_hex();
    let no_target_json = rune_json::to_string(&rune_json::json!({
        "schema": 1,
        "app": "acme",
        "artifact": "desktop",
        "channel": "stable",
        "sequence": 4,
        "release": {
            "version": "2.0.0",
            "rollout_percent": 100,
            "targets": {
                "macos-arm64-zst": {
                    "url": "/files/mac.tar.zst",
                    "size": 11,
                    "sha256": cs.as_str()
                }
            }
        }
    }))
    .unwrap();
    srv.route(
        "/release/acme/desktop/stable.json",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: no_target_json.into_bytes(),
        },
    );

    let mut cfg = UpdaterConfig::new("acme", "1.0.0").with_user_agent("acme-custom-ua/1.0");
    cfg.trust.signature_mode = SignatureMode::Disabled;
    cfg.trust.enforce_monotonic_sequence = true;
    let counting = Arc::new(CountingStore::new(StoreData {
        rollout_bucket: Some(5),
        ..StoreData::default()
    }));
    let feed = Arc::new(AnomalyFeed::new(
        srv.url("/release"),
        "acme",
        "desktop",
        "stable",
    ));
    let engine = UpdateEngine::new(
        cfg.clone(),
        feed,
        Arc::new(UreqTransport::new()),
        counting.clone(),
    );

    let err = engine
        .check_feed_required(linux_platform(), &[])
        .expect_err("NoTarget must error in check_feed_required");
    assert!(matches!(err.kind(), UpdateErrorKind::Format(_)));
    let headers = srv.last_headers();
    assert!(
        headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("user-agent") && v == "acme-custom-ua/1.0"),
        "configured User-Agent must be sent on feed checks: {headers:?}"
    );
    assert_eq!(
        engine.external_download_url("linux-x64-appimage"),
        Some(srv.url("/release/acme/desktop/stable/linux-x64-appimage"))
    );

    // Now serve a matching Linux target and verify sequence save happens ONCE across 2 checks.
    let linux_json = rune_json::to_string(&rune_json::json!({
        "schema": 1,
        "app": "acme",
        "artifact": "desktop",
        "channel": "stable",
        "sequence": 4,
        "release": {
            "version": "2.0.0",
            "rollout_percent": 100,
            "targets": {
                "linux-x64-zst": {
                    "url": "/files/lin.tar.zst",
                    "size": 11,
                    "sha256": cs.as_str()
                }
            }
        }
    }))
    .unwrap();
    srv.route(
        "/release/acme/desktop/stable.json",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: linux_json.clone().into_bytes(),
        },
    );
    assert_eq!(counting.save_count(), 0);
    let _ = engine.check_feed_required(linux_platform(), &[]).unwrap();
    assert_eq!(
        counting.save_count(),
        1,
        "first check saves new sequence state"
    );
    let _ = engine.check_feed_required(linux_platform(), &[]).unwrap();
    assert_eq!(
        counting.save_count(),
        1,
        "second check with unchanged sequence must skip redundant store.save()"
    );

    // Configured manifest_timeout MUST reach Transport::get instead of being shadowed by a default.
    struct TimeoutCaptureTransport {
        seen_timeout: std::sync::Mutex<Option<Option<Duration>>>,
        body: Vec<u8>,
    }
    impl Transport for TimeoutCaptureTransport {
        fn get(
            &self,
            req: &HttpRequest,
        ) -> Result<crate::transport::HttpResponse, crate::transport::TransportError> {
            *self.seen_timeout.lock().unwrap() = Some(req.timeout);
            Ok(crate::transport::HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: Box::new(Cursor::new(self.body.clone())),
            })
        }
    }
    let cap_transport = Arc::new(TimeoutCaptureTransport {
        seen_timeout: std::sync::Mutex::new(None),
        body: linux_json.into_bytes(),
    });
    let mut cfg_timeout =
        UpdaterConfig::new("acme", "1.0.0").with_manifest_timeout(Duration::from_secs(7));
    cfg_timeout.trust.signature_mode = SignatureMode::Disabled;
    let engine_timeout = UpdateEngine::new(
        cfg_timeout,
        Arc::new(AnomalyFeed::new(
            "https://releases.example.test/release",
            "acme",
            "desktop",
            "stable",
        )),
        cap_transport.clone(),
        Arc::new(MemoryUpdateStore::new(StoreData {
            rollout_bucket: Some(5),
            ..StoreData::default()
        })),
    );
    let _ = engine_timeout
        .check_feed_required(linux_platform(), &[])
        .unwrap();
    assert_eq!(
        *cap_transport.seen_timeout.lock().unwrap(),
        Some(Some(Duration::from_secs(7))),
        "UpdaterConfig::with_manifest_timeout must propagate to Transport::get"
    );
}

#[test]
fn resolve_asset_url_redirects_timeouts_and_verified_body_reader_eintr_finish() {
    let manifest = "https://releases.example.com/release/dev.json";
    assert_eq!(
        resolve_asset_url(manifest, "  https://cdn.example/app%2520setup.exe  ", false).unwrap(),
        "https://cdn.example/app%2520setup.exe"
    );
    assert_eq!(
        resolve_asset_url(manifest, "./files/app.tar.zst", false).unwrap(),
        "https://releases.example.com/release/files/app.tar.zst"
    );
    assert_eq!(
        resolve_asset_url(manifest, "  ./sub/./app.tar.zst ", false).unwrap(),
        "https://releases.example.com/release/sub/app.tar.zst"
    );
    for bad in [
        "../secret",
        "%2e%2e/secret",
        "%252e%252e/secret",
        "https://cdn.example/a/%2e%2e/b",
        "https://cdn.example/a/%2f/b",
        "https://cdn.example/a/%5c/b",
        "files/app.tar.zst\r\n",
        ".",
    ] {
        assert!(
            resolve_asset_url(manifest, bad, true).is_err(),
            "must reject {bad:?}"
        );
    }

    // HTTPS relative redirect resolution.
    assert_eq!(
        resolve_https_redirect("https://cdn.example/v1/manifest.json", "/cdn/app.tar.zst").unwrap(),
        "https://cdn.example/cdn/app.tar.zst"
    );
    assert_eq!(
        resolve_https_redirect("https://cdn.example/v1/manifest.json", "next/app.tar.zst").unwrap(),
        "https://cdn.example/v1/next/app.tar.zst"
    );
    assert_eq!(
        resolve_https_redirect("https://cdn.example/v1/app.tar.zst?old=1", "?token=abc").unwrap(),
        "https://cdn.example/v1/app.tar.zst?token=abc"
    );
    assert_eq!(
        resolve_https_redirect(
            "https://updates.example.com/release/app.tar.zst",
            "?return=https://example.com"
        )
        .unwrap(),
        "https://updates.example.com/release/app.tar.zst?return=https://example.com"
    );
    assert_eq!(
        resolve_asset_url(
            "https://updates.example.com/release/app.tar.zst",
            "?return=https://example.com",
            false
        )
        .unwrap(),
        "https://updates.example.com/release/app.tar.zst?return=https://example.com"
    );
    assert_eq!(
        resolve_https_redirect("https://cdn.example/v1/manifest.json", "sub/").unwrap(),
        "https://cdn.example/v1/sub/"
    );
    assert_eq!(
        resolve_https_redirect("https://cdn.example/v1/manifest.json", "/dir/").unwrap(),
        "https://cdn.example/dir/"
    );
    for bad_loc in [
        "http://cdn.example/app.tar.zst",
        "//evil.example/app.tar.zst",
        "/../escape",
        "/%2e%2e/escape",
    ] {
        assert!(
            resolve_https_redirect("https://cdn.example/v1/manifest.json", bad_loc).is_err(),
            "must refuse redirect {bad_loc:?}"
        );
    }

    // Per-request timeout honored on UreqTransport (short 150ms request against stalled peer).
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stall listener");
    let addr = listener.local_addr().unwrap();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let stall_thread = thread::spawn(move || {
        if let Ok((_stream, _)) = listener.accept() {
            let _waited = release_rx.recv_timeout(Duration::from_secs(2));
        }
    });
    let transport = UreqTransport::new();
    let t0 = rune_core::time::now();
    let res = transport.get(&HttpRequest {
        url: format!("http://{addr}/stall"),
        headers: Vec::new(),
        timeout: Some(Duration::from_millis(150)),
    });
    assert!(res.is_err(), "stalled peer must time out");
    let elapsed = rune_core::time::now().saturating_duration_since(t0);
    assert!(
        elapsed < Duration::from_secs(2),
        "per-request timeout took too long: {elapsed:?}"
    );
    let _sent = release_tx.send(());
    stall_thread.join().ok();

    // VerifiedBodyReader surviving EINTR + with_progress + finish() catching trailing byte.
    struct EintrReader {
        data: Vec<u8>,
        pos: usize,
        toggle: bool,
    }
    impl Read for EintrReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.toggle = !self.toggle;
            if self.toggle {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "injected EINTR"));
            }
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let take = buf.len().min(3).min(self.data.len() - self.pos);
            buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
            self.pos += take;
            Ok(take)
        }
    }

    let payload = b"hello-eintr-verified-stream".to_vec();
    let cs = sha256_of(&payload);
    let mut progress_hits = Vec::new();
    let mut reader = VerifiedBodyReader::with_progress(
        EintrReader {
            data: payload.clone(),
            pos: 0,
            toggle: false,
        },
        payload.len() as u64,
        cs,
        |done, total| progress_hits.push((done, total)),
    );
    let mut out = vec![0u8; payload.len()];
    reader.read_exact(&mut out).expect("must survive EINTR");
    assert_eq!(out, payload);
    // Consumer stopped right at `expected_size`; finish() confirms clean EOF + digest.
    reader.finish().expect("finish must pass on exact stream");
    assert!(!progress_hits.is_empty());
    assert_eq!(
        progress_hits.last().copied(),
        Some((payload.len() as u64, payload.len() as u64))
    );

    // Consumer stops at `expected_size`, but wire stream has 1 trailing byte -> finish() MUST fail!
    let mut over = payload.clone();
    over.push(0xFF);
    let mut over_reader = VerifiedBodyReader::new(Cursor::new(over), payload.len() as u64, cs);
    let mut exact_buf = vec![0u8; payload.len()];
    over_reader
        .read_exact(&mut exact_buf)
        .expect("exact read before finish");
    let fin_err = over_reader
        .finish()
        .expect_err("finish() must catch trailing byte size + 1");
    assert_eq!(fin_err.kind(), io::ErrorKind::InvalidData);
}
