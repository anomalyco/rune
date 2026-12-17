//! Torture suite for HTTP transport, `VerifiedBodyReader`, ETag/keep-alive/redirect/size-cap
//! enforcement, canonical Ed25519 `verify_strict` + monotonic `sequence`, `ElectronYamlFeed`,
//! built-in JSON/GitHub/Anomaly feeds, `FileUpdateStore`, `FaultPlan`, `InstallLock`, and
//! `UpdaterService` quit-consent & progress-revision separation.

#![forbid(unsafe_code)]

use std::io::{Cursor, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rune_base64::STANDARD;
use rune_sha::{Sha256, Sha512};

use super::loopback_server::{FaultBehavior, LoopbackFaultServer};
use crate::config::UpdaterConfig;
use crate::engine::UpdateEngine;
use crate::fault::{FaultAction, FaultLedger, FaultPlan, FaultSite, check_site, with_fault_plan};
use crate::feed::{
    AnomalyFeed, CheckCtx, ElectronYamlFeed, Feed, FeedOutcome, GitHubReleasesFeed,
    MAX_MANIFEST_BYTES, ManifestCache, StaticJsonFeed, VersionPolicy, allowed_update_url,
    resolve_asset_url, sanitize_etag,
};
use crate::model::{
    BuildChannel, Checksum, InstallKind, LinuxPkgKind, PatchFormat, Payload, PayloadFormat,
    StagePhase, TargetArch, TargetOs, TargetPlatform, UpdateErrorKind,
};
use crate::store::{FileUpdateStore, MemoryUpdateStore, StoreData, UpdateStore};
use crate::transport::{
    HttpRequest, Transport, TransportError, UreqTransport, VerifiedBodyReader, copy_verified,
};
use crate::trust::{
    PatchSigningMeta, SequenceState, SignatureMode, TargetSigningMeta, TrustPolicy,
    public_key_from_secret, sign_patch, sign_target, verify_signature_strict,
};
use crate::tx::{BundleTx, InstallLock, TxState};

fn sha256_of(bytes: &[u8]) -> Checksum {
    let mut h = Sha256::new();
    h.update(bytes);
    Checksum::Sha256(h.finalize())
}

fn sha512_of(bytes: &[u8]) -> Checksum {
    let mut h = Sha512::new();
    h.update(bytes);
    Checksum::Sha512(h.finalize())
}

fn linux_platform() -> TargetPlatform {
    TargetPlatform {
        os: TargetOs::Linux,
        arch: TargetArch::X86_64,
        install: InstallKind::Linux(LinuxPkgKind::AppImage),
    }
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("rune-upd-b2-{name}-{}-{n}", std::process::id()));
    std::fs::remove_dir_all(&p).ok();
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn loopback_etag_304_keepalive_cold_304_and_control_byte_strip() {
    let srv = LoopbackFaultServer::start();
    let payload_bytes = b"verified-payload-contents";
    let payload_sha = sha256_of(payload_bytes).to_hex();
    let manifest = rune_json::to_string(&rune_json::json!({
        "schema": 1,
        "app": "demo",
        "artifact": "desktop",
        "channel": "stable",
        "sequence": 1,
        "release": {
            "version": "1.0.0",
            "rollout_percent": 100,
            "targets": {
                "linux-x86_64": {
                    "url": "app.tar.zst",
                    "size": payload_bytes.len(),
                    "sha256": payload_sha.as_str()
                }
            }
        }
    }))
    .unwrap();

    // Note: sanitize_etag strips control chars (\x07, \x1f, \0, \r, \n) before caching & If-None-Match.
    assert_eq!(sanitize_etag("\"v1\x00\x07\r\n\x1f\""), "\"v1\"");

    srv.route(
        "/feed/latest.json",
        FaultBehavior::EtagCached {
            etag_header: "\"etag-1\"".to_owned(),
            expected_inm: "\"etag-1\"".to_owned(),
            body: manifest.into_bytes(),
        },
    );
    srv.route("/cold-304.json", FaultBehavior::Always304);

    let transport = UreqTransport::new().with_timeout(Duration::from_secs(5));
    let cache = ManifestCache::new();
    let ctx = CheckCtx {
        transport: &transport,
        platform: linux_platform(),
        current_version: "1.0.0",
        installed_sha256: None,
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 0,
        preferred_targets: &[],
        cache: Some(&cache),
    };

    let feed = StaticJsonFeed::new(srv.url("/feed/latest.json"));
    assert_eq!(feed.check(&ctx).unwrap(), FeedOutcome::UpToDate);
    assert_eq!(feed.check(&ctx).unwrap(), FeedOutcome::NotModified);
    assert_eq!(srv.request_count(), 2);
    assert_eq!(
        srv.accept_count(),
        1,
        "keep-alive must reuse the same TCP socket across 200 and 304"
    );
    assert!(
        srv.last_headers()
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("if-none-match") && v == r#""etag-1""#),
        "second request must send sanitized If-None-Match header"
    );

    // Cold 304 without cached manifest MUST be refused.
    let cold_err = ctx
        .fetch_manifest_cached(&srv.url("/cold-304.json"), &[])
        .unwrap_err();
    assert!(matches!(cold_err.kind(), UpdateErrorKind::Format(_)));
}

#[test]
fn loopback_faults_rst_size_bounds_bitflip_redirects_and_manifest_cap() {
    let srv = LoopbackFaultServer::start();
    srv.route(
        "/rst.bin",
        FaultBehavior::MidStreamRst {
            declared_len: 8192,
            partial: vec![0xAA; 256],
        },
    );
    srv.route(
        "/redir.json",
        FaultBehavior::Redirect302 {
            location: srv.url("/target.json"),
        },
    );
    srv.route(
        "/huge.json",
        FaultBehavior::OversizedBody {
            body: vec![b' '; MAX_MANIFEST_BYTES + 1],
        },
    );
    let mut bad_payload = b"hello-world-payload-bytes".to_vec();
    let expected_cs = sha256_of(&bad_payload);
    // Flip final byte on the wire!
    *bad_payload.last_mut().unwrap() ^= 0x01;
    srv.route(
        "/bitflip.bin",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: bad_payload.clone(),
        },
    );

    let transport = UreqTransport::new().with_timeout(Duration::from_secs(5));

    // 1. Mid-stream TCP RST fails VerifiedBodyReader cleanly.
    let resp = transport
        .get(&HttpRequest {
            url: srv.url("/rst.bin"),
            headers: Vec::new(),
            timeout: None,
        })
        .unwrap();
    let mut sink = Vec::new();
    let err = copy_verified(
        resp.body,
        &mut sink,
        8192,
        sha256_of(&vec![0xAA; 8192]),
        |_, _| {},
    )
    .unwrap_err();
    assert!(matches!(err.kind(), UpdateErrorKind::Io(_)));

    // 2. Loopback 302 redirect MUST be refused (`max_redirects(0)`).
    let redir_err = transport
        .get(&HttpRequest {
            url: srv.url("/redir.json"),
            headers: Vec::new(),
            timeout: None,
        })
        .err()
        .expect("302 must fail");
    assert!(matches!(redir_err, TransportError::RedirectRefused(_)));

    // 3. Non-loopback HTTP URL MUST be refused.
    assert!(!allowed_update_url("http://example.com/latest.json"));
    let http_err = transport
        .get(&HttpRequest {
            url: "http://example.com/latest.json".to_owned(),
            headers: Vec::new(),
            timeout: None,
        })
        .err()
        .expect("non-loopback HTTP must fail");
    assert!(matches!(http_err, TransportError::Policy(_)));

    // 4. Manifest > 256 KiB MUST be refused.
    let ctx = CheckCtx {
        transport: &transport,
        platform: linux_platform(),
        current_version: "1.0.0",
        installed_sha256: None,
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 0,
        preferred_targets: &[],
        cache: None,
    };
    let cap_err = ctx
        .fetch_manifest_cached(&srv.url("/huge.json"), &[])
        .unwrap_err();
    assert!(matches!(cap_err.kind(), UpdateErrorKind::Format(_)));

    // 5. size - 1 EOF AND immediate size + 1 trailing byte rejection in VerifiedBodyReader.
    let exact = b"0123456789";
    let exact_cs = sha256_of(exact);
    let mut short_out = Vec::new();
    let short_err = copy_verified(
        Cursor::new(&exact[..exact.len() - 1]),
        &mut short_out,
        exact.len() as u64,
        exact_cs,
        |_, _| {},
    )
    .unwrap_err();
    assert!(matches!(short_err.kind(), UpdateErrorKind::Io(_)));

    let mut over_bytes = exact.to_vec();
    over_bytes.push(0xFF);
    let mut over_reader =
        VerifiedBodyReader::new(Cursor::new(over_bytes), exact.len() as u64, exact_cs);
    let mut buf = [0u8; 64];
    let over_err = over_reader.read(&mut buf).unwrap_err();
    assert_eq!(over_err.kind(), std::io::ErrorKind::InvalidData);

    // 6. Final-byte bitflip rejected BEFORE StagePhase::Verifying or chmod +x, removing temp file!
    let dir = temp_dir("bitflip");
    let cfg = UpdaterConfig::new("demo", "1.0.0");
    let engine = UpdateEngine::new(
        cfg,
        Arc::new(StaticJsonFeed::new(srv.url("/feed.json"))),
        Arc::new(UreqTransport::new()),
        Arc::new(MemoryUpdateStore::default()),
    );
    let payload = Payload {
        format: PayloadFormat::AppImage,
        url: srv.url("/bitflip.bin"),
        size: bad_payload.len() as u64,
        checksum: expected_cs,
        signature: None,
        deltas: Vec::new(),
    };
    let mut phases = Vec::new();
    let dl_err = engine
        .download_verified_payload(&payload, &dir, "app.AppImage", |p| phases.push(p))
        .unwrap_err();
    assert!(matches!(dl_err.kind(), UpdateErrorKind::Verification(_)));
    assert!(
        !phases.iter().any(|p| matches!(p, StagePhase::Verifying)),
        "Verifying / chmod +x must NEVER be reached after a bitflip"
    );
    assert!(
        !dir.join("app.AppImage").exists(),
        "corrupted payload file must be removed immediately"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn ed25519_verify_strict_key_rotation_target_confusion_and_sequence_monotonicity() {
    let sk0 = [0x11u8; 32];
    let sk1 = [0x22u8; 32];
    let pk0 = public_key_from_secret(&sk0);
    let pk1 = public_key_from_secret(&sk1);

    let payload_cs = sha256_of(b"release-42-payload");
    let meta = TargetSigningMeta {
        app: "opencode",
        artifact: "desktop-rune",
        channel: "stable",
        sequence: 42,
        version: "2.0.0",
        target_key: "linux-x86_64",
        size: 18,
        checksum: payload_cs,
    };

    let sig_k1 = sign_target(&sk1, meta).expect("sign target");

    // Key rotation: [Key0, Key1] accepts Key1; [Key0] alone rejects Key1.
    let policy_rotated = TrustPolicy {
        ed25519_public_keys: vec![pk0, pk1],
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    };
    let seq_state = policy_rotated
        .verify_target(meta, Some(&sig_k1), None)
        .expect("rotated key verifies")
        .expect("sequence state");
    assert_eq!(seq_state.last_sequence, 42);

    let policy_k0_only = TrustPolicy {
        ed25519_public_keys: vec![pk0],
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    };
    assert!(
        policy_k0_only
            .verify_target(meta, Some(&sig_k1), None)
            .is_err()
    );

    // 1-bit flip in signature bytes MUST fail verify_strict.
    let mut raw_sig = STANDARD.decode(&sig_k1).unwrap();
    for bit_idx in [0usize, 31, 63] {
        raw_sig[bit_idx] ^= 0x01;
        let bad_sig = STANDARD.encode(&raw_sig);
        assert!(
            policy_rotated
                .verify_target(meta, Some(&bad_sig), None)
                .is_err()
        );
        raw_sig[bit_idx] ^= 0x01;
    }

    // Target-confusion swap: valid sig for linux-x86_64 presented as darwin-aarch64 MUST fail.
    let swapped_target = TargetSigningMeta {
        target_key: "darwin-aarch64",
        ..meta
    };
    assert!(
        policy_rotated
            .verify_target(swapped_target, Some(&sig_k1), None)
            .is_err()
    );

    // Sequence downgrade (41 < 42) -> DowngradeRejected.
    let older_meta = TargetSigningMeta {
        sequence: 41,
        ..meta
    };
    let sig_41 = sign_target(&sk1, older_meta).unwrap();
    let down_err = policy_rotated
        .verify_target(older_meta, Some(&sig_41), Some(&seq_state))
        .unwrap_err();
    assert_eq!(
        down_err.kind(),
        &UpdateErrorKind::DowngradeRejected {
            current: 42,
            offered: 41,
        }
    );

    // Sequence equivocation (same sequence 42, different digest) -> EquivocationRejected.
    let equiv_meta = TargetSigningMeta {
        checksum: sha256_of(b"evil-42-payload"),
        ..meta
    };
    let sig_equiv = sign_target(&sk1, equiv_meta).unwrap();
    let equiv_err = policy_rotated
        .verify_target(equiv_meta, Some(&sig_equiv), Some(&seq_state))
        .unwrap_err();
    assert_eq!(
        equiv_err.kind(),
        &UpdateErrorKind::EquivocationRejected { sequence: 42 }
    );

    // Missing signature rejected in Required mode, allowed in WhenPresent (bad sig still fails!).
    assert!(policy_rotated.verify_target(meta, None, None).is_err());
    let policy_when_present = TrustPolicy {
        signature_mode: SignatureMode::WhenPresent,
        ..policy_rotated.clone()
    };
    assert!(policy_when_present.verify_target(meta, None, None).is_ok());
    assert!(
        policy_when_present
            .verify_target(meta, Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="), None)
            .is_err()
    );

    // Control/NUL character in tuple field rejected.
    let nul_meta = TargetSigningMeta {
        channel: "stable\0evil",
        ..meta
    };
    assert!(sign_target(&sk1, nul_meta).is_err());

    // 11-field patch signing & verification + format swap rejection.
    let from_hex = sha256_of(b"old-v1").to_hex();
    let to_hex = payload_cs.to_hex();
    let patch_cs = sha256_of(b"patch-bytes");
    let patch_meta = PatchSigningMeta {
        app: "opencode",
        artifact: "desktop-rune",
        channel: "stable",
        sequence: 42,
        version: "2.0.0",
        target_key: "linux-x86_64",
        patch_format: PatchFormat::RunePatchV1,
        from_sha256: &from_hex,
        target_sha256: &to_hex,
        patch_size: 11,
        patch_checksum: patch_cs,
    };
    let patch_sig = sign_patch(&sk1, patch_meta).unwrap();
    assert!(
        policy_rotated
            .verify_patch(patch_meta, Some(&patch_sig))
            .is_ok()
    );
    let swapped_fmt = PatchSigningMeta {
        patch_format: PatchFormat::OcPatchV1,
        ..patch_meta
    };
    assert!(
        policy_rotated
            .verify_patch(swapped_fmt, Some(&patch_sig))
            .is_err()
    );
    assert!(verify_signature_strict(&[], b"msg", &patch_sig).is_err());
}

#[test]
fn electron_yaml_end_to_end_sha512_and_adversarial_bombs() {
    let srv = LoopbackFaultServer::start();
    let app_bytes = b"electron-appimage-v2-verified-bytes";
    let sha512_cs = sha512_of(app_bytes);
    let sha512_b64 = STANDARD.encode(sha512_cs.as_bytes());

    let yml = format!(
        "version: 2.3.0\nfiles:\n  - url: App-2.3.0-x86_64.AppImage.blockmap\n    sha512: {sha512_b64}\n    size: 100\n  - url: App-2.3.0-x86_64.AppImage\n    sha512: {sha512_b64}\n    size: {}\npath: App-2.3.0-x86_64.AppImage\nsha512: {sha512_b64}\nstagingPercentage: 50\nreleaseDate: '2026-12-13T00:00:00.000Z'\n",
        app_bytes.len()
    );
    srv.route(
        "/releases/latest-linux.yml",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: yml.into_bytes(),
        },
    );
    srv.route(
        "/releases/App-2.3.0-x86_64.AppImage",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: app_bytes.to_vec(),
        },
    );

    let transport = UreqTransport::new();
    let feed = ElectronYamlFeed::new(srv.url("/releases"));

    // Rollout bucket 75 >= stagingPercentage 50 -> RolloutDeferred.
    let ctx_deferred = CheckCtx {
        transport: &transport,
        platform: linux_platform(),
        current_version: "2.2.0",
        installed_sha256: None,
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 75,
        preferred_targets: &[],
        cache: None,
    };
    assert_eq!(
        feed.check(&ctx_deferred).unwrap(),
        FeedOutcome::RolloutDeferred {
            version: "2.3.0".to_owned()
        }
    );

    // Rollout bucket 10 < 50 -> Available with SHA-512 payload, .blockmap ignored, verified end-to-end!
    let ctx_ok = CheckCtx {
        rollout_bucket: 10,
        ..ctx_deferred
    };
    let FeedOutcome::Available(cand) = feed.check(&ctx_ok).unwrap() else {
        panic!("expected Available");
    };
    let payload = cand.offer.payload.expect("payload");
    assert!(payload.url.ends_with("/releases/App-2.3.0-x86_64.AppImage"));
    assert_eq!(payload.checksum, sha512_cs);

    let resp = transport
        .get(&HttpRequest {
            url: payload.url.clone(),
            headers: Vec::new(),
            timeout: None,
        })
        .unwrap();
    let mut downloaded = Vec::new();
    copy_verified(
        resp.body,
        &mut downloaded,
        payload.size,
        payload.checksum,
        |_, _| {},
    )
    .expect("end-to-end SHA-512 download verification");
    assert_eq!(downloaded, app_bytes);

    // Disguised 32-byte SHA-256 in `sha512:` MUST fail!
    let sha256_b64 = STANDARD.encode(sha256_of(app_bytes).as_bytes());
    let bad_sha = format!(
        "version: 2.3.0\nfiles:\n  - url: app.AppImage\n    sha512: {sha256_b64}\n    size: 10\n"
    );
    assert!(
        feed.parse_and_select(
            &bad_sha,
            &srv.url("/releases/latest-linux.yml"),
            &ctx_ok,
            false
        )
        .is_err()
    );

    // `size: 0` MUST fail!
    let zero_size = format!(
        "version: 2.3.0\nfiles:\n  - url: app.AppImage\n    sha512: {sha512_b64}\n    size: 0\n"
    );
    assert!(
        feed.parse_and_select(
            &zero_size,
            &srv.url("/releases/latest-linux.yml"),
            &ctx_ok,
            false
        )
        .is_err()
    );

    // Traversal & bad schemes MUST fail!
    for bad_url in [
        "../../evil.AppImage",
        "%2e%2e/evil.AppImage",
        "file:///etc/passwd",
        "http://evil.example/app.AppImage",
        "app.AppImage\r\nX-Injected: 1",
        "..\\evil.AppImage",
    ] {
        assert!(
            resolve_asset_url(
                "https://releases.example.com/latest-linux.yml",
                bad_url,
                false
            )
            .is_err(),
            "must reject {bad_url:?}"
        );
    }

    // YAML bombs: anchors, aliases, merge, custom tags, >128 files, >256 KiB.
    for bomb in [
        "version: &a 2.3.0\n",
        "version: *a\n",
        "version: 2.3.0\n<<: *base\n",
        "version: !!python/object/apply:os.system ['id']\n",
    ] {
        assert!(
            feed.parse_and_select(bomb, &srv.url("/releases/latest-linux.yml"), &ctx_ok, false)
                .is_err(),
            "must reject YAML bomb {bomb:?}"
        );
    }
    let mut too_many = String::from("version: 2.3.0\nfiles:\n");
    for i in 0..129 {
        too_many.push_str(&format!(
            "  - url: f{i}.AppImage\n    sha512: {sha512_b64}\n    size: 10\n"
        ));
    }
    assert!(
        feed.parse_and_select(
            &too_many,
            &srv.url("/releases/latest-linux.yml"),
            &ctx_ok,
            false
        )
        .is_err()
    );
    // Strict architecture exclusion: arm64-only YAML MUST return NoTarget on x86_64,
    // and x64-only YAML MUST return NoTarget on aarch64; universal works on both.
    let arm_only_yml = format!(
        "version: 2.3.0\nfiles:\n  - url: App-2.3.0-arm64.zip\n    sha512: {sha512_b64}\n    size: 10\n"
    );
    assert_eq!(
        feed.parse_and_select(
            &arm_only_yml,
            &srv.url("/releases/latest-mac.yml"),
            &CheckCtx {
                platform: TargetPlatform {
                    os: TargetOs::Macos,
                    arch: TargetArch::X86_64,
                    install: InstallKind::MacosApp,
                },
                ..ctx_ok
            },
            false
        )
        .unwrap(),
        FeedOutcome::NoTarget
    );
    let x64_only_yml = format!(
        "version: 2.3.0\nfiles:\n  - url: App-2.3.0-x86_64.AppImage\n    sha512: {sha512_b64}\n    size: 10\n"
    );
    assert_eq!(
        feed.parse_and_select(
            &x64_only_yml,
            &srv.url("/releases/latest-linux.yml"),
            &CheckCtx {
                platform: TargetPlatform {
                    os: TargetOs::Linux,
                    arch: TargetArch::Aarch64,
                    install: InstallKind::Linux(LinuxPkgKind::AppImage),
                },
                ..ctx_ok
            },
            false
        )
        .unwrap(),
        FeedOutcome::NoTarget
    );
    let universal_yml = format!(
        "version: 2.3.0\nfiles:\n  - url: App-2.3.0-universal.zip\n    sha512: {sha512_b64}\n    size: 10\n"
    );
    assert!(matches!(
        feed.parse_and_select(
            &universal_yml,
            &srv.url("/releases/latest-mac.yml"),
            &CheckCtx {
                platform: TargetPlatform {
                    os: TargetOs::Macos,
                    arch: TargetArch::Aarch64,
                    install: InstallKind::MacosApp,
                },
                ..ctx_ok
            },
            false
        )
        .unwrap(),
        FeedOutcome::Available(_)
    ));

    let oversized_yaml = format!("version: 2.3.0\n# {}\n", "x".repeat(MAX_MANIFEST_BYTES));
    assert!(
        feed.parse_and_select(
            &oversized_yaml,
            &srv.url("/releases/latest-linux.yml"),
            &ctx_ok,
            false
        )
        .is_err()
    );
}

#[test]
fn tauri_flat_json_github_anomaly_store_fault_plan_and_install_lock() {
    let srv = LoopbackFaultServer::start();
    let cs = sha256_of(b"tauri-payload").to_hex();
    let tauri_json = rune_json::to_string(&rune_json::json!({
        "version": "1.5.0",
        "notes": "Bug fixes",
        "platforms": {
            "linux-x86_64": {
                "url": srv.url("/assets/app.tar.zst"),
                "size": 13,
                "sha256": cs.as_str()
            }
        }
    }))
    .unwrap();
    srv.route(
        "/acme/app/releases/latest/download/latest.json",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: tauri_json.into_bytes(),
        },
    );

    let anomaly_json = rune_json::to_string(&rune_json::json!({
        "schema": 1,
        "app": "opencode",
        "artifact": "desktop-rune",
        "channel": "dev",
        "sequence": 7,
        "release": {
            "version": "1.2.0-dev.7",
            "rollout_percent": 100,
            "targets": {
                "linux-x64-zst": {
                    "url": "/release/opencode/files/app.tar.zst",
                    "size": 13,
                    "sha256": cs.as_str()
                }
            }
        }
    }))
    .unwrap();
    srv.route(
        "/release/opencode/desktop-rune/dev.json",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: anomaly_json.into_bytes(),
        },
    );

    let transport = UreqTransport::new();
    let ctx = CheckCtx {
        transport: &transport,
        platform: linux_platform(),
        current_version: "1.0.0",
        installed_sha256: None,
        build_channel: BuildChannel::Dev,
        feed_channel: "dev",
        rollout_bucket: 0,
        preferred_targets: &[],
        cache: None,
    };

    let gh = GitHubReleasesFeed::latest_download("acme", "app")
        .with_web_base(srv.base())
        .with_version_policy(VersionPolicy::SemverNewer);
    let FeedOutcome::Available(gh_cand) = gh.check(&ctx).unwrap() else {
        panic!("expected github Available");
    };
    assert_eq!(gh_cand.offer.version, "1.5.0");

    let anomaly = AnomalyFeed::new(srv.url("/release"), "opencode", "desktop-rune", "dev");
    let FeedOutcome::Available(an_cand) = anomaly.check(&ctx).unwrap() else {
        panic!("expected anomaly Available");
    };
    assert_eq!(an_cand.target_key, "linux-x64-zst");
    assert_eq!(
        an_cand.offer.payload.unwrap().url,
        srv.url("/release/opencode/files/app.tar.zst")
    );

    // Atomic FileUpdateStore + FaultPlan + FaultLedger + InstallLock.
    let dir = temp_dir("store-lock");
    let store = FileUpdateStore::new(dir.join("state.json"));
    let data = StoreData {
        ready_version: Some("1.5.0".to_owned()),
        rollout_bucket: Some(12),
        last_sequence: Some(SequenceState {
            last_sequence: 7,
            last_digest: format!("sha256:{cs}"),
        }),
        ..StoreData::default()
    };
    store.save(&data).unwrap();
    assert_eq!(store.load().unwrap(), data);

    let ledger_path = dir.join("ledger.jsonl");
    let plan = FaultPlan::default()
        .with_rule(
            FaultSite::BeforeSwap,
            FaultAction::Fail("injected".to_owned()),
        )
        .with_ledger(&ledger_path);
    with_fault_plan(plan, || {
        assert_eq!(
            check_site(&FaultSite::BeforeSwap),
            Some(FaultAction::Fail("injected".to_owned()))
        );
    });
    assert_eq!(FaultLedger::new(&ledger_path).read_all().unwrap().len(), 1);

    let live_path = dir.join("MyApp");
    let lock = InstallLock::acquire(&live_path, false).expect("acquire lock");
    assert!(lock.path().exists());
    assert!(
        InstallLock::acquire(&live_path, false).is_err(),
        "second non-blocking lock must fail while first is held"
    );
    let lock_path = lock.path().to_path_buf();
    drop(lock);
    assert!(
        lock_path.exists(),
        "persistent .install.lock must NEVER be unlinked on drop"
    );
    let mut tx = BundleTx::new(&live_path);
    tx.acquire_lock(false).expect("re-acquire via BundleTx");
    assert_eq!(tx.state(), TxState::Locked);
    std::fs::remove_dir_all(&dir).ok();

    // Fresh installs must derive and persist a stable rollout bucket in 0..100 (never hardcoded 0).
    let mut seen_buckets = std::collections::HashSet::new();
    for i in 0..24 {
        let fresh_store = Arc::new(MemoryUpdateStore::default());
        let mut cfg = UpdaterConfig::new(format!("demo-{i}"), "1.0.0");
        cfg.trust.signature_mode = SignatureMode::Disabled;
        let engine = UpdateEngine::new(
            cfg,
            Arc::new(AnomalyFeed::new(
                srv.url("/release"),
                "opencode",
                "desktop-rune",
                "dev",
            )),
            Arc::new(UreqTransport::new()),
            fresh_store.clone(),
        );
        let _ = engine.check_feed(linux_platform(), &[]).unwrap();
        let first = fresh_store
            .load()
            .unwrap()
            .rollout_bucket
            .expect("rollout bucket must be persisted on first check");
        assert!(first < 100);
        let _ = engine.check_feed(linux_platform(), &[]).unwrap();
        assert_eq!(
            fresh_store.load().unwrap().rollout_bucket,
            Some(first),
            "persisted rollout bucket must remain stable across checks"
        );
        seen_buckets.insert(first);
    }
    assert!(
        seen_buckets.len() > 1,
        "fresh installs must not all enroll into bucket 0"
    );

    // Corrupt FileUpdateStore MUST propagate Err and never be overwritten with empty defaults.
    let corrupt_dir = temp_dir("corrupt-store");
    let corrupt_path = corrupt_dir.join("state.json");
    std::fs::write(&corrupt_path, b"{not-valid-json").unwrap();
    let corrupt_store = Arc::new(FileUpdateStore::new(&corrupt_path));
    assert!(corrupt_store.write_ready("9.9.9").is_err());
    let mut corrupt_cfg = UpdaterConfig::new("corrupt-demo", "1.0.0");
    corrupt_cfg.trust.signature_mode = SignatureMode::Disabled;
    let corrupt_engine = UpdateEngine::new(
        corrupt_cfg,
        Arc::new(AnomalyFeed::new(
            srv.url("/release"),
            "opencode",
            "desktop-rune",
            "dev",
        )),
        Arc::new(UreqTransport::new()),
        corrupt_store,
    );
    assert!(corrupt_engine.check_feed(linux_platform(), &[]).is_err());
    assert_eq!(
        std::fs::read(&corrupt_path).unwrap(),
        b"{not-valid-json",
        "corrupt store file must never be silently overwritten on load failure"
    );
    std::fs::remove_dir_all(&corrupt_dir).ok();
}

#[test]
fn redirect_origin_comparison_and_sensitive_header_stripping() {
    for (a, b) in [
        ("https://cdn.example.com/a", "https://cdn.example.com/b?x=1"),
        ("https://CDN.Example.COM/a", "https://cdn.example.com:443/b#f"),
        ("HTTPS://cdn.example.com:443", "https://cdn.example.com?q=1"),
        ("http://localhost/a", "http://LOCALHOST:80/b"),
        ("https://[::1]/a", "https://[::1]:443/b"),
        ("https://[2001:DB8::1]/a", "https://[2001:db8::1]/b"),
        // Empty port normalizes to the scheme default in `rune_http::Url::parse` (RFC 3986 §3.2.3).
        ("https://cdn.example.com:/a", "https://cdn.example.com/a"),
    ] {
        assert!(
            UreqTransport::same_url_origin_for_test(a, b),
            "expected same origin for {a:?} and {b:?}"
        );
    }

    for (a, b) in [
        ("https://cdn.example.com/a", "https://other.example.com/a"),
        ("https://cdn.example.com/a", "https://cdn.example.com:8443/a"),
        ("https://cdn.example.com/a", "http://cdn.example.com/a"),
        ("https://cdn.example.com/a", "http://cdn.example.com:443/a"),
        ("https://cdn.example.com/a", "https://cdn.example.com./a"),
        ("https://[::1]/a", "https://[::1]:8443/a"),
        ("https://[::1]/a", "https://::1/a"),
        ("https://user@cdn.example.com/a", "https://cdn.example.com/a"),
        ("https://user@cdn.example.com/a", "https://user@cdn.example.com/b"),
        ("https://cdn.example.com::/a", "https://cdn.example.com/a"),
        ("https://cdn.example.com:0/a", "https://cdn.example.com/a"),
        ("not-a-url", "https://cdn.example.com/a"),
        ("https://cdn.example.com/a", ""),
        ("ftp://cdn.example.com/a", "ftp://cdn.example.com/b"),
    ] {
        assert!(
            !UreqTransport::same_url_origin_for_test(a, b),
            "expected different origin for {a:?} and {b:?}"
        );
    }

    let mk = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    let mut headers = mk(&[
        ("Authorization", "Bearer tok"),
        ("proxy-authorization", "Basic xyz"),
        ("Cookie", "sid=1"),
        ("COOKIE", "sid=2"),
        ("Accept", "*/*"),
        ("If-None-Match", "\"v1\""),
        ("Range", "bytes=0-15"),
    ]);
    UreqTransport::strip_sensitive_redirect_headers_for_test(&mut headers);
    assert_eq!(
        headers,
        mk(&[
            ("Accept", "*/*"),
            ("If-None-Match", "\"v1\""),
            ("Range", "bytes=0-15"),
        ])
    );

    let mut active = mk(&[
        ("Authorization", "Bearer secret"),
        ("Cookie", "c=1"),
        ("Accept", "*/*"),
    ]);
    let mut crossed = false;
    UreqTransport::advance_redirect_headers_for_test(
        "https://a.example/1",
        "https://A.EXAMPLE:443/2",
        &mut crossed,
        &mut active,
    );
    assert!(!crossed);
    assert_eq!(active.len(), 3);
    UreqTransport::advance_redirect_headers_for_test(
        "https://A.EXAMPLE:443/2",
        "https://b.example/3",
        &mut crossed,
        &mut active,
    );
    assert!(crossed);
    assert_eq!(active, mk(&[("Accept", "*/*")]));
    UreqTransport::advance_redirect_headers_for_test(
        "https://b.example/3",
        "https://a.example/4",
        &mut crossed,
        &mut active,
    );
    assert!(crossed);
    assert_eq!(active, mk(&[("Accept", "*/*")]));
}
