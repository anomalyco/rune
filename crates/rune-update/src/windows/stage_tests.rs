use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use rune_sha::Sha256;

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
use crate::windows::{WindowsOptions, WindowsPlatform, beside, bundle, receipt};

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
    Checksum::Sha256(h.finalize())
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
        verified_stamp: None,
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

fn make_junction(link: &Path, target: &Path) {
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("spawn cmd mklink /J");
    assert!(status.success(), "mklink /J failed for {}", link.display());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn build_stored_zip(entries: &[(&str, &[u8], u16, u32)]) -> Vec<u8> {
    let (mut out, mut cd) = (Vec::new(), Vec::new());
    for &(name, data, version_made_by, external_attrs) in entries {
        let offset = out.len() as u32;
        let nb = name.as_bytes();
        let crc = crc32(data);
        let len = data.len() as u32;
        let nlen = nb.len() as u16;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x0021u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(nb);
        out.extend_from_slice(data);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&version_made_by.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0x0800u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0x0021u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&nlen.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&external_attrs.to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(nb);
    }
    let (cd_offset, cd_size, count) = (out.len() as u32, cd.len() as u32, entries.len() as u16);
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn build_unsigned_zip_platform(
    root: &Path,
    updates: &Path,
    tag: &str,
    zip_bytes: Vec<u8>,
) -> Arc<WindowsPlatform> {
    let target_key = if cfg!(target_arch = "aarch64") {
        "windows-arm64"
    } else {
        "windows-x64"
    };
    let url = format!("https://updates.example/{tag}.zip");
    let cand = FeedCandidate {
        offer: UpdateOffer {
            version: "2.0.0".to_owned(),
            channel: BuildChannel::Dev,
            sequence: Some(2),
            notes: None,
            delivery: DeliveryMode::InAppRestart,
            payload: Some(Payload {
                format: PayloadFormat::Zip,
                url: url.clone(),
                size: zip_bytes.len() as u64,
                checksum: sha256_of(&zip_bytes),
                signature: None,
                deltas: Vec::new(),
            }),
        },
        app: "demo".to_owned(),
        artifact: "desktop".to_owned(),
        channel: "dev".to_owned(),
        target_key: target_key.to_owned(),
        fallback: None,
        fallback_target_key: None,
        alternate_sha256s: Vec::new(),
        required: false,
        rollout_percent: 100,
    };
    let mut cfg = UpdaterConfig::new("Demo", "1.0.0");
    cfg.feed_channel = "dev".into();
    cfg.build_channel = BuildChannel::Dev;
    cfg.updates_dir = Some(updates.to_path_buf());
    cfg.prewarm = false;
    cfg.trust = TrustPolicy {
        signature_mode: SignatureMode::Disabled,
        windows_publisher: WindowsPublisherPolicy::Disabled,
        ..TrustPolicy::default()
    };
    let opts = WindowsOptions {
        force_owned: true,
        policy_key: Some(format!(
            r"SOFTWARE\RuneUpdateTest\{tag}-{}",
            std::process::id()
        )),
        ..WindowsOptions::default()
    };
    let tr = Arc::new(StaticTransport(HashMap::from([(url, zip_bytes)])));
    WindowsPlatform::build(
        &root.join("app.exe"),
        cfg,
        Arc::new(FixedFeed(cand)),
        tr,
        None,
        None,
        opts,
    )
    .unwrap()
}

fn assert_reparse_err(res: Result<impl std::fmt::Debug, String>) {
    let err = res.expect_err("expected symlink/reparse rejection");
    let lower = err.to_ascii_lowercase();
    assert!(
        lower.contains("reparse") || lower.contains("symlink"),
        "expected symlink/reparse message, got: {err}"
    );
}

#[test]
fn locate_and_validate_reject_directory_junction_cycle_without_stack_overflow() {
    let sb =
        std::env::temp_dir().join(format!("rune-update-junc-cycle-{}", std::process::id()));
    let bundle_dir = sb.join("bundle");
    let junction = bundle_dir.join("sub").join("loop");
    let junc_root = sb.join("bundle-link");
    std::fs::remove_dir(&junction).ok();
    std::fs::remove_dir(&junc_root).ok();
    std::fs::remove_dir_all(&sb).ok();

    let (root, updates) = (sb.join("App"), sb.join("updates"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::create_dir_all(bundle_dir.join("sub")).unwrap();
    std::fs::write(root.join("app.exe"), b"MZ-v1").unwrap();
    std::fs::write(bundle_dir.join("app.exe"), b"MZ-v2").unwrap();
    make_junction(&junction, &bundle_dir);
    make_junction(&junc_root, &bundle_dir);

    assert_reparse_err(bundle::locate(&junc_root, "app.exe"));
    assert_reparse_err(bundle::validate_and_collect_binaries(&bundle_dir));
    let plat = build_unsigned_zip_platform(&root, &updates, "junc-cycle", Vec::new());
    assert_reparse_err(plat.verify_dir(&bundle_dir));
    bundle::flush(&bundle_dir);

    std::fs::remove_dir(&junction).unwrap();
    std::fs::remove_dir(&junc_root).unwrap();
    assert!(bundle_dir.join("app.exe").is_file());
    std::fs::remove_dir_all(&sb).ok();
}

#[test]
fn locate_rejects_reparse_top_level_dir_and_staged_zip_rejects_symlink_and_traversal() {
    let sb =
        std::env::temp_dir().join(format!("rune-update-zip-reparse-{}", std::process::id()));
    let unpacked = sb.join("unpacked");
    let top_junction = unpacked.join("top");
    std::fs::remove_dir(&top_junction).ok();
    std::fs::remove_dir_all(&sb).ok();

    let (root, updates, target) = (sb.join("App"), sb.join("updates"), sb.join("target"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&unpacked).unwrap();
    std::fs::write(root.join("app.exe"), b"MZ-v1").unwrap();
    std::fs::write(target.join("app.exe"), b"MZ-v2").unwrap();
    make_junction(&top_junction, &target);

    assert_reparse_err(bundle::locate(&unpacked, "app.exe"));
    std::fs::remove_dir(&top_junction).unwrap();
    std::fs::remove_dir_all(&unpacked).ok();
    std::fs::remove_dir_all(&target).ok();

    let sym_zip = build_stored_zip(&[
        ("app.exe", b"MZ-v2", 0x0314, 0),
        ("lnk", b"app.exe", 3 << 8, 0o120777 << 16),
    ]);
    let trav_zip = build_stored_zip(&[
        ("app.exe", b"MZ-v2", 0x0314, 0),
        ("../escape.txt", b"evil", 0x0314, 0),
    ]);
    for (tag, bytes) in [("sym-zip", sym_zip), ("trav-zip", trav_zip)] {
        let plat = build_unsigned_zip_platform(&root, &updates, tag, bytes);
        assert_eq!(plat.check().unwrap(), Some(Target::Restart("2.0.0".into())));
        assert!(
            plat.stage(&|_, _, _| {}).is_err(),
            "{tag} must fail closed"
        );
        for entry in std::fs::read_dir(&sb).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().to_ascii_lowercase();
            assert!(
                !name.contains("staging-") && !name.contains("ready-"),
                "{tag} leaked directory beside root: {name}"
            );
        }
        assert!(
            !sb.join("escape.txt").exists(),
            "{tag} wrote outside staging directory"
        );
    }
    std::fs::remove_dir_all(&sb).ok();
}

#[test]
fn rename_staged_with_retry_handles_transient_errors_and_caps_backoff() {
    use std::io::{Error, ErrorKind};
    use std::time::Duration;

    // Transient Win32 holds (ERROR_ACCESS_DENIED=5, ERROR_SHARING_VIOLATION=32,
    // ERROR_LOCK_VIOLATION=33) and PermissionDenied retry with doubling backoff capped at 250 ms.
    let mut transient = [
        Error::from_raw_os_error(5),
        Error::from_raw_os_error(32),
        Error::from_raw_os_error(33),
        Error::new(ErrorKind::PermissionDenied, "busy"),
    ]
    .into_iter();
    let mut sleeps = Vec::new();
    let res = super::rename_staged_with_retry(
        || transient.next().map_or(Ok(()), Err),
        |d| sleeps.push(d),
    );
    assert!(res.is_ok());
    assert_eq!(
        sleeps,
        vec![
            Duration::from_millis(25),
            Duration::from_millis(50),
            Duration::from_millis(100),
            Duration::from_millis(200),
        ]
    );

    // Non-transient errors fail immediately without sleeping.
    let mut attempts = 0usize;
    sleeps.clear();
    let err = super::rename_staged_with_retry(
        || {
            attempts += 1;
            Err(Error::new(ErrorKind::NotFound, "missing"))
        },
        |d| sleeps.push(d),
    )
    .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound);
    assert_eq!(attempts, 1);
    assert!(sleeps.is_empty());

    // Persistent ERROR_ACCESS_DENIED stops after STAGE_RENAME_TRIES and caps each sleep at 250 ms.
    attempts = 0;
    sleeps.clear();
    let err = super::rename_staged_with_retry(
        || {
            attempts += 1;
            Err(Error::from_raw_os_error(5))
        },
        |d| sleeps.push(d),
    )
    .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(5));
    assert_eq!(attempts, super::STAGE_RENAME_TRIES);
    assert_eq!(sleeps.len(), super::STAGE_RENAME_TRIES - 1);
    assert!(sleeps.iter().all(|&d| d <= Duration::from_millis(250)));
    assert_eq!(sleeps.last().copied(), Some(Duration::from_millis(250)));
}
