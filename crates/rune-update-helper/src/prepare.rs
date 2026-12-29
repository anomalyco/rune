//! Single-pass, TOCTOU-free `pread` `.tar.zst` extraction, tree audit, optional Ed25519
//! archive-digest verification, strict anti-downgrade, and code-signature verification.

#![allow(unsafe_code)]

use std::cmp::Ordering;
use std::ffi::CString;
use std::io::{self, Read};
use std::os::fd::{AsRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use rune_sha::Sha256;
use rune_update::feed::compare_semver;
use rune_update::model::Checksum;
use rune_update::privileged::plist_read::read_plist_identity_with_key;
use rune_update::privileged::{Ed25519ArchiveSig, HelperError};
use rune_update::tar_zst::{Hooks, Policy, unpack_reader_with};
use rune_update::trust::{TargetSigningMeta, target_signing_message, verify_signature_strict};

use crate::HelperConfig;
use crate::paths::{
    OwnerPolicy, ValidatedDest, create_fresh_stage_dir, ensure_private_dir, monotonic_now_ns,
    resolve_bundle_exe,
};
use crate::state::FileId;
use crate::verify::BundleVerifier;

/// Verified staged bundle sitting inside a fresh `0700` directory on `dest`'s volume.
#[derive(Debug)]
pub struct PreparedBundle {
    pub stage_dir: PathBuf,
    pub staged_app: PathBuf,
    pub version: String,
    pub new_exe_id: FileId,
}

struct StageCleanupGuard {
    dir: Option<PathBuf>,
}

impl StageCleanupGuard {
    fn new(dir: PathBuf) -> Self {
        Self { dir: Some(dir) }
    }

    fn disarm(mut self) -> PathBuf {
        self.dir.take().unwrap_or_default()
    }
}

impl Drop for StageCleanupGuard {
    fn drop(&mut self) {
        if let Some(ref dir) = self.dir {
            std::fs::remove_dir_all(dir).ok();
        }
    }
}

struct UmaskGuard(libc::mode_t);

impl UmaskGuard {
    fn set(mask: libc::mode_t) -> Self {
        // SAFETY: `umask(2)` always succeeds; the helper runs `prepare` on a single serial queue.
        Self(unsafe { libc::umask(mask) })
    }
}

impl Drop for UmaskGuard {
    fn drop(&mut self) {
        // SAFETY: restores the previous process umask saved in `UmaskGuard::set`.
        unsafe { libc::umask(self.0) };
    }
}

/// Single-pass `pread(2)` reader starting at offset 0 so a client sharing the open file description
/// cannot scrub the read offset. Enforces `max_bytes`, a monotonic wall-clock `deadline_ns`, and
/// hashes the exact compressed bytes read with SHA-256.
pub struct PreadBoundedReader {
    fd: RawFd,
    offset: u64,
    max_bytes: u64,
    deadline_ns: u64,
    hasher: Sha256,
    timed_out: bool,
    eof: bool,
}

impl PreadBoundedReader {
    /// Validates `fd` via `fstat(2)` (strictly `S_ISREG`, `0 < st_size <= max_bytes`).
    pub fn new(fd: RawFd, max_bytes: u64, deadline_ns: u64) -> Result<Self, HelperError> {
        if fd < 0 {
            return Err(HelperError::invalid_request("invalid archive_fd"));
        }
        // SAFETY: `libc::stat` is a plain C struct; zero-initialization is a valid out-buffer.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is an open descriptor owned by the caller.
        if unsafe { libc::fstat(fd, &raw mut st) } != 0 {
            return Err(HelperError::io(format!(
                "fstat(archive_fd) failed: {}",
                io::Error::last_os_error()
            )));
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(HelperError::invalid_request(
                "archive_fd must refer to a regular file (S_ISREG)",
            ));
        }
        if st.st_size <= 0 {
            return Err(HelperError::invalid_request("archive_fd is empty"));
        }
        if (st.st_size as u64) > max_bytes {
            return Err(HelperError::invalid_request(format!(
                "archive_fd size {} exceeds limit {max_bytes}",
                st.st_size
            )));
        }
        Ok(Self {
            fd,
            offset: 0,
            max_bytes,
            deadline_ns,
            hasher: Sha256::new(),
            timed_out: false,
            eof: false,
        })
    }

    fn pread_once(&mut self, buf: &mut [u8], off: u64) -> io::Result<usize> {
        let off_t = libc::off_t::try_from(off)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "archive offset overflow"))?;
        loop {
            if monotonic_now_ns() >= self.deadline_ns {
                self.timed_out = true;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "prepare archive read deadline exceeded",
                ));
            }
            // SAFETY: `self.fd` is a validated open regular file; `buf` is writable for `buf.len()`.
            let n = unsafe { libc::pread(self.fd, buf.as_mut_ptr().cast(), buf.len(), off_t) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
    }

    /// Drains any unread tail to EOF (enforcing `max_bytes` and `deadline_ns`) and returns
    /// `(total_bytes_read, sha256_digest)`.
    pub fn finish(mut self) -> Result<(u64, [u8; 32]), HelperError> {
        let mut scratch = [0u8; 16 * 1024];
        while !self.eof {
            match self.read(&mut scratch) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    return Err(if self.timed_out {
                        HelperError::timeout(e.to_string())
                    } else {
                        HelperError::verification(format!("reading archive tail: {e}"))
                    });
                }
            }
        }
        Ok((self.offset, self.hasher.finalize()))
    }
}

impl Read for PreadBoundedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.eof {
            return Ok(0);
        }
        if self.offset >= self.max_bytes {
            let mut probe = [0u8; 1];
            let n = self.pread_once(&mut probe, self.offset)?;
            if n > 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "archive grew beyond max_archive_bytes",
                ));
            }
            self.eof = true;
            return Ok(0);
        }
        let rem = (self.max_bytes - self.offset) as usize;
        let to_read = buf.len().min(rem);
        let n = self.pread_once(&mut buf[..to_read], self.offset)?;
        if n == 0 {
            self.eof = true;
            return Ok(0);
        }
        self.hasher.update(&buf[..n]);
        self.offset = self.offset.saturating_add(n as u64);
        Ok(n)
    }
}

/// Iteratively audits an unpacked `.app` tree without following symlinks: rejects special files,
/// hardlinks (`st_nlink != 1`), setuid/setgid/sticky bits, and group/world-writable regular files
/// or directories; strips `com.apple.quarantine` (`XATTR_NOFOLLOW`); and `lchown`s to `0:0` when
/// `chown_root` is true.
pub fn audit_and_normalize_tree(
    root: &Path,
    chown_root: bool,
    max_entries: usize,
) -> Result<(), HelperError> {
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(path) = stack.pop() {
        seen = seen.saturating_add(1);
        if seen > max_entries.saturating_add(1) {
            return Err(HelperError::verification(
                "unpacked bundle exceeds max_entries during audit",
            ));
        }
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| HelperError::io(format!("lstat {}: {e}", path.display())))?;
        let ft = meta.file_type();
        if ft.is_dir() {
            let mode = meta.mode() & 0o7777;
            if (mode & 0o7022) != 0 {
                return Err(HelperError::verification(format!(
                    "unpacked directory {} has unsafe mode {:o}",
                    path.display(),
                    mode
                )));
            }
            let rd = std::fs::read_dir(&path)
                .map_err(|e| HelperError::io(format!("readdir {}: {e}", path.display())))?;
            for entry in rd {
                let entry =
                    entry.map_err(|e| HelperError::io(format!("readdir entry: {e}")))?;
                stack.push(entry.path());
            }
        } else if ft.is_file() {
            if meta.nlink() != 1 {
                return Err(HelperError::verification(format!(
                    "unpacked file {} is hardlinked (nlink={})",
                    path.display(),
                    meta.nlink()
                )));
            }
            let mode = meta.mode() & 0o7777;
            if (mode & 0o7022) != 0 {
                return Err(HelperError::verification(format!(
                    "unpacked file {} has unsafe mode {:o}",
                    path.display(),
                    mode
                )));
            }
        } else if !ft.is_symlink() {
            return Err(HelperError::verification(format!(
                "unpacked bundle contains forbidden special file {}",
                path.display()
            )));
        }

        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| HelperError::verification("unpacked path contains NUL"))?;
        // SAFETY: `c_path` and attribute name are NUL-terminated; `XATTR_NOFOLLOW` never follows symlinks.
        if unsafe {
            libc::removexattr(
                c_path.as_ptr(),
                c"com.apple.quarantine".as_ptr(),
                libc::XATTR_NOFOLLOW,
            )
        } != 0
        {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ENOATTR) {
                return Err(HelperError::io(format!(
                    "removexattr(com.apple.quarantine) on {}: {err}",
                    path.display()
                )));
            }
        }
        if chown_root {
            // SAFETY: `c_path` is NUL-terminated; `lchown` never follows symlinks.
            if unsafe { libc::lchown(c_path.as_ptr(), 0, 0) } != 0 {
                return Err(HelperError::io(format!(
                    "lchown(0, 0) on {}: {}",
                    path.display(),
                    io::Error::last_os_error()
                )));
            }
        }
    }
    Ok(())
}

/// Streams `archive_fd` once into a fresh `0700` staging directory on `dest`'s volume, verifies
/// integrity, optional Ed25519 signature, bundle identity, strict SemVer increase, and code
/// signature/Gatekeeper, deleting the staging directory on any error.
pub fn prepare_archive<V: BundleVerifier>(
    config: &HelperConfig,
    allowed_teams: &[String],
    bundle_requirement: &str,
    dest: &ValidatedDest,
    staging_root: &Path,
    owner_policy: OwnerPolicy,
    installed_version: &str,
    archive_fd: OwnedFd,
    requested_version: &str,
    ed25519_sig: Option<&Ed25519ArchiveSig>,
    deadline_ns: u64,
    verifier: &V,
) -> Result<PreparedBundle, HelperError> {
    if !config.ed25519_public_keys.is_empty() && ed25519_sig.is_none() {
        return Err(HelperError::verification(
            "helper requires an Ed25519 archive signature for prepare",
        ));
    }
    let mut reader = PreadBoundedReader::new(
        archive_fd.as_raw_fd(),
        config.limits.max_archive_bytes,
        deadline_ns,
    )?;

    let expected_uid = owner_policy.expected_uid();
    let expected_dev = dest.parent_id.dev;
    let _ = ensure_private_dir(staging_root, expected_uid, Some(expected_dev))?;
    let stage_dir = create_fresh_stage_dir(staging_root, expected_uid, expected_dev)?;
    let guard = StageCleanupGuard::new(stage_dir.clone());

    let policy = Policy {
        symlinks: true,
        allow_extended_headers: true,
        portable_names: false,
        required_root: Some(&dest.app_name),
        max_entries: config.limits.max_entries,
        max_entry_bytes: config.limits.max_entry_bytes,
        max_total_bytes: config.limits.max_total_bytes,
        ..Policy::default()
    };

    let unpack_res = {
        let _umask = UmaskGuard::set(0o022);
        unpack_reader_with(&mut reader, &stage_dir, policy, Hooks::default())
    };
    if let Err(err) = unpack_res {
        return Err(if reader.timed_out {
            HelperError::timeout(format!("archive unpack timed out: {err}"))
        } else {
            HelperError::verification(format!("archive unpack failed: {err}"))
        });
    }
    let (total_bytes, digest) = reader.finish()?;
    drop(archive_fd);

    if !config.ed25519_public_keys.is_empty() {
        let sig = ed25519_sig.ok_or_else(|| {
            HelperError::verification("missing Ed25519 archive signature")
        })?;
        sig.validate()?;
        let msg = target_signing_message(TargetSigningMeta {
            app: &sig.app,
            artifact: &sig.artifact,
            channel: &sig.channel,
            sequence: sig.sequence,
            version: requested_version,
            target_key: &sig.target_key,
            size: total_bytes,
            checksum: Checksum::Sha256(digest),
        })
        .map_err(|e| HelperError::verification(e.to_string()))?;
        verify_signature_strict(&config.ed25519_public_keys, &msg, &sig.signature_b64)
            .map_err(|e| HelperError::verification(e.to_string()))?;
    }

    // Ensure `stage_dir` contains strictly the single expected `<AppName>.app` directory.
    let mut top_count = 0usize;
    for entry in std::fs::read_dir(&stage_dir)
        .map_err(|e| HelperError::io(format!("readdir stage_dir: {e}")))?
    {
        let _ = entry.map_err(|e| HelperError::io(format!("readdir stage_dir entry: {e}")))?;
        top_count += 1;
    }
    let staged_app = stage_dir.join(&dest.app_name);
    let app_meta = std::fs::symlink_metadata(&staged_app)
        .map_err(|_| HelperError::verification("archive did not contain expected .app root"))?;
    if top_count != 1 || app_meta.file_type().is_symlink() || !app_meta.is_dir() {
        return Err(HelperError::verification(
            "stage directory must contain strictly one real .app directory",
        ));
    }

    audit_and_normalize_tree(
        &staged_app,
        owner_policy.should_chown_root(),
        config.limits.max_entries,
    )?;

    // Pure-Rust Info.plist read (never spawns PlistBuddy as root).
    let (staged_id, staged_version) =
        read_plist_identity_with_key(&staged_app, &config.version_key)
            .map_err(HelperError::verification)?;
    if staged_id != config.bundle_id {
        return Err(HelperError::verification(format!(
            "staged bundle ID {staged_id:?} did not match {:?}",
            config.bundle_id
        )));
    }
    if staged_version != requested_version {
        return Err(HelperError::verification(format!(
            "staged version {staged_version:?} did not match requested {requested_version:?}"
        )));
    }
    if compare_semver(&staged_version, installed_version) != Some(Ordering::Greater) {
        return Err(HelperError::downgrade(format!(
            "staged version {staged_version:?} is not strictly greater than installed {installed_version:?}"
        )));
    }

    if monotonic_now_ns() >= deadline_ns {
        return Err(HelperError::timeout("prepare deadline exceeded before verification"));
    }

    verifier.verify_bundle(
        &staged_app,
        &config.bundle_id,
        allowed_teams,
        bundle_requirement,
        config.require_gatekeeper,
    )?;

    let (_new_exe_rel, new_exe_id) = resolve_bundle_exe(&staged_app)?;
    let stage_dir = guard.disarm();
    Ok(PreparedBundle {
        stage_dir,
        staged_app,
        version: staged_version,
        new_exe_id,
    })
}
