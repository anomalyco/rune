//! Reversible atomic Linux swap with zero missing-executable window (`RENAME_EXCHANGE` ->
//! `dir_three_step_renameat` / `linkat_renameat` / `copy_backup_renameat` + `EXDEV` verified
//! sibling fallback) and `POSIX_FADV_WILLNEED` prewarming.

#![forbid(unsafe_code)]

use std::ffi::{CString, OsStr};
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::os::fd::AsFd as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use crate::crypto::{DigestProvider, finish_sha256};

#[cfg(any(test, feature = "test-hooks"))]
use crate::tx::linux::FAULT_ROLLBACK_RENAME;
use crate::tx::linux::{
    FAULT_SWAP_EXCHANGE, FAULT_SWAP_HARDLINK_BACKUP, FAULT_SWAP_THREE_STEP_PLACE_NEW,
};

use super::appimage;
use super::dirfd::{self, VerifiedDir};
use super::receipt::StagedMeta;

const PREWARM_PAYLOAD_BYTES: u64 = 32 * 1024 * 1024;

#[cfg(any(test, feature = "test-hooks"))]
fn fault_custom(name: &str) -> Option<String> {
    use crate::fault::{FaultAction, FaultSite, check_site};
    match check_site(&FaultSite::Custom(name.to_owned())) {
        Some(FaultAction::Fail(msg)) => Some(msg),
        Some(FaultAction::Crash(code)) => std::process::exit(code),
        Some(FaultAction::HangMs(ms)) => {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            None
        }
        _ => None,
    }
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn fault_custom(_name: &str) -> Option<String> {
    None
}

#[cfg(any(test, feature = "test-hooks"))]
fn fault_before_swap() -> Option<String> {
    use crate::fault::{FaultAction, FaultSite, check_site};
    match check_site(&FaultSite::BeforeSwap) {
        Some(FaultAction::Fail(msg)) => Some(msg),
        Some(FaultAction::Crash(code)) => std::process::exit(code),
        _ => None,
    }
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn fault_before_swap() -> Option<String> {
    None
}

#[cfg(any(test, feature = "test-hooks"))]
fn fault_rollback() -> Option<String> {
    use crate::fault::{FaultAction, FaultSite, check_site};
    if let Some(FaultAction::Fail(msg)) = check_site(&FaultSite::RollbackFail) {
        return Some(msg);
    }
    fault_custom(FAULT_ROLLBACK_RENAME)
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn fault_rollback() -> Option<String> {
    None
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(super) enum RollbackKind {
    Exchange,
    HardlinkInReady {
        bak_name: CString,
    },
    SiblingBackup {
        bak_name: CString,
    },
    SiblingDirBackup {
        bak_name: CString,
        bak_path: PathBuf,
    },
}

/// Typed failure returned from [`prewarm_and_swap`] / [`prewarm_and_swap_unpacked`].
pub(super) enum SwapError {
    /// Pre-swap guard failure (lock contention or `dest_parent` pinning mismatch) preserving stage.
    PreserveStage(String),
    /// Swap or I/O mechanism block where retiring the failed stage is appropriate.
    RetireStage(String),
    /// Staged payload metadata or SHA-256 verification failure.
    Verification(String),
    /// Multi-step swap moved the previous install aside and failed to restore it.
    RollbackFailed(String),
}

impl SwapError {
    pub(super) fn kind(&self) -> crate::store::ApplyFailureKind {
        match self {
            Self::PreserveStage(_) | Self::RetireStage(_) => {
                crate::store::ApplyFailureKind::MechanismBlocked
            }
            Self::Verification(_) => crate::store::ApplyFailureKind::VerificationFailed,
            Self::RollbackFailed(_) => crate::store::ApplyFailureKind::RollbackFailed,
        }
    }
}

fn acquire_pinned_install_lock(
    dest_dir: &VerifiedDir,
    dest_entry_name: &OsStr,
) -> Result<crate::tx::InstallLock, SwapError> {
    let lock_str = format!(".{}.install.lock", dest_entry_name.to_string_lossy());
    let lock_cstr = dirfd::entry_name_cstring(OsStr::new(&lock_str), "install lock name")
        .map_err(SwapError::PreserveStage)?;
    crate::tx::InstallLock::acquire_at(dest_dir.as_file(), &lock_cstr, false)
        .map_err(|e| SwapError::PreserveStage(format!("could not acquire install lock: {e}")))
}

pub(super) struct SwapRecord {
    pub(super) dest_dir: VerifiedDir,
    pub(super) ready_dir: VerifiedDir,
    pub(super) dest_name: CString,
    pub(super) staged_name: CString,
    pub(super) method: &'static str,
    pub(super) rollback: RollbackKind,
    /// Path to the displaced previous unpacked directory (`ready_dir/<staged_name>` on
    /// `RENAME_EXCHANGE`, or `.<dest>.rollback-<pid>.bak` on 3-step `renameat`).
    pub(super) displaced_dir: Option<PathBuf>,
    /// Pinned fd-relative install lock acquired after `VerifiedDir::open_pinned` and held across
    /// the entire swap/rollback lifecycle.
    pub(super) _lock: crate::tx::InstallLock,
}

impl SwapRecord {
    /// Atomically reverses the swap, restoring the previous payload back to `dest`.
    pub(super) fn rollback(self) -> Result<(), String> {
        if let Some(msg) = fault_rollback() {
            return Err(format!(
                "rollback swap ({}) fault injected: {msg}",
                self.method
            ));
        }
        let res = match &self.rollback {
            RollbackKind::Exchange => {
                self.ready_dir
                    .exchange_with(&self.staged_name, &self.dest_dir, &self.dest_name)
            }
            RollbackKind::HardlinkInReady { bak_name } => {
                self.ready_dir
                    .rename_to(bak_name, &self.dest_dir, &self.dest_name)
            }
            RollbackKind::SiblingBackup { bak_name } => {
                self.dest_dir.rename_entry(bak_name, &self.dest_name)
            }
            RollbackKind::SiblingDirBackup { bak_name, .. } => {
                if let Err(e) =
                    self.dest_dir
                        .rename_to(&self.dest_name, &self.ready_dir, &self.staged_name)
                {
                    return Err(format!(
                        "rollback swap ({}) could not move failed dir aside: {e}",
                        self.method
                    ));
                }
                self.dest_dir.rename_entry(bak_name, &self.dest_name)
            }
        };
        if let Err(e) = res {
            return Err(format!("rollback swap ({}) failed: {e}", self.method));
        }
        self.dest_dir.sync().ok();
        self.ready_dir.sync().ok();
        Ok(())
    }

    /// Returns the displaced previous GUI binary path for unpacked sibling sweeping on both
    /// `RENAME_EXCHANGE` and 3-step fallback filesystems.
    pub(super) fn displaced_exe_path(&self, bin_name: &str) -> Option<PathBuf> {
        self.displaced_dir
            .as_ref()
            .map(|d| d.join("bin").join(bin_name))
    }

    /// Removes any sibling backup left inside `dest_dir` after the replacement is live.
    pub(super) fn retire_sibling_backup(&self) {
        match &self.rollback {
            RollbackKind::SiblingBackup { bak_name } => {
                self.dest_dir.unlink_entry(bak_name).ok();
                self.dest_dir.sync().ok();
            }
            RollbackKind::SiblingDirBackup { bak_name, bak_path } => {
                let uid = dirfd::effective_uid();
                if self.dest_dir.open_subdir(bak_name, uid).is_ok() {
                    fs::remove_dir_all(bak_path).ok();
                    self.dest_dir.sync().ok();
                }
            }
            RollbackKind::Exchange | RollbackKind::HardlinkInReady { .. } => {}
        }
    }
}

/// Best-effort `POSIX_FADV_WILLNEED` on the staged payload head (32 MiB) plus configured
/// data-directory files and `launch-pages.bin`.
pub(super) fn prewarm_files(
    staged_file: &File,
    data_dir: Option<&Path>,
    updates_dir: &Path,
    prewarm_data_files: &[String],
) {
    dirfd::fadvise_willneed(staged_file, 0, PREWARM_PAYLOAD_BYTES);
    if let Some(dir) = data_dir {
        for name in prewarm_data_files {
            if !name.is_empty()
                && !name.contains("..")
                && let Ok(f) = File::open(dir.join(name))
            {
                dirfd::fadvise_willneed(&f, 0, 0);
            }
        }
    }
    if let Some(cache_dir) = updates_dir.parent()
        && let Ok(f) = File::open(cache_dir.join("launch-pages.bin"))
    {
        dirfd::fadvise_willneed(&f, 0, 0);
    }
}

fn copy_dest_backup(
    dest_dir: &VerifiedDir,
    dest_name: &CString,
    bak_name: &CString,
    target_mode: u32,
) -> Result<(), String> {
    dest_dir.unlink_entry(bak_name).ok();
    let mut src = dest_dir
        .open_regular_ro(dest_name)
        .map_err(|e| format!("could not open current AppImage for backup: {e}"))?;
    let mut dst = dest_dir
        .create_new_file(bak_name, 0o600)
        .map_err(|e| format!("could not create rollback backup: {e}"))?;
    let copy_res = (|| -> io::Result<()> {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
        }
        dst.set_permissions(fs::Permissions::from_mode(target_mode))?;
        dst.sync_data()
    })();
    drop(dst);
    if let Err(e) = copy_res {
        dest_dir.unlink_entry(bak_name).ok();
        return Err(format!("could not copy rollback backup: {e}"));
    }
    Ok(())
}

/// Pins `dest`'s parent directory and `ready_dir`, verifies `ready_dir/<staged_name>/bin/<bin_name>`
/// matches `expected_meta` and `install.json` exists, prewarms `bin/<bin_name>`, and atomically
/// swaps the directory via 1-syscall `renameat2(RENAME_EXCHANGE)` (with safe 3-step same-parent
/// `renameat` fallback ONLY when `RENAME_EXCHANGE` returns `ENOSYS`/`EINVAL`/`EOPNOTSUPP`).
pub(super) fn prewarm_and_swap_unpacked(
    dest: &Path,
    ready_dir_path: &Path,
    staged_name_str: &str,
    bin_name_str: &str,
    expected_parent: (u64, u64),
    expected_meta: StagedMeta,
    data_dir: Option<&Path>,
    updates_dir: &Path,
    prewarm_data_files: &[String],
    do_prewarm: bool,
) -> Result<SwapRecord, SwapError> {
    if let Some(msg) = fault_before_swap() {
        return Err(SwapError::RetireStage(format!(
            "swap aborted before start: {msg}"
        )));
    }
    let dest_parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            SwapError::RetireStage("install directory has no parent directory".into())
        })?;
    let dest_dir_name = dest
        .file_name()
        .ok_or_else(|| SwapError::RetireStage("install directory has no name".into()))?;
    let dest_name = dirfd::entry_name_cstring(dest_dir_name, "install directory name")
        .map_err(SwapError::RetireStage)?;
    let staged_name = dirfd::entry_name_cstring(OsStr::new(staged_name_str), "staged unpacked dir")
        .map_err(SwapError::RetireStage)?;
    let bin_name = dirfd::entry_name_cstring(OsStr::new(bin_name_str), "staged binary name")
        .map_err(SwapError::RetireStage)?;
    let uid = dirfd::effective_uid();

    let dest_dir = VerifiedDir::open_pinned(dest_parent, expected_parent, uid)
        .map_err(SwapError::PreserveStage)?;
    let install_lock = acquire_pinned_install_lock(&dest_dir, dest_dir_name)?;
    let ready_dir =
        VerifiedDir::open_private_0700(ready_dir_path, uid).map_err(SwapError::RetireStage)?;
    let _dest_root = dest_dir
        .open_subdir(&dest_name, uid)
        .map_err(SwapError::RetireStage)?;
    let staged_root = ready_dir
        .open_subdir(&staged_name, uid)
        .map_err(SwapError::RetireStage)?;
    let receipt_st = staged_root
        .stat_entry(c"install.json")
        .map_err(|e| SwapError::RetireStage(format!("staged install.json missing: {e}")))?;
    if !receipt_st.is_regular || (uid != 0 && receipt_st.uid != uid) {
        return Err(SwapError::RetireStage(
            "staged install.json is not a user-owned regular file".into(),
        ));
    }
    let staged_bin_dir = staged_root
        .open_subdir(c"bin", uid)
        .map_err(SwapError::RetireStage)?;
    let bin_stat = staged_bin_dir
        .stat_entry(&bin_name)
        .map_err(|e| SwapError::RetireStage(format!("staged binary is missing: {e}")))?;
    if !bin_stat.is_regular || (uid != 0 && bin_stat.uid != uid) {
        return Err(SwapError::RetireStage(
            "staged binary is not a user-owned regular file".into(),
        ));
    }
    let actual_meta = StagedMeta {
        dev: bin_stat.dev,
        ino: bin_stat.ino,
        size: bin_stat.size,
        ctime_nsec: bin_stat.ctime_nsec,
    };
    if actual_meta != expected_meta {
        return Err(SwapError::Verification(
            "staged binary metadata changed before swap".into(),
        ));
    }
    let bin_file = staged_bin_dir
        .open_regular_ro(&bin_name)
        .map_err(|e| SwapError::RetireStage(format!("could not open staged binary: {e}")))?;
    let target_mode = appimage::sanitize_exec_mode(bin_stat.mode);
    if (bin_stat.mode & 0o7777) != target_mode {
        crate::tx::sys::fchmod(bin_file.as_fd(), target_mode).map_err(|e| {
            SwapError::RetireStage(format!("could not set mode on staged binary: {e}"))
        })?;
    }
    if do_prewarm {
        prewarm_files(&bin_file, data_dir, updates_dir, prewarm_data_files);
    }
    drop(bin_file);
    drop(staged_bin_dir);
    drop(staged_root);
    drop(_dest_root);

    dest_dir
        .verify_pinned(dest_parent, expected_parent, uid)
        .map_err(SwapError::PreserveStage)?;

    // 1. Single-syscall atomic directory swap via RENAME_EXCHANGE (zero missing-dir window).
    let exchange_res = if fault_custom(FAULT_SWAP_EXCHANGE).is_some() {
        Err(io::Error::from_raw_os_error(libc::ENOSYS))
    } else {
        ready_dir.exchange_with(&staged_name, &dest_dir, &dest_name)
    };
    match exchange_res {
        Ok(()) => {
            dest_dir.sync().ok();
            ready_dir.sync().ok();
            return Ok(SwapRecord {
                dest_dir,
                ready_dir,
                dest_name,
                staged_name,
                method: "dir_rename_exchange",
                rollback: RollbackKind::Exchange,
                displaced_dir: Some(ready_dir_path.join(staged_name_str)),
                _lock: install_lock,
            });
        }
        Err(e) if matches!(e.raw_os_error(), Some(libc::EXDEV)) => {
            return Err(SwapError::RetireStage(
                "staged unpacked directory is on a different filesystem (EXDEV)".into(),
            ));
        }
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
            ) => {}
        Err(e) => {
            return Err(SwapError::RetireStage(format!(
                "could not swap unpacked directory into place: {e}"
            )));
        }
    }

    // 2. Fallback ONLY when RENAME_EXCHANGE returns ENOSYS/EINVAL/EOPNOTSUPP: 3-step same-parent
    // renameat with explicit rollback error propagation.
    let bak_str = format!(
        ".{}.rollback-{}.bak",
        dest_dir_name.to_string_lossy(),
        std::process::id()
    );
    let bak_name = dirfd::entry_name_cstring(OsStr::new(&bak_str), "rollback dir name")
        .map_err(SwapError::RetireStage)?;
    let bak_path = dest_parent.join(&bak_str);
    if fs::symlink_metadata(&bak_path).is_ok() {
        return Err(SwapError::RetireStage(format!(
            "rollback backup path {} already exists",
            bak_path.display()
        )));
    }
    dest_dir.rename_entry(&dest_name, &bak_name).map_err(|e| {
        SwapError::RetireStage(format!(
            "could not move current install directory aside: {e}"
        ))
    })?;
    let place_res = if let Some(msg) = fault_custom(FAULT_SWAP_THREE_STEP_PLACE_NEW) {
        Err(io::Error::other(msg))
    } else {
        ready_dir.rename_to(&staged_name, &dest_dir, &dest_name)
    };
    if let Err(e) = place_res {
        return match dest_dir.rename_entry(&bak_name, &dest_name) {
            Ok(()) => {
                dest_dir.sync().ok();
                Err(SwapError::RetireStage(format!(
                    "could not move staged directory into place: {e}"
                )))
            }
            Err(rb_err) => Err(SwapError::RollbackFailed(format!(
                "could not move staged directory into place ({e}); rollback also failed ({rb_err})"
            ))),
        };
    }
    dest_dir.sync().ok();
    ready_dir.sync().ok();
    Ok(SwapRecord {
        dest_dir,
        ready_dir,
        dest_name,
        staged_name,
        method: "dir_three_step_renameat",
        displaced_dir: Some(bak_path.clone()),
        rollback: RollbackKind::SiblingDirBackup { bak_name, bak_path },
        _lock: install_lock,
    })
}

/// Pins `dest`'s parent directory and `ready_dir`, verifies `staged` matches `expected_meta`,
/// sanitizes permissions, prewarms page cache, and performs an atomic reversible swap into `dest`
/// with zero missing-executable window.
pub(super) fn prewarm_and_swap(
    dest: &Path,
    ready_dir_path: &Path,
    staged_name_str: &str,
    expected_parent: (u64, u64),
    expected_meta: StagedMeta,
    expected_sha256: &str,
    data_dir: Option<&Path>,
    updates_dir: &Path,
    prewarm_data_files: &[String],
    do_prewarm: bool,
    digest: &dyn DigestProvider,
) -> Result<SwapRecord, SwapError> {
    if let Some(msg) = fault_before_swap() {
        return Err(SwapError::RetireStage(format!(
            "swap aborted before start: {msg}"
        )));
    }
    let dest_parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| SwapError::RetireStage("AppImage has no parent directory".into()))?;
    let dest_file_name = dest
        .file_name()
        .ok_or_else(|| SwapError::RetireStage("AppImage has no file name".into()))?;
    let dest_name = dirfd::entry_name_cstring(dest_file_name, "AppImage file name")
        .map_err(SwapError::RetireStage)?;
    let staged_name = dirfd::entry_name_cstring(OsStr::new(staged_name_str), "staged payload")
        .map_err(SwapError::RetireStage)?;
    let uid = dirfd::effective_uid();

    let dest_dir = VerifiedDir::open_pinned(dest_parent, expected_parent, uid)
        .map_err(SwapError::PreserveStage)?;
    let install_lock = acquire_pinned_install_lock(&dest_dir, dest_file_name)?;
    let ready_dir =
        VerifiedDir::open_private_0700(ready_dir_path, uid).map_err(SwapError::RetireStage)?;

    let dest_stat = dest_dir
        .stat_entry(&dest_name)
        .map_err(|e| SwapError::RetireStage(format!("target AppImage is missing: {e}")))?;
    if !dest_stat.is_regular {
        return Err(SwapError::RetireStage(
            "target AppImage is not a regular file".into(),
        ));
    }
    if uid != 0 && dest_stat.uid != uid {
        return Err(SwapError::RetireStage(format!(
            "{} is owned by another user",
            dest.display()
        )));
    }
    let target_mode = appimage::sanitize_exec_mode(dest_stat.mode);

    let staged_stat = ready_dir
        .stat_entry(&staged_name)
        .map_err(|e| SwapError::RetireStage(format!("staged AppImage is missing: {e}")))?;
    if !staged_stat.is_regular || staged_stat.uid != uid {
        return Err(SwapError::RetireStage(
            "staged AppImage is not a user-owned regular file".into(),
        ));
    }
    let actual_meta = StagedMeta {
        dev: staged_stat.dev,
        ino: staged_stat.ino,
        size: staged_stat.size,
        ctime_nsec: staged_stat.ctime_nsec,
    };
    if actual_meta != expected_meta {
        return Err(SwapError::Verification(
            "staged AppImage metadata changed before swap".into(),
        ));
    }

    let staged_file = ready_dir
        .open_regular_ro(&staged_name)
        .map_err(|e| SwapError::RetireStage(format!("could not open staged AppImage: {e}")))?;
    if (staged_stat.mode & 0o7777) != target_mode {
        crate::tx::sys::fchmod(staged_file.as_fd(), target_mode).map_err(|e| {
            SwapError::RetireStage(format!("could not set mode on staged AppImage: {e}"))
        })?;
    }
    if do_prewarm {
        prewarm_files(&staged_file, data_dir, updates_dir, prewarm_data_files);
    }

    dest_dir
        .verify_pinned(dest_parent, expected_parent, uid)
        .map_err(SwapError::PreserveStage)?;

    // 1. O(1) atomic RENAME_EXCHANGE (zero missing-executable window).
    let exchange_res = if fault_custom(FAULT_SWAP_EXCHANGE).is_some() {
        Err(io::Error::from_raw_os_error(libc::ENOSYS))
    } else {
        ready_dir.exchange_with(&staged_name, &dest_dir, &dest_name)
    };
    match exchange_res {
        Ok(()) => {
            dest_dir.sync().ok();
            ready_dir.sync().ok();
            return Ok(SwapRecord {
                dest_dir,
                ready_dir,
                dest_name,
                staged_name,
                method: "rename_exchange",
                rollback: RollbackKind::Exchange,
                displaced_dir: None,
                _lock: install_lock,
            });
        }
        Err(e) if matches!(e.raw_os_error(), Some(libc::EXDEV)) => {
            return swap_cross_device(
                staged_file,
                dest_dir,
                ready_dir,
                dest_file_name,
                dest_name,
                staged_name,
                target_mode,
                expected_sha256,
                install_lock,
                digest,
            );
        }
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
            ) => {}
        Err(e) => {
            return Err(SwapError::RetireStage(format!(
                "could not swap AppImage into place: {e}"
            )));
        }
    }

    // 2. O(1) hardlink backup + atomic renameat (zero missing-executable window).
    let bak_in_ready = c"rollback.bak".to_owned();
    ready_dir.unlink_entry(&bak_in_ready).ok();
    let link_ok = fault_custom(FAULT_SWAP_HARDLINK_BACKUP).is_none()
        && dest_dir
            .link_to(&dest_name, &ready_dir, &bak_in_ready)
            .is_ok();
    if link_ok {
        match ready_dir.rename_to(&staged_name, &dest_dir, &dest_name) {
            Ok(()) => {
                dest_dir.sync().ok();
                ready_dir.sync().ok();
                return Ok(SwapRecord {
                    dest_dir,
                    ready_dir,
                    dest_name,
                    staged_name,
                    method: "linkat_renameat",
                    rollback: RollbackKind::HardlinkInReady {
                        bak_name: bak_in_ready,
                    },
                    displaced_dir: None,
                    _lock: install_lock,
                });
            }
            Err(e) => {
                ready_dir.unlink_entry(&bak_in_ready).ok();
                return Err(SwapError::RetireStage(format!(
                    "could not rename staged AppImage into place: {e}"
                )));
            }
        }
    }

    // 3. Copy-backup + atomic renameat (FAT/exFAT without RENAME_EXCHANGE/linkat).
    let bak_str = format!(
        ".{}.rollback-{}.bak",
        dest_file_name.to_string_lossy(),
        std::process::id()
    );
    let bak_name = dirfd::entry_name_cstring(OsStr::new(&bak_str), "rollback backup name")
        .map_err(SwapError::RetireStage)?;
    copy_dest_backup(&dest_dir, &dest_name, &bak_name, target_mode)
        .map_err(SwapError::RetireStage)?;
    if let Err(e) = ready_dir.rename_to(&staged_name, &dest_dir, &dest_name) {
        dest_dir.unlink_entry(&bak_name).ok();
        return Err(SwapError::RetireStage(format!(
            "could not move staged AppImage into place: {e}"
        )));
    }
    dest_dir.sync().ok();
    ready_dir.sync().ok();
    Ok(SwapRecord {
        dest_dir,
        ready_dir,
        dest_name,
        staged_name,
        method: "copy_backup_renameat",
        rollback: RollbackKind::SiblingBackup { bak_name },
        displaced_dir: None,
        _lock: install_lock,
    })
}

#[allow(clippy::too_many_arguments)]
fn swap_cross_device(
    mut staged_file: File,
    dest_dir: VerifiedDir,
    ready_dir: VerifiedDir,
    dest_file_name: &OsStr,
    dest_name: CString,
    staged_name: CString,
    target_mode: u32,
    expected_sha256: &str,
    install_lock: crate::tx::InstallLock,
    digest: &dyn DigestProvider,
) -> Result<SwapRecord, SwapError> {
    let tmp_str = format!(
        ".{}.update-{}-xdev.tmp",
        dest_file_name.to_string_lossy(),
        std::process::id()
    );
    let tmp_name = dirfd::entry_name_cstring(OsStr::new(&tmp_str), "xdev sibling temp")
        .map_err(SwapError::RetireStage)?;
    dest_dir.unlink_entry(&tmp_name).ok();
    let mut dst = dest_dir.create_new_file(&tmp_name, 0o600).map_err(|e| {
        SwapError::RetireStage(format!("could not create cross-device sibling temp: {e}"))
    })?;

    let copy_res = (|| -> Result<(), SwapError> {
        let mut hasher = digest.sha256().map_err(|e| {
            SwapError::Verification(format!("could not initialize SHA-256 hasher: {e}"))
        })?;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = staged_file.read(&mut buf).map_err(|e| {
                SwapError::RetireStage(format!("could not read staged AppImage: {e}"))
            })?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            dst.write_all(&buf[..n]).map_err(|e| {
                SwapError::RetireStage(format!("could not write sibling temp: {e}"))
            })?;
        }
        let actual = finish_sha256(hasher).map_err(|e| {
            SwapError::Verification(format!("staged AppImage SHA-256 failed: {e}"))
        })?;
        if !encode_hex(&actual).eq_ignore_ascii_case(expected_sha256) {
            return Err(SwapError::Verification(
                "staged AppImage SHA-256 mismatch during cross-device swap".into(),
            ));
        }
        dst.set_permissions(fs::Permissions::from_mode(target_mode))
            .map_err(|e| SwapError::RetireStage(format!("could not chmod sibling temp: {e}")))?;
        dst.sync_data()
            .map_err(|e| SwapError::RetireStage(format!("could not sync sibling temp: {e}")))?;
        Ok(())
    })();
    drop(dst);
    if let Err(e) = copy_res {
        dest_dir.unlink_entry(&tmp_name).ok();
        return Err(e);
    }

    let exchange_ok = fault_custom(FAULT_SWAP_EXCHANGE).is_none()
        && dest_dir
            .exchange_with(&tmp_name, &dest_dir, &dest_name)
            .is_ok();
    if exchange_ok {
        dest_dir.sync().ok();
        return Ok(SwapRecord {
            dest_dir,
            ready_dir,
            dest_name,
            staged_name,
            method: "xdev_sibling_exchange",
            rollback: RollbackKind::SiblingBackup { bak_name: tmp_name },
            displaced_dir: None,
            _lock: install_lock,
        });
    }

    let bak_str = format!(
        ".{}.rollback-{}.bak",
        dest_file_name.to_string_lossy(),
        std::process::id()
    );
    let bak_name = dirfd::entry_name_cstring(OsStr::new(&bak_str), "xdev rollback name")
        .map_err(SwapError::RetireStage)?;
    dest_dir.unlink_entry(&bak_name).ok();
    let backup_via_link = fault_custom(FAULT_SWAP_HARDLINK_BACKUP).is_none()
        && dest_dir.link_to(&dest_name, &dest_dir, &bak_name).is_ok();
    if !backup_via_link
        && let Err(e) = copy_dest_backup(&dest_dir, &dest_name, &bak_name, target_mode)
    {
        dest_dir.unlink_entry(&tmp_name).ok();
        return Err(SwapError::RetireStage(e));
    }
    if let Err(e) = dest_dir.rename_entry(&tmp_name, &dest_name) {
        dest_dir.unlink_entry(&bak_name).ok();
        dest_dir.unlink_entry(&tmp_name).ok();
        return Err(SwapError::RetireStage(format!(
            "could not move sibling temp into place: {e}"
        )));
    }
    dest_dir.sync().ok();
    Ok(SwapRecord {
        dest_dir,
        ready_dir,
        dest_name,
        staged_name,
        method: if backup_via_link {
            "xdev_linkat_renameat"
        } else {
            "xdev_copy_backup_renameat"
        },
        rollback: RollbackKind::SiblingBackup { bak_name },
        displaced_dir: None,
        _lock: install_lock,
    })
}
