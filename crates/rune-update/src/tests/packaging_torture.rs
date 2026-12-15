//! Torture and round-trip tests for `rune_update::packaging` (`Info.plist` XML generation,
//! Ed25519 key generation, deterministic `schema: 1` manifest signing, `StaticJsonFeed` +
//! `TrustPolicy` strict verification, key rotation, and dual-magic delta patch signing).

#![forbid(unsafe_code)]

use sha2::{Digest as _, Sha256, Sha512};

use crate::feed::{CheckCtx, FeedCandidate, FeedOutcome, StaticJsonFeed};
use crate::model::{
    BuildChannel, Checksum, InstallKind, LinuxPkgKind, PatchFormat, TargetArch, TargetOs,
    TargetPlatform, UpdateError, UpdateErrorKind,
};
use crate::packaging::manifest::{
    DeltaArtifactInput, ManifestBuildInput, TargetArtifactInput, build_and_sign_manifest,
    generate_keypair, sha256_checksum, sha256_reader,
};
use crate::packaging::plist::{DocumentType, InfoPlist, UrlScheme, escape_xml, render_info_plist};
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use crate::trust::{
    PatchSigningMeta, SequenceState, SignatureMode, TargetSigningMeta, TrustPolicy,
};

struct UnusedTransport;

impl Transport for UnusedTransport {
    fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        Err(TransportError::Network(
            "unexpected network request".to_owned(),
        ))
    }
}

fn sha256_of(bytes: &[u8]) -> Checksum {
    let mut h = Sha256::new();
    h.update(bytes);
    Checksum::Sha256(h.finalize().into())
}

fn sha512_of(bytes: &[u8]) -> Checksum {
    let mut h = Sha512::new();
    h.update(bytes);
    Checksum::Sha512(h.finalize().into())
}

fn platform(os: TargetOs, arch: TargetArch) -> TargetPlatform {
    let install = match os {
        TargetOs::Macos => InstallKind::MacosApp,
        TargetOs::Windows => InstallKind::WindowsBundle,
        TargetOs::Linux => InstallKind::Linux(LinuxPkgKind::AppImage),
    };
    TargetPlatform { os, arch, install }
}

fn verify_cand(
    trust: &TrustPolicy,
    cand: &FeedCandidate,
    prev: Option<&SequenceState>,
) -> Result<Option<SequenceState>, UpdateError> {
    let payload = cand.offer.payload.as_ref().expect("target payload");
    trust.verify_target(
        TargetSigningMeta {
            app: &cand.app,
            artifact: &cand.artifact,
            channel: &cand.channel,
            sequence: cand.offer.sequence.unwrap_or(0),
            version: &cand.offer.version,
            target_key: &cand.target_key,
            size: payload.size,
            checksum: payload.checksum,
        },
        payload.signature.as_deref(),
        prev,
    )
}

#[test]
fn plist_escapes_xml_special_chars_and_validates_syntax_and_reserved_keys() {
    assert_eq!(
        escape_xml(r#"A & B <tag attr="1" '2'>"#),
        "A &amp; B &lt;tag attr=&quot;1&quot; &apos;2&apos;&gt;"
    );

    let mut doc = DocumentType::new("Rune & Notes <Doc>", "Editor");
    doc.extensions = vec!["rn".to_owned(), "md".to_owned()];
    doc.content_types = vec!["public.plain-text".to_owned()];
    doc.icon_file = Some("doc-icon.icns".to_owned());

    let mut plist = InfoPlist::new("Rune & Co <Studio>", "dev.rune.studio", "rune-studio", "42")
        .with_short_version("1.2.3")
        .with_display_name("Rune \"Studio\" 'Pro'")
        .with_icon_file("AppIcon.icns")
        .with_lsui_element(true)
        .with_url_scheme(UrlScheme::new(
            "dev.rune.studio.url",
            vec!["rune-studio+v1.0".to_owned()],
        ))
        .with_document_type(doc)
        .with_usage_description("NSMicrophoneUsageDescription", "Voice notes & dictation")
        .with_usage_description("NSCameraUsageDescription", "Capture <media> snapshots");
    plist.minimum_system_version = Some("13.0".to_owned());
    plist.category = Some("public.app-category.developer-tools".to_owned());
    plist.copyright = Some("Copyright © 2026 Anomaly & Contributors".to_owned());

    let xml = render_info_plist(&plist).expect("valid plist renders");
    assert_eq!(xml, plist.render().expect("second render"));
    assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist "));
    assert!(
        xml.contains("<key>CFBundleName</key>\n\t<string>Rune &amp; Co &lt;Studio&gt;</string>")
    );
    assert!(xml.contains("<key>CFBundleIdentifier</key>\n\t<string>dev.rune.studio</string>"));
    assert!(xml.contains("<key>LSUIElement</key>\n\t<true/>"));
    assert!(xml.contains("<string>rune-studio+v1.0</string>"));
    assert!(
        xml.find("NSCameraUsageDescription").unwrap()
            < xml.find("NSMicrophoneUsageDescription").unwrap()
    );

    let base = || InfoPlist::new("App", "dev.rune.app", "app", "1.0.0");
    for id in ["", ".dev", "dev.", "a..b", "dev_id", "dev id"] {
        assert!(InfoPlist::new("App", id, "app", "1.0.0").render().is_err());
    }
    for s in ["", "1bad", "bad_s", "bad s", "bad:s"] {
        let u = UrlScheme::new("dev.rune.url", vec![s.to_owned()]);
        assert!(base().with_url_scheme(u).render().is_err());
    }
    let dup = UrlScheme::new("dev.rune.url", vec!["app".to_owned(), "APP".to_owned()]);
    assert!(base().with_url_scheme(dup).render().is_err());

    let mut res = base();
    res.extra_strings
        .insert("CFBundleIdentifier".into(), "x".into());
    assert!(res.render().is_err());
    assert!(
        base()
            .with_usage_description("LSUIElement", "1")
            .render()
            .is_err()
    );

    let mut collide = base().with_usage_description("NSCameraUsageDescription", "a");
    collide
        .extra_strings
        .insert("NSCameraUsageDescription".into(), "b".into());
    assert!(collide.render().is_err());

    for bad in ["bad\x00name", "bad\u{fffe}name", "bad\u{ffff}name"] {
        assert!(
            InfoPlist::new(bad, "dev.rune.app", "app", "1.0.0")
                .render()
                .is_err()
        );
    }
}

#[test]
fn manifest_ed25519_keygen_sign_and_static_json_feed_strict_roundtrip() {
    let kp = generate_keypair().expect("OS CSPRNG keygen");
    let kp2 = generate_keypair().expect("second OS CSPRNG keygen");
    assert_ne!(kp.secret_key(), &[0u8; 32]);
    assert_ne!(kp.public_key, kp2.public_key);
    assert!(!format!("{kp:?}").contains(kp.secret_key_base64().as_str()));
    assert_eq!(sha256_checksum(b"abc"), sha256_of(b"abc"));

    let prev_sha = sha256_of(b"previous-release-1.0.0").to_hex();
    let prev_sha_oc = sha256_of(b"previous-release-0.9.0").to_hex();
    let input = ManifestBuildInput {
        app: "rune-demo".to_owned(),
        artifact: "desktop".to_owned(),
        channel: "stable".to_owned(),
        sequence: 7,
        version: "2.0.0".to_owned(),
        rollout_percent: 100,
        required: false,
        notes: Some("Packaging roundtrip release".to_owned()),
        targets: vec![
            TargetArtifactInput {
                target_key: "windows-x86_64".to_owned(),
                url: "rune-demo-2.0.0-windows-x86_64.tar.zst".to_owned(),
                size: 2048,
                checksum: sha256_of(b"windows-release-2.0.0-tar-zst"),
                patches: Vec::new(),
            },
            TargetArtifactInput {
                target_key: "darwin-aarch64".to_owned(),
                url: "rune-demo-2.0.0-darwin-aarch64.tar.zst".to_owned(),
                size: 4096,
                checksum: sha256_of(b"macos-release-2.0.0-tar-zst"),
                patches: vec![
                    DeltaArtifactInput {
                        format: PatchFormat::OcPatchV1,
                        url: "deltas/0.9.0-to-2.0.0.ocpatch".to_owned(),
                        size: 512,
                        checksum: sha256_of(b"ocpatch-v1-bytes"),
                        from_sha256: prev_sha_oc,
                        to_sha256: None,
                    },
                    DeltaArtifactInput {
                        format: PatchFormat::RunePatchV1,
                        url: "deltas/1.0.0-to-2.0.0.rnpatch".to_owned(),
                        size: 256,
                        checksum: sha256_of(b"rnpatch-v1-bytes"),
                        from_sha256: prev_sha.clone(),
                        to_sha256: None,
                    },
                ],
            },
        ],
    };

    let json1 = build_and_sign_manifest(&input, Some(kp.secret_key())).expect("sign manifest");
    let json2 = build_and_sign_manifest(&input, Some(kp.secret_key())).expect("deterministic sign");
    assert_eq!(json1, json2);
    assert!(json1.find("\"darwin-aarch64\"").unwrap() < json1.find("\"windows-x86_64\"").unwrap());

    let feed = StaticJsonFeed::new("https://releases.example.test/latest.json")
        .with_expected_identity("rune-demo", "desktop", "stable");
    let transport = UnusedTransport;
    let ctx = CheckCtx {
        transport: &transport,
        platform: platform(TargetOs::Macos, TargetArch::Aarch64),
        current_version: "1.0.0",
        installed_sha256: Some(&prev_sha),
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 0,
        preferred_targets: &[],
        cache: None,
    };

    let FeedOutcome::Available(cand) = feed.parse_body(&json1, &ctx, false).expect("parse v1")
    else {
        panic!("expected Available candidate");
    };
    let payload = cand.offer.payload.as_ref().expect("target payload");
    assert_eq!(cand.offer.version, "2.0.0");
    assert_eq!(payload.deltas.len(), 2);

    let trust = TrustPolicy {
        ed25519_public_keys: vec![kp.public_key],
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    };
    let seq_state = verify_cand(&trust, &cand, None).unwrap().unwrap();
    assert_eq!(seq_state.last_sequence, 7);

    for delta in &payload.deltas {
        trust
            .verify_patch(
                PatchSigningMeta {
                    app: &cand.app,
                    artifact: &cand.artifact,
                    channel: &cand.channel,
                    sequence: cand.offer.sequence.unwrap(),
                    version: &cand.offer.version,
                    target_key: &cand.target_key,
                    patch_format: delta.format,
                    from_sha256: &delta.from_sha256,
                    target_sha256: &delta.to_sha256,
                    patch_size: delta.size,
                    patch_checksum: delta.checksum,
                },
                delta.signature.as_deref(),
            )
            .expect("strict Ed25519 delta verification");
    }

    let tampered = json1.replace("\"size\": 4096", "\"size\": 4097");
    let FeedOutcome::Available(bad) = feed.parse_body(&tampered, &ctx, false).unwrap() else {
        panic!("expected tampered candidate");
    };
    let err = verify_cand(&trust, &bad, None).expect_err("tampered size must fail");
    assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));
}

#[test]
fn manifest_key_rotation_sha512_delta_rejection_and_validation_errors() {
    let old_kp = generate_keypair().unwrap();
    let new_kp = generate_keypair().unwrap();
    let v1 = ManifestBuildInput {
        app: "rune-demo".to_owned(),
        artifact: "desktop".to_owned(),
        channel: "stable".to_owned(),
        sequence: 10,
        version: "1.1.0".to_owned(),
        rollout_percent: 100,
        required: true,
        notes: None,
        targets: vec![TargetArtifactInput {
            target_key: "linux-x86_64".to_owned(),
            url: "app-1.1.0.AppImage".to_owned(),
            size: 1024,
            checksum: sha256_of(b"v1-appimage"),
            patches: Vec::new(),
        }],
    };
    let v2 = ManifestBuildInput {
        sequence: 11,
        version: "1.2.0".to_owned(),
        targets: vec![TargetArtifactInput {
            target_key: "linux-x86_64".to_owned(),
            url: "app-1.2.0.AppImage".to_owned(),
            size: 1088,
            checksum: sha256_of(b"v2-appimage"),
            patches: Vec::new(),
        }],
        ..v1.clone()
    };

    let m1 = build_and_sign_manifest(&v1, Some(old_kp.secret_key())).unwrap();
    let m2 = build_and_sign_manifest(&v2, Some(new_kp.secret_key())).unwrap();

    let feed = StaticJsonFeed::new("https://releases.example.test/latest.json");
    let transport = UnusedTransport;
    let ctx = CheckCtx {
        transport: &transport,
        platform: platform(TargetOs::Linux, TargetArch::X86_64),
        current_version: "1.0.0",
        installed_sha256: None,
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 0,
        preferred_targets: &[],
        cache: None,
    };
    let FeedOutcome::Available(c1) = feed.parse_body(&m1, &ctx, false).unwrap() else {
        panic!("expected v1");
    };
    let FeedOutcome::Available(c2) = feed.parse_body(&m2, &ctx, false).unwrap() else {
        panic!("expected v2");
    };

    let dual = TrustPolicy {
        ed25519_public_keys: vec![old_kp.public_key, new_kp.public_key],
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    };
    let s1 = verify_cand(&dual, &c1, None).unwrap().unwrap();
    let s2 = verify_cand(&dual, &c2, Some(&s1)).unwrap().unwrap();
    assert_eq!(s2.last_sequence, 11);

    let rollback = verify_cand(&dual, &c1, Some(&s2)).expect_err("downgrade must fail");
    assert!(matches!(
        rollback.kind(),
        UpdateErrorKind::DowngradeRejected { .. }
    ));

    let rotated = TrustPolicy {
        ed25519_public_keys: vec![new_kp.public_key],
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    };
    assert!(verify_cand(&rotated, &c1, None).is_err());
    assert!(verify_cand(&rotated, &c2, None).is_ok());

    // SHA-512 target with delta patches must be rejected even when to_sha256 is supplied.
    let mut sha512_delta = v1.clone();
    sha512_delta.targets[0].checksum = sha512_of(b"v1-sha512");
    sha512_delta.targets[0].patches.push(DeltaArtifactInput {
        format: PatchFormat::RunePatchV1,
        url: "delta.rnpatch".to_owned(),
        size: 128,
        checksum: sha256_of(b"delta-bytes"),
        from_sha256: sha256_of(b"from").to_hex(),
        to_sha256: Some(sha256_of(b"to").to_hex()),
    });
    assert!(build_and_sign_manifest(&sha512_delta, Some(new_kp.secret_key())).is_err());

    // Validation errors: rollout > 100, duplicate target, self-patch edge.
    let mut bad_rollout = v1.clone();
    bad_rollout.rollout_percent = 101;
    assert!(build_and_sign_manifest(&bad_rollout, None).is_err());

    let mut dup_target = v1.clone();
    dup_target.targets.push(v1.targets[0].clone());
    assert!(build_and_sign_manifest(&dup_target, None).is_err());

    let mut self_patch = v1;
    let target_hex = self_patch.targets[0].checksum.to_hex();
    self_patch.targets[0].patches.push(DeltaArtifactInput {
        format: PatchFormat::RunePatchV1,
        url: "self.rnpatch".to_owned(),
        size: 64,
        checksum: sha256_of(b"patch"),
        from_sha256: target_hex,
        to_sha256: None,
    });
    assert!(build_and_sign_manifest(&self_patch, None).is_err());
}

#[test]
fn sha256_reader_streams_multi_chunk_retries_interrupted_and_propagates_io_errors() {
    struct FlakyReader<'a> {
        data: &'a [u8],
        pos: usize,
        calls: usize,
        fail_at: Option<usize>,
    }

    impl std::io::Read for FlakyReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.calls += 1;
            if self.fail_at == Some(self.calls) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "simulated read error",
                ));
            }
            if self.calls % 3 == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "EINTR",
                ));
            }
            let remaining = self.data.len() - self.pos;
            if remaining == 0 {
                return Ok(0);
            }
            let take = remaining.min(buf.len()).min(7_777);
            buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
            self.pos += take;
            Ok(take)
        }
    }

    let mut empty = std::io::Cursor::new(b"".as_slice());
    let (empty_len, empty_sum) = sha256_reader(&mut empty).expect("hash empty stream");
    assert_eq!(empty_len, 0);
    assert_eq!(empty_sum, sha256_checksum(&[]));

    let payload: Vec<u8> = (0..140_000usize)
        .map(|i| ((i * 73 + 11) % 256) as u8)
        .collect();
    let mut reader = FlakyReader {
        data: &payload,
        pos: 0,
        calls: 0,
        fail_at: None,
    };
    let (len, sum) = sha256_reader(&mut reader).expect("stream multi-chunk hash");
    assert_eq!(len, payload.len() as u64);
    assert_eq!(sum, sha256_checksum(&payload));

    let mut failing = FlakyReader {
        data: &payload,
        pos: 0,
        calls: 0,
        fail_at: Some(2),
    };
    let err = sha256_reader(&mut failing).expect_err("I/O error must propagate");
    assert!(matches!(err.kind(), UpdateErrorKind::Io(_)));
}
