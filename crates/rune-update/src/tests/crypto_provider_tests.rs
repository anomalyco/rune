//! Unit tests for injectable `SignatureVerifier` and `DigestProvider` hooks.

#![forbid(unsafe_code)]

use std::io::{Cursor, ErrorKind, Read as _};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::crypto::{
    DigestHasher, DigestProvider, SignatureVerifier, default_digest_provider,
};
use crate::model::{Checksum, PatchFormat, UpdateError, UpdateErrorKind};
use crate::transport::{VerifiedBodyReader, copy_verified_with_digest};
use crate::trust::{
    PatchSigningMeta, SignatureMode, TargetSigningMeta, TrustPolicy,
};

struct TagVerifier {
    expected_sig: &'static str,
    calls: AtomicUsize,
    io_error: bool,
}

impl TagVerifier {
    fn new(expected_sig: &'static str) -> Self {
        Self {
            expected_sig,
            calls: AtomicUsize::new(0),
            io_error: false,
        }
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl SignatureVerifier for TagVerifier {
    fn verify(&self, message: &[u8], signature: &str) -> Result<(), UpdateError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.io_error {
            return Err(UpdateError::io("backend unavailable"));
        }
        if !message.starts_with(b"rune-update-v1\0") {
            return Err(UpdateError::verification("missing signing domain prefix"));
        }
        if signature == self.expected_sig {
            Ok(())
        } else {
            Err(UpdateError::verification("custom signature rejected"))
        }
    }
}

fn toy_fold(len: usize, data: &[u8]) -> Vec<u8> {
    let mut state = vec![0x3cu8; len];
    for (pos, &b) in data.iter().enumerate() {
        let slot = pos % len;
        state[slot] = state[slot]
            .wrapping_mul(31)
            .wrapping_add(b ^ (pos as u8))
            .wrapping_add(0x5a);
    }
    state
}

fn toy_sha256(data: &[u8]) -> [u8; 32] {
    let bytes = toy_fold(32, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    out
}

fn toy_sha512(data: &[u8]) -> [u8; 64] {
    let bytes = toy_fold(64, data);
    let mut out = [0u8; 64];
    out.copy_from_slice(&bytes);
    out
}

struct ToyHasher {
    state: Vec<u8>,
    pos: usize,
    is_512: bool,
    fail_finalize: bool,
    wrong_variant: bool,
}

impl DigestHasher for ToyHasher {
    fn update(&mut self, data: &[u8]) {
        let len = self.state.len();
        for &b in data {
            let slot = self.pos % len;
            self.state[slot] = self.state[slot]
                .wrapping_mul(31)
                .wrapping_add(b ^ (self.pos as u8))
                .wrapping_add(0x5a);
            self.pos = self.pos.wrapping_add(1);
        }
    }

    fn finalize(self: Box<Self>) -> Result<Checksum, UpdateError> {
        if self.fail_finalize {
            return Err(UpdateError::verification("injected finalize failure"));
        }
        let emit_512 = if self.wrong_variant {
            !self.is_512
        } else {
            self.is_512
        };
        if emit_512 {
            let mut out = [0u8; 64];
            let n = self.state.len().min(64);
            out[..n].copy_from_slice(&self.state[..n]);
            Ok(Checksum::Sha512(out))
        } else {
            let mut out = [0u8; 32];
            let n = self.state.len().min(32);
            out[..n].copy_from_slice(&self.state[..n]);
            Ok(Checksum::Sha256(out))
        }
    }
}

struct ToyDigestProvider {
    calls: AtomicUsize,
    fail_init: bool,
    fail_finalize: bool,
    wrong_variant: bool,
}

impl ToyDigestProvider {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            fail_init: false,
            fail_finalize: false,
            wrong_variant: false,
        }
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn make(&self, is_512: bool) -> Result<Box<dyn DigestHasher>, UpdateError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_init {
            return Err(UpdateError::unsupported("digest backend disabled"));
        }
        Ok(Box::new(ToyHasher {
            state: vec![0x3cu8; if is_512 { 64 } else { 32 }],
            pos: 0,
            is_512,
            fail_finalize: self.fail_finalize,
            wrong_variant: self.wrong_variant,
        }))
    }
}

impl DigestProvider for ToyDigestProvider {
    fn sha256(&self) -> Result<Box<dyn DigestHasher>, UpdateError> {
        self.make(false)
    }

    fn sha512(&self) -> Result<Box<dyn DigestHasher>, UpdateError> {
        self.make(true)
    }
}

fn sample_meta(sequence: u64, checksum: Checksum) -> TargetSigningMeta<'static> {
    TargetSigningMeta {
        app: "demo-app",
        artifact: "desktop",
        channel: "stable",
        sequence,
        version: "2.0.0",
        target_key: "linux-x86_64",
        size: 12,
        checksum,
    }
}

#[test]
fn custom_signature_verifier_accepts_rejects_and_preserves_policy() {
    let cs = Checksum::Sha256(toy_sha256(b"hello-world!"));
    let meta = sample_meta(10, cs);
    // Empty `ed25519_public_keys`: custom verifier owns its own keys.
    let policy = TrustPolicy {
        ed25519_public_keys: Vec::new(),
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    };

    let verifier = TagVerifier::new("sig-ok");
    // Leading/trailing whitespace is trimmed before reaching the verifier.
    let next = policy
        .verify_target_with(meta, Some("  sig-ok \n"), None, &verifier)
        .expect("valid custom signature must pass")
        .expect("sequence state");
    assert_eq!(next.last_sequence, 10);
    assert_eq!(verifier.count(), 1);

    // Wrong signature fails closed.
    let err = policy
        .verify_target_with(meta, Some("sig-bad"), Some(&next), &verifier)
        .expect_err("wrong signature must fail");
    assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));
    assert_eq!(verifier.count(), 2);

    // Missing or whitespace-only signature is rejected without calling the verifier.
    assert!(policy.verify_target_with(meta, None, None, &verifier).is_err());
    assert!(
        policy
            .verify_target_with(meta, Some("   \t"), None, &verifier)
            .is_err()
    );
    assert_eq!(verifier.count(), 2);

    // Monotonic sequence rollback and equivocation still fail even when the verifier accepts.
    let downgrade = policy
        .verify_target_with(sample_meta(9, cs), Some("sig-ok"), Some(&next), &verifier)
        .expect_err("downgrade must fail");
    assert!(matches!(
        downgrade.kind(),
        UpdateErrorKind::DowngradeRejected {
            current: 10,
            offered: 9
        }
    ));
    let other_cs = Checksum::Sha256(toy_sha256(b"different-00"));
    let equiv = policy
        .verify_target_with(
            sample_meta(10, other_cs),
            Some("sig-ok"),
            Some(&next),
            &verifier,
        )
        .expect_err("equivocation must fail");
    assert!(matches!(
        equiv.kind(),
        UpdateErrorKind::EquivocationRejected { sequence: 10 }
    ));

    // Any `Err` from the verifier fails closed, including non-verification errors.
    let io_fail = TagVerifier {
        io_error: true,
        ..TagVerifier::new("sig-ok")
    };
    let err = policy
        .verify_target_with(meta, Some("sig-ok"), None, &io_fail)
        .expect_err("backend error must fail closed");
    assert!(matches!(err.kind(), UpdateErrorKind::Io(_)));

    // `WhenPresent` allows absent signatures and rejects bad ones.
    let when_present = TrustPolicy {
        signature_mode: SignatureMode::WhenPresent,
        ..TrustPolicy::default()
    };
    let before = verifier.count();
    assert!(
        when_present
            .verify_target_with(meta, None, None, &verifier)
            .is_ok()
    );
    assert_eq!(verifier.count(), before);
    assert!(
        when_present
            .verify_target_with(meta, Some("sig-bad"), None, &verifier)
            .is_err()
    );

    // `Disabled` skips invoking the verifier entirely.
    let disabled = TrustPolicy {
        signature_mode: SignatureMode::Disabled,
        ..TrustPolicy::default()
    };
    let before = verifier.count();
    assert!(
        disabled
            .verify_target_with(meta, Some("sig-bad"), None, &verifier)
            .is_ok()
    );
    assert_eq!(verifier.count(), before);

    // Patch verification also routes through the custom verifier.
    let from_hex = "11".repeat(32);
    let to_hex = "22".repeat(32);
    let patch_meta = PatchSigningMeta {
        app: "demo-app",
        artifact: "desktop",
        channel: "stable",
        sequence: 11,
        version: "2.0.1",
        target_key: "linux-x86_64",
        patch_format: PatchFormat::RunePatchV1,
        from_sha256: &from_hex,
        target_sha256: &to_hex,
        patch_size: 4,
        patch_checksum: cs,
    };
    assert!(
        policy
            .verify_patch_with(patch_meta, Some("sig-ok"), &verifier)
            .is_ok()
    );
    assert!(
        policy
            .verify_patch_with(patch_meta, Some("sig-bad"), &verifier)
            .is_err()
    );
}

#[test]
fn custom_digest_provider_matches_mismatches_and_fails_closed() {
    let payload = b"streaming-payload-bytes-for-custom-digest";
    let provider = ToyDigestProvider::new();

    // SHA-256 match across small chunked reads.
    let cs256 = Checksum::Sha256(toy_sha256(payload));
    let mut reader =
        VerifiedBodyReader::with_digest(Cursor::new(payload.as_slice()), payload.len() as u64, cs256, &provider);
    let mut out = Vec::new();
    let mut chunk = [0u8; 7];
    loop {
        let n = reader.read(&mut chunk).expect("chunk read");
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n]);
    }
    reader.finish().expect("matching digest must succeed");
    assert_eq!(out, payload);
    assert_eq!(provider.count(), 1);

    // SHA-512 match via `copy_verified_with_digest`.
    let cs512 = Checksum::Sha512(toy_sha512(payload));
    let mut sink = Vec::new();
    let copied = copy_verified_with_digest(
        Cursor::new(payload.as_slice()),
        &mut sink,
        payload.len() as u64,
        cs512,
        &provider,
        |_, _| {},
    )
    .expect("matching sha512 must succeed");
    assert_eq!(copied, payload.len() as u64);
    assert_eq!(provider.count(), 2);

    // Mismatch on 1-bit flip fails closed.
    let mut bad = payload.to_vec();
    bad[5] ^= 0x01;
    let err = copy_verified_with_digest(
        Cursor::new(bad.as_slice()),
        &mut Vec::new(),
        payload.len() as u64,
        cs256,
        &provider,
        |_, _| {},
    )
    .expect_err("mismatch must fail");
    assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));

    // Provider init error fails closed with `Unsupported` (even for an empty payload).
    let init_fail = ToyDigestProvider {
        fail_init: true,
        ..ToyDigestProvider::new()
    };
    let mut empty_reader =
        VerifiedBodyReader::with_digest(Cursor::new(&[][..]), 0, cs256, &init_fail);
    let err = empty_reader
        .read(&mut chunk)
        .expect_err("init failure must fail closed");
    assert_eq!(err.kind(), ErrorKind::Unsupported);
    assert!(!empty_reader.is_verified());

    // Provider finalize error fails closed with `Verification`.
    let fin_fail = ToyDigestProvider {
        fail_finalize: true,
        ..ToyDigestProvider::new()
    };
    let err = copy_verified_with_digest(
        Cursor::new(payload.as_slice()),
        &mut Vec::new(),
        payload.len() as u64,
        cs256,
        &fin_fail,
        |_, _| {},
    )
    .expect_err("finalize failure must fail closed");
    assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));

    // Wrong `Checksum` variant returned from `sha256()` fails closed.
    let wrong_var = ToyDigestProvider {
        wrong_variant: true,
        ..ToyDigestProvider::new()
    };
    let err = copy_verified_with_digest(
        Cursor::new(payload.as_slice()),
        &mut Vec::new(),
        payload.len() as u64,
        cs256,
        &wrong_var,
        |_, _| {},
    )
    .expect_err("wrong checksum variant must fail closed");
    assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));

    // Shared default digest provider handle is constructible on every build/target.
    drop(default_digest_provider());
}

#[cfg(all(
    feature = "sha",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
#[test]
fn default_sha_digest_provider_matches_rune_sha() {
    use crate::crypto::ShaDigestProvider;
    use crate::transport::copy_verified;

    let data = b"default-sha-verification-check";
    let expected_256 = Checksum::Sha256(rune_sha::Sha256::digest(data));
    let expected_512 = Checksum::Sha512(rune_sha::Sha512::digest(data));

    let mut h = ShaDigestProvider.sha256().expect("sha256");
    h.update(&data[..10]);
    h.update(&data[10..]);
    assert_eq!(h.finalize().expect("finalize"), expected_256);

    let mut sink = Vec::new();
    copy_verified(
        Cursor::new(data.as_slice()),
        &mut sink,
        data.len() as u64,
        expected_512,
        |_, _| {},
    )
    .expect("default copy_verified sha512");
    assert_eq!(sink, data);

    let mut flipped = data.to_vec();
    flipped[0] ^= 0x80;
    assert!(
        copy_verified(
            Cursor::new(flipped.as_slice()),
            &mut Vec::new(),
            data.len() as u64,
            expected_256,
            |_, _| {},
        )
        .is_err()
    );
}

#[cfg(all(
    feature = "ed25519-sign",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
#[test]
fn default_ed25519_verifier_preserved() {
    use crate::crypto::Ed25519Verifier;
    use crate::trust::{public_key_from_secret, sign_message};

    let sk = [0x42u8; 32];
    let pk = public_key_from_secret(&sk);
    let msg = b"rune-update-v1\0target\0demo\0";
    let sig = sign_message(&sk, msg);

    let verifier = Ed25519Verifier::new(vec![pk]);
    assert_eq!(verifier.public_keys(), &[pk]);
    assert!(verifier.verify(msg, &sig).is_ok());
    assert!(verifier.verify(b"tampered", &sig).is_err());
    assert!(Ed25519Verifier::default().verify(msg, &sig).is_err());
}

#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
#[test]
fn update_engine_and_apply_host_config_use_injected_providers() {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use crate::apply::ApplyHostConfig;
    use crate::config::UpdaterConfig;
    use crate::engine::UpdateEngine;
    use crate::feed::{CheckCtx, Feed, FeedCandidate, FeedOutcome};
    use crate::model::{
        BuildChannel, DeliveryMode, DeltaPatch, InstallKind, LinuxPkgKind, Payload, PayloadFormat,
        TargetArch, TargetOs, TargetPlatform, UpdateOffer,
    };
    use crate::store::{MemoryUpdateStore, UpdateStore as _};
    use crate::trust::SequenceState;
    use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};

    struct StaticFeed(Mutex<FeedCandidate>);
    impl Feed for StaticFeed {
        fn id(&self) -> &str {
            "static-test"
        }
        fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
            Ok(FeedOutcome::Available(Box::new(
                self.0.lock().unwrap().clone(),
            )))
        }
    }

    struct StaticTransport(Vec<u8>);
    impl Transport for StaticTransport {
        fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: Box::new(Cursor::new(self.0.clone())),
            })
        }
    }

    let body = b"engine-verified-bytes".to_vec();
    let payload = Payload {
        format: PayloadFormat::RawBinary,
        url: "https://updates.example.com/app.bin".to_owned(),
        size: body.len() as u64,
        checksum: Checksum::Sha256(toy_sha256(&body)),
        signature: Some("custom-ok".to_owned()),
        deltas: Vec::new(),
    };
    let cand = FeedCandidate {
        offer: UpdateOffer {
            version: "2.0.0".to_owned(),
            channel: BuildChannel::Stable,
            sequence: Some(5),
            notes: None,
            delivery: DeliveryMode::InAppRestart,
            payload: Some(payload.clone()),
        },
        app: "demo-app".to_owned(),
        artifact: "desktop".to_owned(),
        channel: "stable".to_owned(),
        target_key: "linux-x86_64".to_owned(),
        fallback: None,
        fallback_target_key: None,
        alternate_sha256s: Vec::new(),
        required: false,
        rollout_percent: 100,
    };

    let cfg = UpdaterConfig::new("Demo App", "1.0.0").with_trust(TrustPolicy {
        ed25519_public_keys: Vec::new(),
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    });
    let feed = Arc::new(StaticFeed(Mutex::new(cand.clone())));
    let store = Arc::new(MemoryUpdateStore::default());
    let verifier = Arc::new(TagVerifier::new("custom-ok"));
    let digest = Arc::new(ToyDigestProvider::new());
    let engine = UpdateEngine::new(
        cfg,
        feed.clone(),
        Arc::new(StaticTransport(body.clone())),
        store.clone(),
    )
    .with_signature_verifier(verifier.clone())
    .with_digest_provider(digest.clone());

    let platform = TargetPlatform {
        os: TargetOs::Linux,
        arch: TargetArch::X86_64,
        install: InstallKind::Linux(LinuxPkgKind::AppImage),
    };

    // Valid signature advances persisted sequence state.
    let outcome = engine
        .check_feed(platform, &[])
        .expect("custom verifier accepts");
    assert!(matches!(outcome, FeedOutcome::Available(_)));
    assert_eq!(
        store.load().unwrap().sequence_for_channel("stable", "stable"),
        Some(&SequenceState {
            last_sequence: 5,
            last_digest: payload.checksum.to_tagged_string(),
        })
    );

    // Rejected signature must NOT advance persisted sequence state.
    {
        let mut guard = feed.0.lock().unwrap();
        guard.offer.sequence = Some(6);
        guard.offer.payload.as_mut().unwrap().signature = Some("custom-bad".to_owned());
    }
    assert!(engine.check_feed(platform, &[]).is_err());
    assert_eq!(
        store
            .load()
            .unwrap()
            .sequence_for_channel("stable", "stable")
            .unwrap()
            .last_sequence,
        5
    );

    // Fallback and delta verification use the injected verifier.
    let mut bad_payload = payload.clone();
    bad_payload.signature = Some("custom-bad".to_owned());
    assert!(
        engine
            .verify_fallback_payload(&cand, "linux-x86_64", &payload)
            .is_ok()
    );
    assert!(
        engine
            .verify_fallback_payload(&cand, "linux-x86_64", &bad_payload)
            .is_err()
    );
    let patch = DeltaPatch {
        format: PatchFormat::RunePatchV1,
        url: "https://updates.example.com/app.patch".to_owned(),
        size: 4,
        checksum: payload.checksum,
        from_sha256: "aa".repeat(32),
        to_sha256: "bb".repeat(32),
        from_version: Some("1.0.0".to_owned()),
        signature: Some("custom-ok".to_owned()),
    };
    assert!(engine.verify_delta(&cand, &patch).is_ok());
    let mut bad_patch = patch;
    bad_patch.signature = Some("custom-bad".to_owned());
    assert!(engine.verify_delta(&cand, &bad_patch).is_err());

    // Download uses the injected digest provider and deletes partial files on mismatch.
    static DIR_SEQ: AtomicUsize = AtomicUsize::new(1);
    let dir = std::env::temp_dir().join(format!(
        "rune-upd-crypto-test-{}-{}",
        std::process::id(),
        DIR_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::remove_dir_all(&dir).ok();
    let saved = engine
        .download_verified_payload(&payload, &dir, "ok.bin", |_| {})
        .expect("matching custom digest download");
    assert_eq!(std::fs::read(&saved).unwrap(), body);
    assert_eq!(digest.count(), 1);

    let mut wrong_cs_payload = payload;
    wrong_cs_payload.checksum = Checksum::Sha256(toy_sha256(b"other-bytes"));
    let err = engine
        .download_verified_payload(&wrong_cs_payload, &dir, "bad.bin", |_| {})
        .expect_err("mismatched custom digest download");
    assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));
    assert!(!dir.join("bad.bin").exists());
    std::fs::remove_dir_all(&dir).ok();

    // ApplyHostConfig retains the injected digest provider for supervisor parity.
    let host_cfg =
        ApplyHostConfig::new(|| Option::<PathBuf>::None).with_digest_provider(digest.clone());
    assert!(host_cfg.digest_provider.is_some());
    assert!(engine.signature_verifier().verify(b"rune-update-v1\0probe", "custom-ok").is_ok());
}

#[cfg(all(
    any(feature = "delta", all(any(target_os = "linux", windows), feature = "in-app")),
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
#[test]
fn file_hashing_and_supervisor_configs_use_custom_digest_provider() {
    static FILE_SEQ: AtomicUsize = AtomicUsize::new(1);
    let dir = std::env::temp_dir().join(format!(
        "rune-upd-crypto-file-{}-{}",
        std::process::id(),
        FILE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("app.exe");
    let content = b"supervisor-bundle-binary-bytes";
    std::fs::write(&exe, content).unwrap();
    let want_hex = Checksum::Sha256(toy_sha256(content)).to_hex();

    let provider = ToyDigestProvider::new();

    #[cfg(feature = "delta")]
    {
        let mut scratch = [0u8; 64];
        let (len, hex) =
            crate::delta::format::sha256_file_with_buf_and_digest(&exe, &mut scratch, &provider)
                .expect("delta format hash");
        assert_eq!(len, content.len() as u64);
        assert_eq!(hex, want_hex);
    }

    #[cfg(all(windows, feature = "in-app"))]
    {
        let id = crate::windows::bundle::identify_with(&dir, "app.exe", None, &provider)
            .expect("windows identify_with");
        assert_eq!(id.exe_len, content.len() as u64);
        assert_eq!(id.exe_sha256, want_hex);
        let sup = crate::windows::supervisor::SupervisorConfig {
            digest_provider: Some(std::sync::Arc::new(ToyDigestProvider::new())),
            ..Default::default()
        };
        assert!(sup.digest_provider.is_some());
    }

    #[cfg(all(target_os = "linux", feature = "in-app"))]
    {
        let (len, hex) = crate::linux::delta::sha256_regular_file_with(&exe, &provider)
            .expect("linux sha256_regular_file_with");
        assert_eq!(len, content.len() as u64);
        assert_eq!(hex, want_hex);
    }

    assert!(provider.count() >= 1);
    std::fs::remove_dir_all(&dir).ok();
}
