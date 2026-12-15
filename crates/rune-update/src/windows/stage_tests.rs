use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

use sha2::{Digest as _, Sha256};

use crate::config::UpdaterConfig;
use crate::feed::{CheckCtx, Feed, FeedCandidate, FeedOutcome};
use crate::machine::Target;
use crate::model::{
    BuildChannel, Checksum, DeliveryMode, Payload, PayloadFormat, UpdateError, UpdateOffer,
};
use crate::platform::Platform;
use crate::store::MemoryUpdateStore;
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use crate::trust::{
    SignatureMode, TargetSigningMeta, TrustPolicy, WindowsPublisherPolicy,
    public_key_from_secret, sign_target,
};
use crate::windows::{WindowsOptions, WindowsPlatform, beside, receipt};

struct StaticTransport(HashMap<String, Vec<u8>>);
impl Transport for StaticTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let (status, body) = self
            .0
            .get(&req.url)
            .map_or((404, Vec::new()), |b| (200, b.clone()));
        Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: Box::new(Cursor::new(body)),
        })
    }
}

struct FixedFeed(FeedCandidate);
impl Feed for FixedFeed {
    fn id(&self) -> &str {
        "fixed"
    }
    fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        Ok(FeedOutcome::Available(Box::new(self.0.clone())))
    }
}

fn sha256_of(bytes: &[u8]) -> Checksum {
    let mut h = Sha256::new();
    h.update(bytes);
    Checksum::Sha256(h.finalize().into())
}

#[test]
fn cached_fallback_adoption_enforces_verify_fallback_payload_in_mem_and_persisted() {
    let sb =
        std::env::temp_dir().join(format!("rune-update-fallback-sig-{}", std::process::id()));
    std::fs::remove_dir_all(&sb).ok();
    let (root, updates) = (sb.join("App"), sb.join("updates"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    let exe = "app.exe";
    std::fs::write(root.join(exe), b"MZ-v1").unwrap();

    let secret = [7u8; 32];
    let pub_key = public_key_from_secret(&secret);
    let primary_bytes = b"primary-tar-zst-corrupt-bytes".to_vec();
    let fb_bytes = b"fallback-zip-bytes".to_vec();
    let (arch_zst, arch_zip) = if cfg!(target_arch = "aarch64") {
        ("windows-arm64-zst", "windows-arm64")
    } else {
        ("windows-x64-zst", "windows-x64")
    };

    let primary_sha = sha256_of(&primary_bytes);
    let signed_sig = sign_target(
        &secret,
        TargetSigningMeta {
            app: "demo",
            artifact: "desktop",
            channel: "dev",
            sequence: 2,
            version: "2.0.0",
            target_key: arch_zst,
            size: primary_bytes.len() as u64,
            checksum: primary_sha,
        },
    )
    .unwrap();

    let fb_sha = sha256_of(&fb_bytes);
    let fb_sha_hex = fb_sha.to_hex();
    let cand = FeedCandidate {
        offer: UpdateOffer {
            version: "2.0.0".to_owned(),
            channel: BuildChannel::Dev,
            sequence: Some(2),
            notes: None,
            delivery: DeliveryMode::InAppRestart,
            payload: Some(Payload {
                format: PayloadFormat::TarZst,
                url: "https://updates.example/v2.tar.zst".to_owned(),
                size: primary_bytes.len() as u64,
                checksum: primary_sha,
                signature: Some(signed_sig),
                deltas: Vec::new(),
            }),
        },
        app: "demo".to_owned(),
        artifact: "desktop".to_owned(),
        channel: "dev".to_owned(),
        target_key: arch_zst.to_owned(),
        fallback: Some(Payload {
            format: PayloadFormat::Zip,
            url: "https://updates.example/v2.zip".to_owned(),
            size: fb_bytes.len() as u64,
            checksum: fb_sha,
            signature: None, // unsigned fallback MUST fail closed under SignatureMode::Required!
            deltas: Vec::new(),
        }),
        fallback_target_key: Some(arch_zip.to_owned()),
        alternate_sha256s: vec![fb_sha_hex.clone()],
        required: false,
        rollout_percent: 100,
    };

    let store = Arc::new(MemoryUpdateStore::default());
    let cached_fb_dir = beside(&root, &format!("ready-{fb_sha_hex}-1-1"));
    std::fs::create_dir_all(&cached_fb_dir).unwrap();
    std::fs::write(cached_fb_dir.join(exe), b"MZ-unverified-fallback").unwrap();
    receipt::stage(
        &root,
        &cached_fb_dir,
        exe,
        None,
        "2.0.0",
        &fb_sha_hex,
        store.as_ref(),
    )
    .unwrap();

    let mut cfg = UpdaterConfig::new("Demo", "1.0.0");
    cfg.app_slug = "demo".into();
    cfg.feed_channel = "dev".into();
    cfg.build_channel = BuildChannel::Dev;
    cfg.updates_dir = Some(updates);
    cfg.prewarm = false;
    cfg.trust = TrustPolicy {
        ed25519_public_keys: vec![pub_key],
        signature_mode: SignatureMode::Required,
        windows_publisher: WindowsPublisherPolicy::Disabled,
        ..TrustPolicy::default()
    };
    let opts = WindowsOptions {
        force_owned: true,
        policy_key: Some(format!(
            r"SOFTWARE\RuneUpdateTest\fb-{}",
            std::process::id()
        )),
        ..WindowsOptions::default()
    };
    let tr = Arc::new(StaticTransport(HashMap::from([(
        "https://updates.example/v2.tar.zst".to_owned(),
        primary_bytes,
    )])));
    let plat = WindowsPlatform::build(
        &root.join(exe),
        cfg,
        Arc::new(FixedFeed(cand)),
        tr,
        Some(store),
        None,
        opts,
    )
    .unwrap();

    assert_eq!(plat.check().unwrap(), Some(Target::Restart("2.0.0".into())));
    // 1. Persisted cached fallback must NOT be adopted without a valid signature.
    assert!(
        plat.stage(&|_, _, _| {}).is_err(),
        "persisted unsigned fallback must fail closed under SignatureMode::Required"
    );
    // 2. In-memory cached fallback must ALSO fail closed without a valid signature.
    *plat.staged.lock().unwrap() = Some(crate::windows::Staged {
        version: "2.0.0".to_owned(),
        sha256: fb_sha_hex,
        dir: cached_fb_dir,
        had_companion_dll: false,
        channel: None,
    });
    assert!(
        plat.stage(&|_, _, _| {}).is_err(),
        "in-memory unsigned fallback must fail closed under SignatureMode::Required"
    );

    std::fs::remove_dir_all(&sb).ok();
}

#[test]
fn external_download_with_no_available_url_fails_closed_instead_of_empty_string() {
    let sb = std::env::temp_dir().join(format!("rune-update-empty-ext-{}", std::process::id()));
    std::fs::remove_dir_all(&sb).ok();
    let (root, updates) = (sb.join("App"), sb.join("updates"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    let exe = "app.exe";
    std::fs::write(root.join(exe), b"MZ-v1").unwrap();

    let cand = FeedCandidate {
        offer: UpdateOffer {
            version: "2.0.0".to_owned(),
            channel: BuildChannel::Dev,
            sequence: Some(2),
            notes: None,
            delivery: DeliveryMode::ExternalDownload { url: "   ".into() },
            payload: None,
        },
        app: "demo".to_owned(),
        artifact: "desktop".to_owned(),
        channel: "dev".to_owned(),
        target_key: "windows-x64-zst".to_owned(),
        fallback: None,
        fallback_target_key: None,
        alternate_sha256s: Vec::new(),
        required: false,
        rollout_percent: 100,
    };
    let mut cfg = UpdaterConfig::new("Demo", "1.0.0");
    cfg.updates_dir = Some(updates);
    cfg.trust = TrustPolicy {
        signature_mode: SignatureMode::Disabled,
        windows_publisher: WindowsPublisherPolicy::Disabled,
        ..TrustPolicy::default()
    };
    let opts = WindowsOptions {
        force_owned: true,
        policy_key: Some(format!(
            r"SOFTWARE\RuneUpdateTest\ext-{}",
            std::process::id()
        )),
        ..WindowsOptions::default()
    };
    let plat = WindowsPlatform::build(
        &root.join(exe),
        cfg,
        Arc::new(FixedFeed(cand)),
        Arc::new(StaticTransport(HashMap::new())),
        None,
        None,
        opts,
    )
    .unwrap();
    let err = plat
        .check()
        .expect_err("empty external URL must fail closed instead of returning empty url");
    assert!(
        err.contains("no external installer download URL"),
        "got: {err}"
    );
    assert!(plat.fallback_download_url().is_none());
    std::fs::remove_dir_all(&sb).ok();
}
