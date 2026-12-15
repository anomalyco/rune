use super::*;

use rune_update::feed::{CheckCtx, FeedOutcome, StaticJsonFeed};
use rune_update::model::{
    BuildChannel, InstallKind, LinuxPkgKind, TargetArch, TargetOs, TargetPlatform, UpdateErrorKind,
};
use rune_update::packaging::manifest::{Ed25519Keypair, sha256_checksum};
use rune_update::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use rune_update::trust::{PatchSigningMeta, SignatureMode, TargetSigningMeta, TrustPolicy};

struct UnusedTransport;

impl Transport for UnusedTransport {
    fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        Err(TransportError::Network(
            "unexpected network request".to_owned(),
        ))
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-update-sign-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_owned()).collect()
}

fn no_env(_: &str) -> Option<OsString> {
    None
}

fn parse_kv_line<'a>(stdout: &'a str, key: &str) -> &'a str {
    let prefix = format!("{key}: ");
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("missing '{key}: ' in stdout:\n{stdout}"))
}

fn decode_pubkey_b64(b64: &str) -> [u8; 32] {
    let bytes = STANDARD.decode(b64.trim()).expect("valid pubkey base64");
    bytes.try_into().expect("32-byte pubkey")
}

fn platform(os: TargetOs, arch: TargetArch) -> TargetPlatform {
    let install = match os {
        TargetOs::Macos => InstallKind::MacosApp,
        TargetOs::Windows => InstallKind::WindowsBundle,
        TargetOs::Linux => InstallKind::Linux(LinuxPkgKind::AppImage),
    };
    TargetPlatform { os, arch, install }
}

#[test]
fn keygen_writes_restricted_seed_refuses_overwrite_and_supports_force() {
    let dir = TempDir::new("keygen");
    let seed_path = dir.path().join("keys").join("release.seed");

    let mut buf = Vec::new();
    run_cli(
        &s(&["keygen", "--out", seed_path.to_str().unwrap()]),
        &no_env,
        &mut buf,
    )
    .expect("keygen --out");
    let stdout = String::from_utf8(buf).unwrap();
    assert!(!stdout.contains("secret_key_base64:"));
    let pub_hex = parse_kv_line(&stdout, "public_key_hex");
    let pub_b64 = parse_kv_line(&stdout, "public_key_base64");
    let seed_contents = std::fs::read_to_string(&seed_path).expect("read seed file");
    assert!(!stdout.contains(seed_contents.trim()));

    let decoded_seed = decode_secret_seed_base64(&seed_contents, "test").unwrap();
    let kp = Ed25519Keypair::from_secret(decoded_seed);
    assert_eq!(kp.public_key_hex(), pub_hex);
    assert_eq!(kp.public_key_base64(), pub_b64);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&seed_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Without --force, existing seed file must not be overwritten.
    let mut buf2 = Vec::new();
    let err = run_cli(
        &s(&["keygen", "--out", seed_path.to_str().unwrap()]),
        &no_env,
        &mut buf2,
    )
    .expect_err("must refuse overwriting existing seed without --force");
    assert!(matches!(err, CliError::Runtime(_)));
    assert_eq!(std::fs::read_to_string(&seed_path).unwrap(), seed_contents);

    // With --force, atomic replacement writes a fresh seed.
    let mut buf3 = Vec::new();
    run_cli(
        &s(&["keygen", "--out", seed_path.to_str().unwrap(), "--force"]),
        &no_env,
        &mut buf3,
    )
    .expect("keygen --force");
    let new_seed = std::fs::read_to_string(&seed_path).unwrap();
    assert_ne!(new_seed, seed_contents);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&seed_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Without --out, secret + public key hex/base64 are printed.
    let mut buf4 = Vec::new();
    run_cli(&s(&["keygen"]), &no_env, &mut buf4).expect("keygen stdout");
    let out4 = String::from_utf8(buf4).unwrap();
    let sec4 = parse_kv_line(&out4, "secret_key_base64");
    let kp4 = Ed25519Keypair::from_secret(decode_secret_seed_base64(sec4, "stdout").unwrap());
    assert_eq!(kp4.public_key_hex(), parse_kv_line(&out4, "public_key_hex"));
    assert_eq!(
        kp4.public_key_base64(),
        parse_kv_line(&out4, "public_key_base64")
    );
}

#[test]
fn keygen_manifest_static_json_feed_strict_roundtrip_with_patches_and_notes_file() {
    let dir = TempDir::new("roundtrip");
    let seed_path = dir.path().join("signing.seed");
    let mut key_out = Vec::new();
    run_cli(
        &s(&["keygen", "--out", seed_path.to_str().unwrap()]),
        &no_env,
        &mut key_out,
    )
    .expect("keygen");
    let key_stdout = String::from_utf8(key_out).unwrap();
    let pubkey = decode_pubkey_b64(parse_kv_line(&key_stdout, "public_key_base64"));

    // Multi-chunk (> 128 KiB) macOS artifact exercises 64 KiB streaming in sha256_reader.
    let mac_bytes: Vec<u8> = (0..150_000usize).map(|i| ((i * 31) % 251) as u8).collect();
    let win_bytes = b"windows-release-archive-2.1.0-payload-bytes".to_vec();
    let rn_patch_bytes = b"RNPATCH1-delta-payload-bytes-for-1.0.0".to_vec();
    let oc_patch_bytes = b"OCPTCH01-delta-payload-bytes-for-0.9.0".to_vec();

    let mac_path = dir.path().join("rune-demo-2.1.0-darwin-aarch64.tar.zst");
    let win_path = dir.path().join("rune-demo-2.1.0-windows-x86_64.tar.zst");
    let rn_patch_path = dir.path().join("1.0.0-to-2.1.0.rnpatch");
    let oc_patch_path = dir.path().join("0.9.0-to-2.1.0.ocpatch");
    let notes_path = dir.path().join("RELEASE_NOTES.md");
    let manifest_path = dir.path().join("out").join("latest.json");

    std::fs::write(&mac_path, &mac_bytes).unwrap();
    std::fs::write(&win_path, &win_bytes).unwrap();
    std::fs::write(&rn_patch_path, &rn_patch_bytes).unwrap();
    std::fs::write(&oc_patch_path, &oc_patch_bytes).unwrap();
    std::fs::write(&notes_path, "## 2.1.0\n- Signed manifest CLI").unwrap();

    let from_rn = sha256_checksum(b"installed-1.0.0-bundle").to_hex();
    let from_oc = sha256_checksum(b"installed-0.9.0-bundle").to_hex();

    let mac_target_arg = format!(
        "darwin-aarch64={}@releases/mac-2.1.0.tar.zst",
        mac_path.display()
    );
    let win_target_arg = format!("windows-x86_64={}", win_path.display());
    let rn_patch_arg = format!(
        "darwin-aarch64:rnpatch-v1:{from_rn}={}@deltas/1.0.0-to-2.1.0.rnpatch",
        rn_patch_path.display()
    );
    let oc_patch_arg = format!(
        "darwin-aarch64:ocpatch-v1:{from_oc}={}",
        oc_patch_path.display()
    );

    let mut stdout = Vec::new();
    run_cli(
        &s(&[
            "manifest",
            "--app",
            "rune-demo",
            "--artifact",
            "desktop",
            "--channel",
            "stable",
            "--version",
            "2.1.0",
            "--sequence",
            "42",
            "--rollout",
            "25",
            "--required",
            "--notes-file",
            notes_path.to_str().unwrap(),
            "--patch",
            &rn_patch_arg,
            "--target",
            &mac_target_arg,
            "--target",
            &win_target_arg,
            "--patch",
            &oc_patch_arg,
            "--key-file",
            seed_path.to_str().unwrap(),
            "-o",
            manifest_path.to_str().unwrap(),
        ]),
        &no_env,
        &mut stdout,
    )
    .expect("manifest build and sign");
    assert!(stdout.is_empty());

    let json = std::fs::read_to_string(&manifest_path).expect("read latest.json");
    let feed = StaticJsonFeed::new("https://releases.example.test/latest.json")
        .with_expected_identity("rune-demo", "desktop", "stable")
        .with_require_rollout_percent(true);
    let transport = UnusedTransport;
    let trust = TrustPolicy {
        ed25519_public_keys: vec![pubkey],
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    };

    // Bucket 99 still receives the update because --required was set.
    let mac_ctx = CheckCtx {
        transport: &transport,
        platform: platform(TargetOs::Macos, TargetArch::Aarch64),
        current_version: "1.0.0",
        installed_sha256: Some(&from_rn),
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 99,
        preferred_targets: &[],
        cache: None,
    };
    let FeedOutcome::Available(cand) = feed.parse_body(&json, &mac_ctx, false).unwrap() else {
        panic!("expected Available macOS candidate");
    };
    assert_eq!(cand.offer.version, "2.1.0");
    assert_eq!(cand.offer.sequence, Some(42));
    assert_eq!(cand.rollout_percent, 25);
    assert!(cand.required);
    assert_eq!(
        cand.offer.notes.as_deref(),
        Some("## 2.1.0\n- Signed manifest CLI")
    );

    let payload = cand.offer.payload.as_ref().unwrap();
    assert_eq!(
        payload.url,
        "https://releases.example.test/releases/mac-2.1.0.tar.zst"
    );
    assert_eq!(payload.size, mac_bytes.len() as u64);
    assert_eq!(payload.checksum, sha256_checksum(&mac_bytes));
    assert_eq!(payload.deltas.len(), 2);

    let seq_state = trust
        .verify_target(
            TargetSigningMeta {
                app: &cand.app,
                artifact: &cand.artifact,
                channel: &cand.channel,
                sequence: cand.offer.sequence.unwrap(),
                version: &cand.offer.version,
                target_key: &cand.target_key,
                size: payload.size,
                checksum: payload.checksum,
            },
            payload.signature.as_deref(),
            None,
        )
        .expect("macOS target Ed25519 signature must verify")
        .unwrap();
    assert_eq!(seq_state.last_sequence, 42);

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
            .expect("delta patch Ed25519 signature must verify");
    }
    assert!(payload.deltas.iter().any(|d| {
        d.format == PatchFormat::RunePatchV1
            && d.url == "https://releases.example.test/deltas/1.0.0-to-2.1.0.rnpatch"
            && d.checksum == sha256_checksum(&rn_patch_bytes)
    }));
    assert!(payload.deltas.iter().any(|d| {
        d.format == PatchFormat::OcPatchV1
            && d.url == "https://releases.example.test/0.9.0-to-2.1.0.ocpatch"
            && d.checksum == sha256_checksum(&oc_patch_bytes)
    }));

    // Windows target exercises default filename URL and verifies cleanly too.
    let win_ctx = CheckCtx {
        transport: &transport,
        platform: platform(TargetOs::Windows, TargetArch::X86_64),
        current_version: "1.0.0",
        installed_sha256: None,
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 99,
        preferred_targets: &[],
        cache: None,
    };
    let FeedOutcome::Available(win_cand) = feed.parse_body(&json, &win_ctx, false).unwrap() else {
        panic!("expected Available Windows candidate");
    };
    let win_pl = win_cand.offer.payload.as_ref().unwrap();
    assert_eq!(
        win_pl.url,
        "https://releases.example.test/rune-demo-2.1.0-windows-x86_64.tar.zst"
    );
    assert_eq!(win_pl.checksum, sha256_checksum(&win_bytes));
    trust
        .verify_target(
            TargetSigningMeta {
                app: &win_cand.app,
                artifact: &win_cand.artifact,
                channel: &win_cand.channel,
                sequence: win_cand.offer.sequence.unwrap(),
                version: &win_cand.offer.version,
                target_key: &win_cand.target_key,
                size: win_pl.size,
                checksum: win_pl.checksum,
            },
            win_pl.signature.as_deref(),
            None,
        )
        .expect("Windows target signature must verify");

    // Tampering with a signed size must fail verification.
    let tampered = json.replace(
        &format!("\"size\": {}", mac_bytes.len()),
        &format!("\"size\": {}", mac_bytes.len() + 1),
    );
    let FeedOutcome::Available(bad) = feed.parse_body(&tampered, &mac_ctx, false).unwrap() else {
        panic!("expected tampered candidate");
    };
    let bad_pl = bad.offer.payload.as_ref().unwrap();
    let err = trust
        .verify_target(
            TargetSigningMeta {
                app: &bad.app,
                artifact: &bad.artifact,
                channel: &bad.channel,
                sequence: bad.offer.sequence.unwrap(),
                version: &bad.offer.version,
                target_key: &bad.target_key,
                size: bad_pl.size,
                checksum: bad_pl.checksum,
            },
            bad_pl.signature.as_deref(),
            None,
        )
        .expect_err("tampered size must fail signature verification");
    assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));
}

#[test]
fn manifest_key_env_stdout_and_rollout_deferral() {
    let dir = TempDir::new("env");
    let mut key_out = Vec::new();
    run_cli(&s(&["keygen"]), &no_env, &mut key_out).unwrap();
    let key_stdout = String::from_utf8(key_out).unwrap();
    let secret_b64 = parse_kv_line(&key_stdout, "secret_key_base64").to_owned();
    let pubkey = decode_pubkey_b64(parse_kv_line(&key_stdout, "public_key_base64"));

    let bin_path = dir.path().join("rune-demo-1.5.0-linux-x86_64.AppImage");
    std::fs::write(&bin_path, b"linux-appimage-payload").unwrap();

    let env_lookup = |var: &str| {
        if var == "RUNE_SIGN_KEY" {
            Some(OsString::from(secret_b64.as_str()))
        } else {
            None
        }
    };
    let target_arg = format!("linux-x86_64={}", bin_path.display());
    let mut out = Vec::new();
    run_cli(
        &s(&[
            "manifest",
            "--app=rune-demo",
            "--artifact=desktop",
            "--channel=beta",
            "--version=1.5.0",
            "--sequence=9",
            "--rollout=20",
            "--notes=--literal-leading-dashes",
            &format!("--target={target_arg}"),
            "--key-env=RUNE_SIGN_KEY",
        ]),
        &env_lookup,
        &mut out,
    )
    .expect("manifest via --key-env to stdout");
    let json = String::from_utf8(out).unwrap();

    let feed = StaticJsonFeed::new("https://releases.example.test/beta/latest.json")
        .with_expected_identity("rune-demo", "desktop", "beta");
    let transport = UnusedTransport;
    let deferred_ctx = CheckCtx {
        transport: &transport,
        platform: platform(TargetOs::Linux, TargetArch::X86_64),
        current_version: "1.4.0",
        installed_sha256: None,
        build_channel: BuildChannel::Beta,
        feed_channel: "beta",
        rollout_bucket: 50,
        preferred_targets: &[],
        cache: None,
    };
    assert_eq!(
        feed.parse_body(&json, &deferred_ctx, false).unwrap(),
        FeedOutcome::RolloutDeferred {
            version: "1.5.0".to_owned()
        }
    );

    let eligible_ctx = CheckCtx {
        rollout_bucket: 10,
        ..deferred_ctx
    };
    let FeedOutcome::Available(cand) = feed.parse_body(&json, &eligible_ctx, false).unwrap() else {
        panic!("expected Available candidate inside rollout bucket");
    };
    assert_eq!(
        cand.offer.notes.as_deref(),
        Some("--literal-leading-dashes")
    );
    assert!(!cand.required);
    assert_eq!(cand.rollout_percent, 20);
    let pl = cand.offer.payload.as_ref().unwrap();
    let trust = TrustPolicy {
        ed25519_public_keys: vec![pubkey],
        signature_mode: SignatureMode::Required,
        ..TrustPolicy::default()
    };
    trust
        .verify_target(
            TargetSigningMeta {
                app: &cand.app,
                artifact: &cand.artifact,
                channel: &cand.channel,
                sequence: cand.offer.sequence.unwrap(),
                version: &cand.offer.version,
                target_key: &cand.target_key,
                size: pl.size,
                checksum: pl.checksum,
            },
            pl.signature.as_deref(),
            None,
        )
        .expect("env-signed manifest verifies");
}

#[test]
fn urls_containing_at_sign_parse_cleanly_for_targets_and_patches() {
    let dir = TempDir::new("at-urls");
    let scoped = dir.path().join("pkg@2");
    std::fs::create_dir_all(&scoped).unwrap();

    let target_file = scoped.join("app.tar.zst");
    let patch_file = scoped.join("delta.rnpatch");
    let seed_path = dir.path().join("signing.seed");
    std::fs::write(&target_file, b"full-target-artifact-payload-bytes-123456").unwrap();
    std::fs::write(&patch_file, b"delta-patch-bytes").unwrap();

    let mut key_out = Vec::new();
    run_cli(
        &s(&["keygen", "--out", seed_path.to_str().unwrap()]),
        &no_env,
        &mut key_out,
    )
    .unwrap();
    let pubkey = decode_pubkey_b64(parse_kv_line(
        &String::from_utf8(key_out).unwrap(),
        "public_key_base64",
    ));

    let from_sha = sha256_checksum(b"prev-build").to_hex();

    // Direct parser checks for scheme URLs with `@` in authority or path and relative `@` paths.
    let t_userinfo = parse_target_spec(&format!(
        "linux-x86_64={}@https://user@cdn.example.com/@v1/app.tar.zst",
        target_file.display()
    ))
    .expect("target with @ in scheme URL");
    assert_eq!(t_userinfo.file, target_file);
    assert_eq!(
        t_userinfo.url,
        "https://user@cdn.example.com/@v1/app.tar.zst"
    );

    let p_userinfo = parse_patch_spec(&format!(
        "linux-x86_64:rnpatch-v1:{from_sha}={}@https://user@cdn.example.com/@v1/delta.rnpatch",
        patch_file.display()
    ))
    .expect("patch with @ in scheme URL");
    assert_eq!(p_userinfo.file, patch_file);
    assert_eq!(
        p_userinfo.url,
        "https://user@cdn.example.com/@v1/delta.rnpatch"
    );

    let t_rel_at = parse_target_spec(&format!(
        "linux-x86_64={}@releases/@v1/app.tar.zst",
        target_file.display()
    ))
    .expect("target with @ in both file path and relative URL");
    assert_eq!(t_rel_at.file, target_file);
    assert_eq!(t_rel_at.url, "releases/@v1/app.tar.zst");

    let t_no_url = parse_target_spec(&format!("linux-x86_64={}", target_file.display()))
        .expect("target with @ only in directory name");
    assert_eq!(t_no_url.file, target_file);
    assert_eq!(t_no_url.url, "app.tar.zst");

    // End-to-end CLI round-trip with `@v1` path segments in both target and patch HTTPS URLs.
    let target_url = "https://cdn.example.com/@v1/app.tar.zst";
    let patch_url = "https://cdn.example.com/@v1/delta.rnpatch";
    let mut out = Vec::new();
    run_cli(
        &s(&[
            "manifest",
            "--app",
            "rune-demo",
            "--artifact",
            "desktop",
            "--channel",
            "stable",
            "--version",
            "3.0.0",
            "--sequence",
            "50",
            "--target",
            &format!("linux-x86_64={}@{target_url}", target_file.display()),
            "--patch",
            &format!(
                "linux-x86_64:rnpatch-v1:{from_sha}={}@{patch_url}",
                patch_file.display()
            ),
            "--key-file",
            seed_path.to_str().unwrap(),
        ]),
        &no_env,
        &mut out,
    )
    .expect("manifest with @ in HTTPS URLs");
    let json = String::from_utf8(out).unwrap();

    let feed = StaticJsonFeed::new("https://releases.example.test/latest.json");
    let transport = UnusedTransport;
    let ctx = CheckCtx {
        transport: &transport,
        platform: platform(TargetOs::Linux, TargetArch::X86_64),
        current_version: "2.0.0",
        installed_sha256: Some(&from_sha),
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 0,
        preferred_targets: &[],
        cache: None,
    };
    let FeedOutcome::Available(cand) = feed.parse_body(&json, &ctx, false).unwrap() else {
        panic!("expected Available candidate");
    };
    let pl = cand.offer.payload.as_ref().unwrap();
    assert_eq!(pl.url, target_url);
    assert_eq!(pl.deltas.len(), 1);
    assert_eq!(pl.deltas[0].url, patch_url);

    let trust = TrustPolicy {
        ed25519_public_keys: vec![pubkey],
        signature_mode: SignatureMode::Required,
        ..TrustPolicy::default()
    };
    trust
        .verify_target(
            TargetSigningMeta {
                app: &cand.app,
                artifact: &cand.artifact,
                channel: &cand.channel,
                sequence: cand.offer.sequence.unwrap(),
                version: &cand.offer.version,
                target_key: &cand.target_key,
                size: pl.size,
                checksum: pl.checksum,
            },
            pl.signature.as_deref(),
            None,
        )
        .expect("target verifies");
}

#[test]
fn manifest_exceeding_max_manifest_bytes_is_rejected() {
    let dir = TempDir::new("oversize");
    let artifact = dir.path().join("app.tar.zst");
    let seed_path = dir.path().join("signing.seed");
    let notes_path = dir.path().join("huge-notes.txt");
    let out_path = dir.path().join("latest.json");

    std::fs::write(&artifact, b"artifact-payload").unwrap();
    std::fs::write(&notes_path, "x".repeat(MAX_MANIFEST_BYTES)).unwrap();

    let mut key_out = Vec::new();
    run_cli(
        &s(&["keygen", "--out", seed_path.to_str().unwrap()]),
        &no_env,
        &mut key_out,
    )
    .unwrap();

    let mut out = Vec::new();
    let err = run_cli(
        &s(&[
            "manifest",
            "--app",
            "rune-demo",
            "--artifact",
            "desktop",
            "--channel",
            "stable",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--notes-file",
            notes_path.to_str().unwrap(),
            "--target",
            &format!("linux-x86_64={}", artifact.display()),
            "--key-file",
            seed_path.to_str().unwrap(),
            "-o",
            out_path.to_str().unwrap(),
        ]),
        &no_env,
        &mut out,
    )
    .expect_err("oversized manifest must be rejected");
    assert!(matches!(err, CliError::Runtime(_)));
    assert!(err.to_string().contains(&MAX_MANIFEST_BYTES.to_string()));
    assert!(!out_path.exists());
}

#[test]
fn help_and_error_handling_for_invalid_args_and_keys() {
    let dir = TempDir::new("errors");
    let artifact = dir.path().join("app.tar.zst");
    std::fs::write(&artifact, b"artifact-bytes").unwrap();
    let seed_path = dir.path().join("good.seed");
    let mut key_out = Vec::new();
    run_cli(
        &s(&["keygen", "--out", seed_path.to_str().unwrap()]),
        &no_env,
        &mut key_out,
    )
    .unwrap();

    for help_args in [
        s(&["--help"]),
        s(&["-h"]),
        s(&["help"]),
        s(&["keygen", "--help"]),
        s(&["manifest", "--help"]),
        s(&["help", "manifest"]),
    ] {
        let mut out = Vec::new();
        run_cli(&help_args, &no_env, &mut out).expect("help succeeds");
        assert!(String::from_utf8(out).unwrap().contains("Usage:"));
    }

    let target = format!("linux-x86_64={}", artifact.display());
    let seed = seed_path.to_str().unwrap();
    let good_sha = sha256_checksum(b"old").to_hex();

    let bad_cases = [
        s(&[]),
        s(&["bogus"]),
        s(&["manifest", "--app", "a"]),
        // Missing flag value followed by another `--flag` must fail instead of consuming it.
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--notes",
            "--required",
            "--target",
            &target,
            "--key-file",
            seed,
        ]),
        s(&[
            "manifest",
            "--app",
            "--version",
            "1.0.0",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--sequence",
            "1",
            "--target",
            &target,
            "--key-file",
            seed,
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "not-a-num",
            "--target",
            &target,
            "--key-file",
            seed,
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--rollout",
            "0",
            "--target",
            &target,
            "--key-file",
            seed,
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--rollout",
            "101",
            "--target",
            &target,
            "--key-file",
            seed,
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--notes",
            "a",
            "--notes-file",
            seed,
            "--target",
            &target,
            "--key-file",
            seed,
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--target",
            &target,
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--target",
            &target,
            "--key-env",
            "K",
            "--key-file",
            seed,
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--target",
            &target,
            "--key-env",
            "MISSING_KEY_VAR",
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--target",
            "no-equals-sign",
            "--key-file",
            seed,
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--target",
            &target,
            "--target",
            &target,
            "--key-file",
            seed,
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--target",
            &target,
            "--patch",
            &format!("linux-x86_64:badfmt:{good_sha}={}", artifact.display()),
            "--key-file",
            seed,
        ]),
        s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--target",
            &target,
            "--patch",
            &format!(
                "darwin-aarch64:rnpatch-v1:{good_sha}={}",
                artifact.display()
            ),
            "--key-file",
            seed,
        ]),
    ];
    for case in &bad_cases {
        let mut out = Vec::new();
        assert!(
            run_cli(case, &no_env, &mut out).is_err(),
            "expected failure for args: {case:?}"
        );
    }

    // Malformed key error must never echo secret material.
    let secret_sentinel = "SUPER_SECRET_INVALID_KEY_VALUE!!!";
    let bad_env = |_: &str| Some(OsString::from(secret_sentinel));
    let mut out = Vec::new();
    let err = run_cli(
        &s(&[
            "manifest",
            "--app",
            "a",
            "--artifact",
            "b",
            "--channel",
            "c",
            "--version",
            "1.0.0",
            "--sequence",
            "1",
            "--target",
            &target,
            "--key-env",
            "BAD_KEY",
        ]),
        &bad_env,
        &mut out,
    )
    .expect_err("malformed key must fail");
    assert!(!err.to_string().contains(secret_sentinel));
}
