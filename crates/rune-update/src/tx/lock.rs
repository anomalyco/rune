//! Persistent install lock protecting bundle swaps against concurrent updaters or CLI installs.
//!
//! The lock file is **never unlinked** on drop: unlinking an advisory `flock` file would let a
//! second process create and lock a different inode while the first holder still owns the old one.
//!
//! On Unix, new lock files are created with mode `0o644` (never `0o600` and never world-writable).
//! If `open(O_RDWR)` fails with `EACCES` on a lock file created by another admin or group user,
//! acquisition falls back to opening the existing regular non-symlink file `O_RDONLY | O_NOFOLLOW |
//! O_CLOEXEC`, locking via `flock(LOCK_EX)` (which succeeds on read-only descriptors on both Linux
//! and macOS/BSD), and verifying `fstat == lstat` (`dev`, `ino`, regular file). All restartable
//! Unix syscalls (`open`, `openat`, `flock`, `fstat`, `lstat`, `fstatat`) retry `EINTR` while
//! preserving non-blocking `EWOULDBLOCK`/`EAGAIN` contention errors.

use std::fs::File;
use std::path::{Path, PathBuf};

use crate::model::UpdateError;

/// Exclusive OS file lock. Releasing drops the file handle without unlinking the lock file.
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

    /// Acquires an exclusive lock on `dir/<file_name>` (for example `<updates_dir>/install.lock`),
    /// keeping installation parent directories such as `/Applications` free of lock dotfiles.
    pub fn acquire_in_dir(
        dir: &Path,
        file_name: &str,
        blocking: bool,
    ) -> Result<Self, UpdateError> {
        if file_name.is_empty()
            || file_name == "."
            || file_name == ".."
            || file_name.contains(['/', '\\', '\0'])
        {
            return Err(UpdateError::format(format!(
                "invalid install lock filename: {file_name:?}"
            )));
        }
        std::fs::create_dir_all(dir).map_err(|e| {
            UpdateError::io(format!("creating lock directory {}: {e}", dir.display()))
        })?;
        let path = dir.join(file_name);
        let file = acquire_os(&path, blocking)?;
        Ok(Self { path, _file: file })
    }

    /// Acquires an exclusive lock relative to an already-pinned directory file descriptor via
    /// `openat(dir, lock_name, O_NOFOLLOW | O_CLOEXEC)` and verifies
    /// `fstat(lock_fd) == fstatat(dir_fd, lock_name, AT_SYMLINK_NOFOLLOW)` with zero path TOCTOU.
    #[cfg(unix)]
    pub fn acquire_at(
        dir: &File,
        lock_name: &std::ffi::CStr,
        blocking: bool,
    ) -> Result<Self, UpdateError> {
        let bytes = lock_name.to_bytes();
        if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
            return Err(UpdateError::format(format!(
                "invalid directory-relative lock name: {:?}",
                lock_name.to_string_lossy()
            )));
        }
        let file = acquire_at_os(dir, lock_name, blocking)?;
        Ok(Self {
            path: PathBuf::from(lock_name.to_string_lossy().into_owned()),
            _file: file,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(unix)]
fn retry_io_eintr<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    loop {
        match op() {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

#[cfg(unix)]
fn open_unix_lock(path: &Path) -> Result<File, UpdateError> {
    use std::io::ErrorKind;
    use std::os::unix::fs::OpenOptionsExt as _;

    match retry_io_eintr(|| {
        std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o644)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
    }) {
        Ok(file) => Ok(file),
        Err(err) if err.kind() == ErrorKind::PermissionDenied => retry_io_eintr(|| {
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(path)
        })
        .map_err(|ro_err| {
            UpdateError::io(format!(
                "opening install lock {} (rw: {err}; ro fallback: {ro_err})",
                path.display()
            ))
        }),
        Err(err) => Err(UpdateError::io(format!(
            "opening install lock {}: {err}",
            path.display()
        ))),
    }
}

#[cfg(target_os = "linux")]
fn retry_rustix_eintr<T>(mut op: impl FnMut() -> rustix::io::Result<T>) -> rustix::io::Result<T> {
    loop {
        match op() {
            Err(rustix::io::Errno::INTR) => continue,
            other => return other,
        }
    }
}

#[cfg(target_os = "linux")]
fn acquire_os(path: &Path, blocking: bool) -> Result<File, UpdateError> {
    use std::os::unix::fs::MetadataExt as _;

    use rustix::fs::{FlockOperation, flock};

    let file = open_unix_lock(path)?;
    let op = if blocking {
        FlockOperation::LockExclusive
    } else {
        FlockOperation::NonBlockingLockExclusive
    };
    retry_rustix_eintr(|| flock(&file, op)).map_err(|e| {
        UpdateError::handoff(format!("acquiring install lock {}: {e}", path.display()))
    })?;

    let fd_meta = retry_io_eintr(|| file.metadata())
        .map_err(|e| UpdateError::io(format!("fstat install lock {}: {e}", path.display())))?;
    let path_meta = retry_io_eintr(|| std::fs::symlink_metadata(path))
        .map_err(|e| UpdateError::io(format!("lstat install lock {}: {e}", path.display())))?;
    if !fd_meta.is_file()
        || !path_meta.file_type().is_file()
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

#[cfg(target_os = "linux")]
fn acquire_at_os(
    dir: &File,
    lock_name: &std::ffi::CStr,
    blocking: bool,
) -> Result<File, UpdateError> {
    use rustix::fs::{
        AtFlags, FileType, FlockOperation, Mode, OFlags, flock, fstat, openat, statat,
    };
    use rustix::io::Errno;

    let rw_flags = OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mode = Mode::from_raw_mode(0o644);
    let owned = match retry_rustix_eintr(|| openat(dir, lock_name, rw_flags, mode)) {
        Ok(fd) => fd,
        Err(Errno::ACCESS) => {
            let ro_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            retry_rustix_eintr(|| openat(dir, lock_name, ro_flags, Mode::empty())).map_err(|e| {
                UpdateError::io(format!(
                    "openat(O_RDONLY) install lock {:?}: {e}",
                    lock_name.to_string_lossy()
                ))
            })?
        }
        Err(e) => {
            return Err(UpdateError::io(format!(
                "openat install lock {:?}: {e}",
                lock_name.to_string_lossy()
            )));
        }
    };
    let file = File::from(owned);
    let op = if blocking {
        FlockOperation::LockExclusive
    } else {
        FlockOperation::NonBlockingLockExclusive
    };
    retry_rustix_eintr(|| flock(&file, op)).map_err(|e| {
        UpdateError::handoff(format!(
            "acquiring install lock {:?}: {e}",
            lock_name.to_string_lossy()
        ))
    })?;

    let fd_st = retry_rustix_eintr(|| fstat(&file)).map_err(|e| {
        UpdateError::io(format!(
            "fstat install lock {:?}: {e}",
            lock_name.to_string_lossy()
        ))
    })?;
    let at_st =
        retry_rustix_eintr(|| statat(dir, lock_name, AtFlags::SYMLINK_NOFOLLOW)).map_err(|e| {
            UpdateError::io(format!(
                "fstatat install lock {:?}: {e}",
                lock_name.to_string_lossy()
            ))
        })?;
    let fd_is_reg = FileType::from_raw_mode(fd_st.st_mode) == FileType::RegularFile;
    let at_is_reg = FileType::from_raw_mode(at_st.st_mode) == FileType::RegularFile;
    if !fd_is_reg || !at_is_reg || fd_st.st_dev != at_st.st_dev || fd_st.st_ino != at_st.st_ino {
        return Err(UpdateError::verification(format!(
            "install lock inode mismatch or symlink detected at {:?}",
            lock_name.to_string_lossy()
        )));
    }
    Ok(file)
}

#[cfg(target_os = "macos")]
fn retry_libc_eintr(mut op: impl FnMut() -> libc::c_int) -> std::io::Result<libc::c_int> {
    loop {
        let rc = op();
        if rc >= 0 {
            return Ok(rc);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(err);
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn acquire_os(path: &Path, blocking: bool) -> Result<File, UpdateError> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::MetadataExt as _;

    let file = open_unix_lock(path)?;
    let op = if blocking {
        libc::LOCK_EX
    } else {
        libc::LOCK_EX | libc::LOCK_NB
    };
    // SAFETY: `file.as_raw_fd()` is a live open file descriptor owned by `file`.
    retry_libc_eintr(|| unsafe { libc::flock(file.as_raw_fd(), op) }).map_err(|err| {
        UpdateError::handoff(format!("acquiring install lock {}: {err}", path.display()))
    })?;

    let fd_meta = retry_io_eintr(|| file.metadata())
        .map_err(|e| UpdateError::io(format!("fstat install lock {}: {e}", path.display())))?;
    let path_meta = retry_io_eintr(|| std::fs::symlink_metadata(path))
        .map_err(|e| UpdateError::io(format!("lstat install lock {}: {e}", path.display())))?;
    if !fd_meta.is_file()
        || !path_meta.file_type().is_file()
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
fn acquire_at_os(
    dir: &File,
    lock_name: &std::ffi::CStr,
    blocking: bool,
) -> Result<File, UpdateError> {
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};

    let dir_fd = dir.as_raw_fd();
    // SAFETY: `dir_fd` is a live directory fd owned by `dir`, and `lock_name` is a valid NUL-terminated C string.
    let raw_fd = match retry_libc_eintr(|| unsafe {
        libc::openat(
            dir_fd,
            lock_name.as_ptr(),
            libc::O_CREAT | libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o644 as libc::c_uint,
        )
    }) {
        Ok(fd) => fd,
        Err(err) if err.raw_os_error() == Some(libc::EACCES) => {
            // SAFETY: Same live `dir_fd` and valid `lock_name`; read-only fallback for multi-admin `flock`.
            retry_libc_eintr(|| unsafe {
                libc::openat(
                    dir_fd,
                    lock_name.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    0 as libc::c_uint,
                )
            })
            .map_err(|ro_err| {
                UpdateError::io(format!(
                    "openat(O_RDONLY) install lock {:?}: {ro_err}",
                    lock_name.to_string_lossy()
                ))
            })?
        }
        Err(err) => {
            return Err(UpdateError::io(format!(
                "openat install lock {:?}: {err}",
                lock_name.to_string_lossy()
            )));
        }
    };
    // SAFETY: `raw_fd >= 0` was freshly returned by `openat` and is not owned anywhere else.
    let file = File::from(unsafe { OwnedFd::from_raw_fd(raw_fd) });
    let op = if blocking {
        libc::LOCK_EX
    } else {
        libc::LOCK_EX | libc::LOCK_NB
    };
    // SAFETY: `file` owns the live file descriptor passed to `flock`.
    retry_libc_eintr(|| unsafe { libc::flock(file.as_raw_fd(), op) }).map_err(|err| {
        UpdateError::handoff(format!(
            "acquiring install lock {:?}: {err}",
            lock_name.to_string_lossy()
        ))
    })?;
    // SAFETY: `libc::stat` is a plain C struct initialized by `fstat`/`fstatat`.
    let mut fd_st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `file` owns a live fd and `fd_st` is valid writable storage.
    retry_libc_eintr(|| unsafe { libc::fstat(file.as_raw_fd(), &mut fd_st) }).map_err(|err| {
        UpdateError::io(format!(
            "fstat install lock {:?}: {err}",
            lock_name.to_string_lossy()
        ))
    })?;
    // SAFETY: `libc::stat` is a plain C struct initialized by `fstatat`.
    let mut at_st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir_fd` is live, `lock_name` is a valid C string, and `at_st` is writable.
    retry_libc_eintr(|| unsafe {
        libc::fstatat(
            dir_fd,
            lock_name.as_ptr(),
            &mut at_st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })
    .map_err(|err| {
        UpdateError::io(format!(
            "fstatat install lock {:?}: {err}",
            lock_name.to_string_lossy()
        ))
    })?;
    let fd_is_reg = (fd_st.st_mode & libc::S_IFMT) == libc::S_IFREG;
    let at_is_reg = (at_st.st_mode & libc::S_IFMT) == libc::S_IFREG;
    if !fd_is_reg || !at_is_reg || fd_st.st_dev != at_st.st_dev || fd_st.st_ino != at_st.st_ino {
        return Err(UpdateError::verification(format!(
            "install lock inode mismatch or symlink detected at {:?}",
            lock_name.to_string_lossy()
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
