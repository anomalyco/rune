//! File-only macOS `.app` bundle swap, commit, and rollback primitives.
//!
//! Contains zero `AppKit`, `Foundation`, `CoreServices`, or `LSRegisterURL` calls so both
//! `tx::macos` (unprivileged) and the opt-in `rune-update-helper` root `LaunchDaemon` share the
//! exact same `renamex_np(RENAME_SWAP)` and directory-cleanup logic without linking UI frameworks.

use std::ffi::CString;
#[cfg(feature = "macos-privileged-core")]
use std::fs::File;
use std::io;
#[cfg(feature = "macos-privileged-core")]
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
#[cfg(feature = "macos-privileged-core")]
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
#[cfg(feature = "local-tx")]
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::UpdateError;

/// Custom fault site name firing before restoring the displaced bundle in rollback.
#[cfg(any(feature = "local-tx", test, feature = "test-hooks"))]
pub const FAULT_ROLLBACK_RENAME: &str = "rollback_rename";

#[cfg(feature = "local-tx")]
static SWAP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Allocates a monotonic process-local sequence number for swap sibling directories.
#[cfg(feature = "local-tx")]
pub fn next_swap_seq() -> u64 {
    SWAP_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Atomically exchanges two filesystem paths on the same volume via `renamex_np(RENAME_SWAP)`.
#[allow(unsafe_code)]
pub fn renamex_swap(from: &Path, to: &Path) -> io::Result<()> {
    let from_c = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source path contains NUL"))?;
    let to_c = CString::new(to.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination path contains NUL")
    })?;
    // SAFETY: `from_c` and `to_c` are valid NUL-terminated POSIX paths for the syscall duration.
    if unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Returns `true` when `err` indicates the volume does not support `renamex_np(RENAME_SWAP)`.
pub fn is_swap_unsupported(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS)
    )
}

/// Opens an existing directory read-only with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` and verifies
/// `fstat` matches `lstat` so a symlink swap cannot substitute another directory.
#[cfg(feature = "macos-privileged-core")]
#[allow(unsafe_code)]
pub fn open_dir_nofollow(path: &Path) -> io::Result<(File, (u64, u64))> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "directory path contains NUL"))?;
    let raw_fd = retry_libc_eintr(|| {
        // SAFETY: `c_path` is a valid NUL-terminated path opened read-only as a directory.
        unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        }
    })?;
    // SAFETY: `raw_fd >= 0` was freshly returned by `open(2)` and is uniquely owned here.
    let file = File::from(unsafe { OwnedFd::from_raw_fd(raw_fd) });
    let fd_meta = retry_io_eintr(|| file.metadata())?;
    let path_meta = retry_io_eintr(|| std::fs::symlink_metadata(path))?;
    if !fd_meta.is_dir()
        || !path_meta.file_type().is_dir()
        || fd_meta.dev() != path_meta.dev()
        || fd_meta.ino() != path_meta.ino()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "directory inode mismatch or symlink detected",
        ));
    }
    Ok((file, (fd_meta.dev(), fd_meta.ino())))
}

/// Acquires a non-blocking exclusive `flock(2)` (`LOCK_EX | LOCK_NB`) on an open directory file.
#[cfg(feature = "macos-privileged-core")]
#[allow(unsafe_code)]
pub fn flock_exclusive_nonblocking(file: &File) -> io::Result<()> {
    // SAFETY: `file` owns a live descriptor passed to `flock(2)`.
    retry_libc_eintr(|| unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) })
        .map(|_| ())
}

/// Removes the displaced backup bundle without invoking Launch Services (`LSRegisterURL`).
pub fn commit_files(backup_path: &Path) -> Result<(), UpdateError> {
    if !backup_path.as_os_str().is_empty() && std::fs::symlink_metadata(backup_path).is_ok() {
        std::fs::remove_dir_all(backup_path).map_err(|e| {
            UpdateError::io(format!(
                "could not remove displaced bundle {}: {e}",
                backup_path.display()
            ))
        })?;
    }
    Ok(())
}

#[cfg(any(test, feature = "test-hooks"))]
fn check_rollback_fault() -> Option<io::Error> {
    use crate::fault::{FaultAction, FaultSite, check_site};

    if let Some(FaultAction::Fail(msg)) = check_site(&FaultSite::RollbackFail) {
        return Some(io::Error::other(msg));
    }
    if let Some(FaultAction::Fail(msg)) =
        check_site(&FaultSite::Custom(FAULT_ROLLBACK_RENAME.to_owned()))
    {
        if msg.contains("ENOTSUP") {
            return Some(io::Error::from_raw_os_error(libc::ENOTSUP));
        }
        return Some(io::Error::other(msg));
    }
    None
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn check_rollback_fault() -> Option<io::Error> {
    None
}

/// Reverses an uncommitted swap strictly via `renamex_np(RENAME_SWAP)` without calling
/// `LSRegisterURL` or spawning external tools, then removes the displaced failed bundle.
pub fn rollback_swap_strict(live_path: &Path, backup_path: &Path) -> Result<(), UpdateError> {
    if let Some(err) = check_rollback_fault() {
        return Err(UpdateError::handoff(format!("rollback swap failed: {err}")));
    }
    renamex_swap(backup_path, live_path)
        .map_err(|e| UpdateError::handoff(format!("rollback swap failed: {e}")))?;
    std::fs::remove_dir_all(backup_path).ok();
    Ok(())
}

/// Reverses an uncommitted swap without invoking Launch Services (`LSRegisterURL`).
///
/// Uses `renamex_np(RENAME_SWAP)` first and falls back to a 3-step sibling rename via `move_fn`
/// only when the volume reports `RENAME_SWAP` is unsupported. Returns `Ok(true)` when a previous
/// bundle was restored (so unprivileged callers can refresh Launch Services) and `Ok(false)` when
/// a fresh install was removed.
#[cfg(feature = "local-tx")]
pub fn rollback_files(
    live_path: &Path,
    backup_path: &Path,
    mut move_fn: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<bool, UpdateError> {
    let fault_err = check_rollback_fault();
    if let Some(ref err) = fault_err
        && !is_swap_unsupported(err)
    {
        return Err(UpdateError::handoff(format!("rollback swap failed: {err}")));
    }

    if backup_path.as_os_str().is_empty() {
        if std::fs::symlink_metadata(live_path).is_ok() {
            std::fs::remove_dir_all(live_path).map_err(|e| {
                UpdateError::handoff(format!("rollback could not remove fresh bundle: {e}"))
            })?;
        }
        return Ok(false);
    }

    let swap_res = match fault_err {
        Some(err) => Err(err),
        None => renamex_swap(backup_path, live_path),
    };

    match swap_res {
        Ok(()) => {
            std::fs::remove_dir_all(backup_path).ok();
            Ok(true)
        }
        Err(e) if is_swap_unsupported(&e) => {
            let parent = live_path
                .parent()
                .ok_or_else(|| UpdateError::handoff("app bundle has no parent directory"))?;
            let name = live_path
                .file_name()
                .ok_or_else(|| UpdateError::handoff("app bundle has no file name"))?
                .to_string_lossy();
            let seq = next_swap_seq();
            let failed = parent.join(format!(".{name}.failed-{}-{seq}", std::process::id()));
            move_fn(live_path, &failed).map_err(|err| {
                UpdateError::handoff(format!(
                    "rollback could not move failed bundle aside: {err}"
                ))
            })?;
            if let Err(err) = move_fn(backup_path, live_path) {
                let mut msg = format!("rollback could not restore previous bundle: {err}");
                if let Err(reput_err) = move_fn(&failed, live_path) {
                    msg.push_str(&format!(
                        "; failed to put {} back at {}: {reput_err}",
                        failed.display(),
                        live_path.display()
                    ));
                }
                return Err(UpdateError::handoff(msg));
            }
            std::fs::remove_dir_all(&failed).ok();
            Ok(true)
        }
        Err(e) => Err(UpdateError::handoff(format!("rollback swap failed: {e}"))),
    }
}

pub(crate) fn retry_io_eintr<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match op() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

pub(crate) fn retry_libc_eintr(mut op: impl FnMut() -> libc::c_int) -> io::Result<libc::c_int> {
    loop {
        let rc = op();
        if rc >= 0 {
            return Ok(rc);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(err);
    }
}
