//! Persistent sibling install lock (`.{live_name}.install.lock`) protecting bundle swaps against
//! concurrent updaters or CLI installs.
//!
//! The lock file is **never unlinked** on drop: unlinking an advisory `flock` file would let a
//! second process create and lock a different inode while the first holder still owns the old one.

use std::fs::File;
use std::path::{Path, PathBuf};

use crate::model::UpdateError;

/// Exclusive OS file lock on `.{live_name}.install.lock`. Releasing drops the file handle without
/// unlinking the lock file.
#[derive(Debug)]
pub struct InstallLock {
    path: PathBuf,
    _file: File,
}

impl InstallLock {
    /// Computes the persistent sibling lock path `.{live_name}.install.lock` beside `live_path`.
    pub fn lock_path_for(live_path: &Path) -> Result<PathBuf, UpdateError> {
        let parent = live_path.parent().ok_or_else(|| {
            UpdateError::io(format!(
                "install target {} has no parent directory",
                live_path.display()
            ))
        })?;
        let live_name = live_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                UpdateError::io(format!(
                    "install target {} has no valid filename",
                    live_path.display()
                ))
            })?;
        Ok(parent.join(format!(".{live_name}.install.lock")))
    }

    /// Acquires an exclusive advisory/mandatory lock on `.{live_name}.install.lock`.
    pub fn acquire(live_path: &Path, blocking: bool) -> Result<Self, UpdateError> {
        let path = Self::lock_path_for(live_path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                UpdateError::io(format!(
                    "creating lock parent directory {}: {e}",
                    parent.display()
                ))
            })?;
        }
        let file = acquire_os(&path, blocking)?;
        Ok(Self { path, _file: file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(target_os = "linux")]
fn acquire_os(path: &Path, blocking: bool) -> Result<File, UpdateError> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

    use rustix::fs::{FlockOperation, flock};

    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| UpdateError::io(format!("opening install lock {}: {e}", path.display())))?;

    let op = if blocking {
        FlockOperation::LockExclusive
    } else {
        FlockOperation::NonBlockingLockExclusive
    };
    flock(&file, op).map_err(|e| {
        UpdateError::handoff(format!("acquiring install lock {}: {e}", path.display()))
    })?;

    let fd_meta = file
        .metadata()
        .map_err(|e| UpdateError::io(format!("fstat install lock {}: {e}", path.display())))?;
    let path_meta = std::fs::symlink_metadata(path)
        .map_err(|e| UpdateError::io(format!("lstat install lock {}: {e}", path.display())))?;
    if !path_meta.file_type().is_file()
        || fd_meta.dev() != path_meta.dev()
        || fd_meta.ino() != path_meta.ino()
    {
        return Err(UpdateError::verification(format!(
            "install lock inode mismatch or symlink detected at {}",
            path.display()
        )));
    }
    Ok(file)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn acquire_os(path: &Path, blocking: bool) -> Result<File, UpdateError> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| UpdateError::io(format!("opening install lock {}: {e}", path.display())))?;

    let op = if blocking {
        libc::LOCK_EX
    } else {
        libc::LOCK_EX | libc::LOCK_NB
    };
    // SAFETY: `file.as_raw_fd()` is a live open file descriptor owned by `file`.
    let rc = unsafe { libc::flock(file.as_raw_fd(), op) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(UpdateError::handoff(format!(
            "acquiring install lock {}: {err}",
            path.display()
        )));
    }

    let fd_meta = file
        .metadata()
        .map_err(|e| UpdateError::io(format!("fstat install lock {}: {e}", path.display())))?;
    let path_meta = std::fs::symlink_metadata(path)
        .map_err(|e| UpdateError::io(format!("lstat install lock {}: {e}", path.display())))?;
    if !path_meta.file_type().is_file()
        || fd_meta.dev() != path_meta.dev()
        || fd_meta.ino() != path_meta.ino()
    {
        return Err(UpdateError::verification(format!(
            "install lock inode mismatch or symlink detected at {}",
            path.display()
        )));
    }
    Ok(file)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn acquire_os(path: &Path, blocking: bool) -> Result<File, UpdateError> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
        LockFileEx,
    };

    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| UpdateError::io(format!("opening install lock {}: {e}", path.display())))?;

    let flags = if blocking {
        LOCKFILE_EXCLUSIVE_LOCK
    } else {
        LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY
    };
    // SAFETY: A zeroed `OVERLAPPED` targets byte offset 0 with no event handle, which is a
    // valid all-zeros representation for synchronous `LockFileEx`.
    let mut overlapped: windows_sys::Win32::System::IO::OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: `file` owns a live OS handle for the duration of the synchronous `LockFileEx`
    // call, and `overlapped` points to valid initialized stack storage.
    let ok = unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &mut overlapped) };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(UpdateError::handoff(format!(
            "acquiring install lock {}: {err}",
            path.display()
        )));
    }
    Ok(file)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn acquire_os(path: &Path, _blocking: bool) -> Result<File, UpdateError> {
    let _ = path;
    Err(UpdateError::unsupported(
        "InstallLock is unsupported on this OS",
    ))
}
