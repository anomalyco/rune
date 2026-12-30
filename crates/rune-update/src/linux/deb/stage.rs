//! Private `0700` staging, `ar` / `debian-binary` 2.0 header validation, and pre-install SHA-256
//! re-verification for Linux `.deb` updates.

#![forbid(unsafe_code)]

use std::ffi::{CStr, OsStr};
use std::fs::{self, Permissions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Component, Path};
use std::sync::atomic::Ordering;

use crate::crypto::DigestProvider;
use crate::engine::UpdateEngine;
use crate::feed::FeedCandidate;
use crate::linux::dirfd::VerifiedDir;
use crate::linux::receipt::{self, StagedKind, StagedLinux, StagedMeta};
use crate::linux::{STAGE_SEQ, Staged};
use crate::model::{Checksum, Payload, StagePhase, UpdateError};
use crate::platform::{Report, StageStep};

use super::DEB_PAYLOAD_NAME;

const DEB_PAYLOAD_CNAME: &CStr = c"update.deb";
const DEB_AR_MAGIC: &[u8; 8] = b"!<arch>\n";
const DEB_AR_END_MAGIC: &[u8; 2] = b"`\n";
const DEB_VERSION_MAGIC: &[u8; 4] = b"2.0\n";
const DEB_MIN_HEADER_LEN: usize = 72;

/// Validates the 72-byte Debian binary package (`ar` + `debian-binary` `2.0\n`) header.
pub(crate) fn validate_deb_header_bytes(header: &[u8]) -> Result<(), String> {
    if header.len() < DEB_MIN_HEADER_LEN {
        return Err("staged .deb is truncated (missing ar/debian-binary header)".to_owned());
    }
    if &header[0..8] != DEB_AR_MAGIC {
        return Err("staged payload is not a valid .deb ar archive".to_owned());
    }
    let member_raw = std::str::from_utf8(&header[8..24])
        .map_err(|_| "staged .deb has a non-UTF-8 first archive member name".to_owned())?;
    let member = member_raw.trim_end_matches(' ').trim_end_matches('/');
    if member != "debian-binary" {
        return Err("staged .deb first archive member is not debian-binary".to_owned());
    }
    let size_str = std::str::from_utf8(&header[56..66])
        .map_err(|_| "staged .deb has an invalid debian-binary size field".to_owned())?
        .trim();
    let member_size = size_str
        .parse::<u64>()
        .map_err(|_| "staged .deb has a non-numeric debian-binary size field".to_owned())?;
    if member_size < DEB_VERSION_MAGIC.len() as u64 {
        return Err("staged .deb debian-binary member is truncated".to_owned());
    }
    if &header[66..68] != DEB_AR_END_MAGIC {
        return Err("staged .deb has an invalid ar member header trailer".to_owned());
    }
    if &header[68..72] != DEB_VERSION_MAGIC {
        return Err("staged .deb is not Debian binary format 2.0".to_owned());
    }
    Ok(())
}

/// Ensures `path` is an absolute, normalized path with no NUL bytes ending in [`DEB_PAYLOAD_NAME`].
pub(crate) fn validate_staged_deb_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("staged .deb path must be absolute".to_owned());
    }
    if path.as_os_str().as_bytes().contains(&0) {
        return Err("staged .deb path contains a NUL byte".to_owned());
    }
    for comp in path.components() {
        if matches!(comp, Component::CurDir | Component::ParentDir) {
            return Err("staged .deb path must not contain '.' or '..' components".to_owned());
        }
    }
    if path.file_name() != Some(OsStr::new(DEB_PAYLOAD_NAME)) {
        return Err("staged .deb path has an unexpected file name".to_owned());
    }
    Ok(())
}

fn meta_ctime_nsec(meta: &fs::Metadata) -> i64 {
    meta.ctime()
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.ctime_nsec())
}

pub(in crate::linux) fn verify_staged_deb_quick(
    ready_dir: &Path,
    expected: StagedMeta,
    uid: u32,
) -> Result<(), String> {
    verify_staged_deb_quick_named(ready_dir, DEB_PAYLOAD_NAME, expected, uid)
}

pub(in crate::linux) fn verify_staged_deb_quick_named(
    ready_dir: &Path,
    payload_name: &str,
    expected: StagedMeta,
    uid: u32,
) -> Result<(), String> {
    if payload_name != DEB_PAYLOAD_NAME {
        return Err("staged .deb receipt has an unexpected payload name".to_owned());
    }
    receipt::verify_ready_meta(ready_dir, DEB_PAYLOAD_NAME, expected, uid)?;
    let vdir = VerifiedDir::open_private_0700(ready_dir, uid)?;
    let mut file = vdir
        .open_regular_ro(DEB_PAYLOAD_CNAME)
        .map_err(|e| format!("could not open staged .deb: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("could not stat staged .deb: {e}"))?;
    if (meta.mode() & 0o022) != 0 || meta.nlink() != 1 {
        return Err("staged .deb must not be group/world-writable or hard-linked".to_owned());
    }
    let mut header = [0u8; DEB_MIN_HEADER_LEN];
    file.read_exact(&mut header)
        .map_err(|_| "staged .deb is truncated (missing ar/debian-binary header)".to_owned())?;
    validate_deb_header_bytes(&header)
}

/// Re-verifies the private `0700` staging directory, non-world-writable parent, `O_NOFOLLOW`
/// regular-file metadata (`uid`, permissions, `nlink == 1`, `(dev, ino, size, ctime)`), `.deb`
/// header, and full streaming SHA-256 digest before invoking `pkexec` / `dpkg`.
pub(crate) fn verify_staged_deb_full(
    ready_dir: &Path,
    expected: StagedMeta,
    expected_sha256: &str,
    uid: u32,
    digest: &dyn DigestProvider,
) -> Result<VerifiedDir, String> {
    let expected_checksum = Checksum::from_hex_sha256(expected_sha256)
        .map_err(|e| format!("invalid staged .deb SHA-256: {e}"))?;
    let deb_path = ready_dir.join(DEB_PAYLOAD_NAME);
    validate_staged_deb_path(&deb_path)?;
    let parent = ready_dir
        .parent()
        .ok_or_else(|| "staged .deb directory has no parent".to_owned())?;
    let parent_meta = fs::symlink_metadata(parent)
        .map_err(|e| format!("could not inspect staging parent directory: {e}"))?;
    if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
        return Err("staging parent directory is not a real directory".to_owned());
    }
    if (parent_meta.mode() & 0o002) != 0 || (parent_meta.uid() != uid && parent_meta.uid() != 0) {
        return Err("staging parent directory is world-writable or owned by another user".to_owned());
    }

    let vdir = VerifiedDir::open_private_0700(ready_dir, uid)?;
    let mut file = vdir
        .open_regular_ro(DEB_PAYLOAD_CNAME)
        .map_err(|e| format!("could not open staged .deb: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("could not stat staged .deb: {e}"))?;
    if !meta.is_file() || meta.uid() != uid {
        return Err("staged .deb is not a user-owned regular file".to_owned());
    }
    if (meta.mode() & 0o022) != 0 {
        return Err("staged .deb must not be group- or world-writable".to_owned());
    }
    if meta.nlink() != 1 {
        return Err("staged .deb must not have extra hard links".to_owned());
    }
    let actual_meta = StagedMeta {
        dev: meta.dev(),
        ino: meta.ino(),
        size: meta.len(),
        ctime_nsec: meta_ctime_nsec(&meta),
    };
    if actual_meta != expected {
        return Err("staged .deb inode, size, or ctime changed since staging".to_owned());
    }

    let mut hasher = digest
        .sha256()
        .map_err(|e| format!("SHA-256 unavailable: {e}"))?;
    let mut header = Vec::with_capacity(DEB_MIN_HEADER_LEN);
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("could not read staged .deb for verification: {e}")),
        };
        if header.len() < DEB_MIN_HEADER_LEN {
            let need = (DEB_MIN_HEADER_LEN - header.len()).min(n);
            header.extend_from_slice(&buf[..need]);
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    if total != expected.size {
        return Err("staged .deb size changed during verification".to_owned());
    }
    validate_deb_header_bytes(&header)?;
    let actual_checksum = hasher
        .finalize()
        .map_err(|e| format!("SHA-256 finalization failed: {e}"))?;
    if actual_checksum != expected_checksum {
        return Err("staged .deb SHA-256 mismatch before install".to_owned());
    }
    // Confirm the directory entry still refers to the exact file we just hashed.
    receipt::verify_ready_meta(ready_dir, DEB_PAYLOAD_NAME, expected, uid)?;
    Ok(vdir)
}

pub(super) fn stage_deb_attempt(
    engine: &UpdateEngine,
    updates: &Path,
    uid: u32,
    cand: &FeedCandidate,
    payload: &Payload,
    report: Report<'_>,
) -> Result<Staged, UpdateError> {
    let cancel_gen = engine.cancellation_generation();
    engine.check_cancelled(cancel_gen)?;
    if !crate::feed::allowed_update_url(&payload.url) {
        return Err(UpdateError::verification(format!(
            "refusing insecure payload URL: {}",
            payload.url
        )));
    }
    if !updates.is_absolute() {
        return Err(UpdateError::io(
            "updates directory must be an absolute path for .deb staging",
        ));
    }
    let store_data = engine.store().load()?;
    let stage_channel = if cand.channel.trim().is_empty() {
        engine.feed_channel()
    } else {
        cand.channel.clone()
    };
    let prev_seq =
        store_data.sequence_for_channel(&stage_channel, &engine.config().feed_channel);
    engine.verify_candidate(cand, prev_seq)?;

    receipt::ensure_private_dir(updates, uid).map_err(UpdateError::io)?;
    let target_sha = payload.checksum.to_hex();
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir =
        receipt::create_stage_dir(updates, &cand.offer.version, seq).map_err(UpdateError::io)?;
    let ready_name = format!("ready-{target_sha}-{}-{seq}", std::process::id());
    let ready_dir = updates.join(&ready_name);
    let mut promoted = false;

    let attempt = (|| -> Result<Staged, UpdateError> {
        let stage_vdir =
            VerifiedDir::open_private_0700(&stage_dir, uid).map_err(UpdateError::io)?;
        let downloaded =
            engine.download_verified_payload(payload, &stage_dir, DEB_PAYLOAD_NAME, |phase| {
                match phase {
                    StagePhase::Downloading { downloaded, total } => report(
                        StageStep::Downloading { delta: false },
                        downloaded,
                        total.unwrap_or(payload.size),
                    ),
                    StagePhase::Verifying => report(StageStep::Verifying, 0, 0),
                    _ => {}
                }
            })?;
        engine.check_cancelled(cancel_gen)?;
        fs::set_permissions(&downloaded, Permissions::from_mode(0o400))
            .map_err(|e| UpdateError::io(format!("could not restrict staged .deb mode: {e}")))?;
        let mut file = stage_vdir
            .open_regular_ro(DEB_PAYLOAD_CNAME)
            .map_err(|e| UpdateError::io(format!("could not reopen staged .deb: {e}")))?;
        let mut header = [0u8; DEB_MIN_HEADER_LEN];
        file.read_exact(&mut header).map_err(|_| {
            UpdateError::verification("staged .deb is truncated (missing ar/debian-binary header)")
        })?;
        validate_deb_header_bytes(&header).map_err(UpdateError::verification)?;
        drop(file);
        stage_vdir.sync().ok();

        engine.check_cancelled(cancel_gen)?;
        if fs::symlink_metadata(&ready_dir).is_ok() {
            return Err(UpdateError::io(format!(
                "could not promote staged .deb: {} exists",
                ready_dir.display()
            )));
        }
        fs::rename(&stage_dir, &ready_dir)
            .map_err(|e| UpdateError::io(format!("could not promote staged .deb: {e}")))?;
        promoted = true;
        receipt::ensure_private_dir(&ready_dir, uid).map_err(UpdateError::io)?;
        let meta = receipt::stat_staged_payload(&ready_dir, DEB_PAYLOAD_NAME)
            .map_err(UpdateError::io)?;
        receipt::write_staged_receipt(
            updates,
            &StagedLinux {
                kind: StagedKind::Deb,
                version: cand.offer.version.clone(),
                sha256: target_sha.clone(),
                dir: ready_name.clone(),
                payload: DEB_PAYLOAD_NAME.to_owned(),
                root: None,
                channel: Some(stage_channel.clone()),
                dev: meta.dev,
                ino: meta.ino,
                size: meta.size,
                ctime_nsec: meta.ctime_nsec,
                needs_extract_and_run: false,
            },
        )
        .map_err(UpdateError::io)?;
        receipt::append_stage_log(
            updates,
            &format!("deb full {} ({} B)", cand.offer.version, payload.size),
        );
        Ok(Staged {
            kind: StagedKind::Deb,
            version: cand.offer.version.clone(),
            path: ready_dir.join(DEB_PAYLOAD_NAME),
            dir: ready_dir.clone(),
            sha256: target_sha,
            meta,
            needs_extract_and_run: false,
            channel: Some(stage_channel),
        })
    })();
    if attempt.is_err() {
        fs::remove_dir_all(if promoted { &ready_dir } else { &stage_dir }).ok();
    }
    attempt
}
