//! Deterministic unit tests for Linux `.deb` in-app update helpers.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::crypto::{DigestProvider as _, ShaDigestProvider};
use crate::feed::FeedCandidate;
use super::stage::{
    validate_deb_header_bytes, validate_staged_deb_path, verify_staged_deb_full,
};
use super::{
    DEB_PAYLOAD_NAME, DebInstallOutcome, DebInstallerPlan, RELAUNCH_AFTER_FLAG,
    apt_policy_has_repo_origin, classify_install_status, is_deb_candidate, is_deb_payload,
    is_valid_deb_package_name, parse_relaunch_after_argv, resolve_system_binary_in,
    sanitize_stderr_summary, select_installer_plan,
};
use crate::linux::receipt::{StagedKind, StagedLinux, read_staged_receipt, write_staged_receipt};
use crate::linux::{LinuxUpdateConfig, dirfd, receipt};
use crate::model::{BuildChannel, Checksum, DeliveryMode, Payload, PayloadFormat, UpdateOffer};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-update-deb-test-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn sample_deb_bytes(member_name: &str, version_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"!<arch>\n");
    let header = format!(
        "{member_name:<16}{mtime:<12}{uid:<6}{gid:<6}{mode:<8}{size:<10}`\n",
        mtime = 0,
        uid = 0,
        gid = 0,
        mode = 100644,
        size = version_bytes.len(),
    );
    assert_eq!(header.len(), 60);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(version_bytes);
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = ShaDigestProvider.sha256().unwrap();
    h.update(bytes);
    h.finalize().unwrap().to_hex()
}

#[test]
fn deb_header_validation_accepts_format_2_0_and_rejects_invalid() {
    assert!(validate_deb_header_bytes(&sample_deb_bytes("debian-binary", b"2.0\n")).is_ok());
    assert!(validate_deb_header_bytes(&sample_deb_bytes("debian-binary/", b"2.0\n")).is_ok());
    assert!(validate_deb_header_bytes(b"!<arch>\n").is_err());
    assert!(validate_deb_header_bytes(b"not-an-ar-archive-at-all").is_err());
    assert!(validate_deb_header_bytes(&sample_deb_bytes("control.tar.xz", b"2.0\n")).is_err());
    assert!(validate_deb_header_bytes(&sample_deb_bytes("debian-binary", b"1.0\n")).is_err());
    let mut bad_trailer = sample_deb_bytes("debian-binary", b"2.0\n");
    bad_trailer[66] = b'X';
    assert!(validate_deb_header_bytes(&bad_trailer).is_err());
}

#[test]
fn package_name_validation_matches_debian_policy() {
    assert!(is_valid_deb_package_name("opencode"));
    assert!(is_valid_deb_package_name("acme-app+2.0"));
    assert!(!is_valid_deb_package_name(""));
    assert!(!is_valid_deb_package_name("a"));
    assert!(!is_valid_deb_package_name("-acme"));
    assert!(!is_valid_deb_package_name("Acme"));
    assert!(!is_valid_deb_package_name("../acme"));
    assert!(!is_valid_deb_package_name("acme/bin"));
    assert!(!is_valid_deb_package_name("acme_app"));
}

#[test]
fn apt_policy_distinguishes_standalone_from_repo_managed() {
    let standalone = "\
acme:
  Installed: 2.6.7
  Candidate: 2.6.7
  Version table:
 *** 2.6.7 100
        100 /var/lib/dpkg/status
";
    assert!(!apt_policy_has_repo_origin(standalone));

    let pinned_out = "\
acme:
  Installed: 2.6.7
  Candidate: 2.6.7
  Version table:
 *** 2.6.7 100
        100 /var/lib/dpkg/status
     2.7.0 -1
         -1 https://deb.example.com/stable stable/main amd64 Packages
";
    assert!(!apt_policy_has_repo_origin(pinned_out));

    let repo_managed = "\
acme:
  Installed: 2.6.7
  Candidate: 2.7.0
  Version table:
     2.7.0 500
        500 https://deb.example.com/stable stable/main amd64 Packages
 *** 2.6.7 500
        500 https://deb.example.com/stable stable/main amd64 Packages
        100 /var/lib/dpkg/status
";
    assert!(apt_policy_has_repo_origin(repo_managed));

    let file_repo = "\
acme:
  Installed: 2
  Candidate: 2
  Version table:
 *** 2 500
        500 file:/var/local/repo ./ Packages
        100 /var/lib/dpkg/status
";
    assert!(apt_policy_has_repo_origin(file_repo));

    let numeric_version_standalone = "\
acme:
  Installed: 2
  Candidate: 2
  Version table:
     3 500
 *** 2 100
        100 /var/lib/dpkg/status
";
    assert!(!apt_policy_has_repo_origin(numeric_version_standalone));
}

#[test]
fn installer_plan_selection_and_strict_argv() {
    let dpkg = PathBuf::from("/usr/bin/dpkg");
    let pkexec = PathBuf::from("/usr/bin/pkexec");
    let deb = Path::new("/home/user/.local/share/acme/updates/ready-abc-1-1/update.deb");

    let direct = select_installer_plan(0, Some(dpkg.clone()), None, false).unwrap();
    let (prog, args) = direct.command_argv(deb).unwrap();
    assert_eq!(prog, dpkg);
    assert_eq!(
        args,
        vec![
            OsString::from("--install"),
            OsString::from("--force-confdef"),
            OsString::from("--force-confold"),
            OsString::from("--"),
            deb.as_os_str().to_os_string(),
        ]
    );

    let elevated =
        select_installer_plan(1000, Some(dpkg.clone()), Some(pkexec.clone()), true).unwrap();
    let (prog, args) = elevated.command_argv(deb).unwrap();
    assert_eq!(prog, pkexec);
    assert_eq!(
        args,
        vec![
            OsString::from("/usr/bin/dpkg"),
            OsString::from("--install"),
            OsString::from("--force-confdef"),
            OsString::from("--force-confold"),
            OsString::from("--"),
            deb.as_os_str().to_os_string(),
        ]
    );

    assert!(select_installer_plan(1000, None, Some(pkexec.clone()), true).is_err());
    assert!(select_installer_plan(1000, Some(dpkg.clone()), None, true).is_err());
    assert!(select_installer_plan(1000, Some(dpkg), Some(pkexec), false).is_err());

    assert!(validate_staged_deb_path(Path::new("relative/update.deb")).is_err());
    assert!(validate_staged_deb_path(Path::new("/tmp/../update.deb")).is_err());
    assert!(validate_staged_deb_path(Path::new("/tmp/other.deb")).is_err());
}

#[test]
fn classify_install_status_handles_pkexec_cancel_and_errors() {
    let pk = DebInstallerPlan::Pkexec {
        pkexec: PathBuf::from("/usr/bin/pkexec"),
        dpkg: PathBuf::from("/usr/bin/dpkg"),
    };
    let direct = DebInstallerPlan::Direct {
        dpkg: PathBuf::from("/usr/bin/dpkg"),
    };

    assert_eq!(
        classify_install_status(&pk, Some(0), ""),
        DebInstallOutcome::Installed
    );
    assert_eq!(
        classify_install_status(&pk, Some(126), "dismissed"),
        DebInstallOutcome::Cancelled
    );
    assert!(matches!(
        classify_install_status(&direct, Some(126), ""),
        DebInstallOutcome::Failed(_)
    ));
    assert!(matches!(
        classify_install_status(&pk, Some(127), "no agent\n"),
        DebInstallOutcome::Failed(msg) if msg.contains("127") && msg.contains("no agent")
    ));
    assert!(matches!(
        classify_install_status(&pk, Some(2), "dpkg: error:\tlocked\n"),
        DebInstallOutcome::Failed(msg) if msg.contains("exit code 2") && msg.contains("locked")
    ));
    assert_eq!(sanitize_stderr_summary("line1\r\n\nline2\x07"), "line1; line2 ");
}

#[test]
fn resolve_system_binary_rejects_writable_dirs_and_traversal() {
    let tmp = TempDir::new("sysbin");
    let uid = dirfd::effective_uid();
    let bin = tmp.path().join("dpkg");
    fs::write(&bin, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&bin, Permissions::from_mode(0o755)).unwrap();

    let dir_str = tmp.path().to_str().unwrap();
    assert_eq!(
        resolve_system_binary_in("dpkg", &[dir_str], Some(uid)),
        Some(bin.clone())
    );
    assert_eq!(
        resolve_system_binary_in("../dpkg", &[dir_str], Some(uid)),
        None
    );
    assert_eq!(
        resolve_system_binary_in("dpkg", &[dir_str], Some(uid.wrapping_add(1))),
        None
    );

    fs::set_permissions(&bin, Permissions::from_mode(0o775)).unwrap();
    assert_eq!(resolve_system_binary_in("dpkg", &[dir_str], Some(uid)), None);

    fs::set_permissions(&bin, Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(tmp.path(), Permissions::from_mode(0o775)).unwrap();
    assert_eq!(resolve_system_binary_in("dpkg", &[dir_str], Some(uid)), None);
}

#[test]
fn verify_staged_deb_full_and_receipt_round_trip() {
    let tmp = TempDir::new("verify");
    let uid = dirfd::effective_uid();
    let bytes = sample_deb_bytes("debian-binary", b"2.0\n");
    let sha = sha256_hex(&bytes);
    let ready_name = format!("ready-{sha}-{}-1", std::process::id());
    let ready_dir = tmp.path().join(&ready_name);
    fs::create_dir(&ready_dir).unwrap();
    fs::set_permissions(&ready_dir, Permissions::from_mode(0o700)).unwrap();
    let deb_path = ready_dir.join(DEB_PAYLOAD_NAME);
    fs::write(&deb_path, &bytes).unwrap();
    fs::set_permissions(&deb_path, Permissions::from_mode(0o400)).unwrap();

    let meta = receipt::stat_staged_payload(&ready_dir, DEB_PAYLOAD_NAME).unwrap();
    assert!(verify_staged_deb_full(&ready_dir, meta, &sha, uid, &ShaDigestProvider).is_ok());

    // Wrong digest fails closed.
    let wrong_sha = "0".repeat(64);
    assert!(verify_staged_deb_full(&ready_dir, meta, &wrong_sha, uid, &ShaDigestProvider).is_err());

    // Extra hard link fails closed.
    let link_path = tmp.path().join("alias.deb");
    fs::hard_link(&deb_path, &link_path).unwrap();
    let linked_meta = receipt::stat_staged_payload(&ready_dir, DEB_PAYLOAD_NAME).unwrap();
    assert!(verify_staged_deb_full(&ready_dir, linked_meta, &sha, uid, &ShaDigestProvider).is_err());
    fs::remove_file(&link_path).unwrap();

    // Receipt codec round-trip for StagedKind::Deb.
    let rec = StagedLinux {
        kind: StagedKind::Deb,
        version: "2.7.0".to_owned(),
        sha256: sha.clone(),
        dir: ready_name,
        payload: DEB_PAYLOAD_NAME.to_owned(),
        root: None,
        channel: Some("stable".to_owned()),
        dev: meta.dev,
        ino: meta.ino,
        size: meta.size,
        ctime_nsec: meta.ctime_nsec,
        needs_extract_and_run: false,
    };
    write_staged_receipt(tmp.path(), &rec).unwrap();
    assert_eq!(read_staged_receipt(tmp.path()), Some(rec));
}

#[test]
fn relaunch_after_argv_parsing_and_payload_gating() {
    let argv = vec![
        OsString::from(RELAUNCH_AFTER_FLAG),
        OsString::from("4242"),
        OsString::from("/usr/bin/acme-app"),
        OsString::from("--"),
        OsString::from("--flag"),
        OsString::from("value"),
    ];
    let (pid, exe, rest) = parse_relaunch_after_argv(&argv, Some("acme-app")).unwrap();
    assert_eq!(pid, 4242);
    assert_eq!(exe, PathBuf::from("/usr/bin/acme-app"));
    assert_eq!(rest, vec![OsString::from("--flag"), OsString::from("value")]);

    assert!(parse_relaunch_after_argv(&argv, Some("other-app")).is_err());
    let bad_path = vec![
        OsString::from(RELAUNCH_AFTER_FLAG),
        OsString::from("4242"),
        OsString::from("/tmp/acme-app"),
    ];
    assert!(parse_relaunch_after_argv(&bad_path, None).is_err());
    let missing_sep = vec![
        OsString::from(RELAUNCH_AFTER_FLAG),
        OsString::from("4242"),
        OsString::from("/usr/bin/acme-app"),
        OsString::from("--flag"),
    ];
    assert!(parse_relaunch_after_argv(&missing_sep, Some("acme-app")).is_err());

    let mk_payload = |format: PayloadFormat, checksum: Checksum| Payload {
        format,
        url: "https://example.com/linux-x64-deb".to_owned(),
        size: 100,
        checksum,
        signature: None,
        deltas: Vec::new(),
    };
    let sha256 = Checksum::Sha256([1u8; 32]);
    let sha512 = Checksum::Sha512([1u8; 64]);
    assert!(is_deb_payload(
        "linux-x64-deb",
        &mk_payload(PayloadFormat::Installer, sha256)
    ));
    assert!(is_deb_payload(
        "linux-x64-deb",
        &mk_payload(PayloadFormat::RawBinary, sha256)
    ));
    assert!(!is_deb_payload(
        "linux-x64-zst",
        &mk_payload(PayloadFormat::TarZst, sha256)
    ));
    assert!(!is_deb_payload(
        "linux-x64-deb",
        &mk_payload(PayloadFormat::Installer, sha512)
    ));

    let cand = FeedCandidate {
        offer: UpdateOffer {
            version: "2.7.0".to_owned(),
            channel: BuildChannel::Stable,
            sequence: None,
            notes: None,
            delivery: DeliveryMode::InAppRestart,
            payload: Some(mk_payload(PayloadFormat::Installer, sha256)),
        },
        app: "acme".to_owned(),
        artifact: "desktop".to_owned(),
        channel: "stable".to_owned(),
        target_key: "linux-x64-deb".to_owned(),
        fallback: None,
        fallback_target_key: None,
        alternate_sha256s: Vec::new(),
        required: false,
        rollout_percent: 100,
    };
    assert!(is_deb_candidate(&cand));

    let cfg = LinuxUpdateConfig::from_updater(&crate::config::UpdaterConfig::new("Acme", "2.6.7"));
    assert!(cfg.deb_in_app);
    assert!(!cfg.with_deb_in_app(false).deb_in_app);
}
