//! Narrow Linux `libc` filesystem and process syscall wrappers for `tx` and `linux`.
//!
//! Isolates every `unsafe` `libc` call behind safe `OwnedFd` / `BorrowedFd` / `io::Result`
//! helpers so callers across `src/tx/linux.rs` and `src/linux/*.rs` keep `#![forbid(unsafe_code)]`.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::{AsRawFd as _, BorrowedFd, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(all(
    target_pointer_width = "32",
    any(target_env = "gnu", target_env = "uclibc")
))]
mod lfs {
    pub(crate) type Stat = libc::stat64;
    #[cfg(feature = "in-app")]
    pub(super) type StatVfs = libc::statvfs64;
    #[cfg(feature = "in-app")]
    pub(super) type Off = libc::off64_t;
    pub(super) use libc::{fstatat64 as fstatat, open64 as open, openat64 as openat};
    #[cfg(feature = "in-app")]
    pub(super) use libc::{
        fstat64 as fstat, fstatvfs64 as fstatvfs, posix_fadvise64 as posix_fadvise,
        statvfs64 as statvfs,
    };
}

#[cfg(not(all(
    target_pointer_width = "32",
    any(target_env = "gnu", target_env = "uclibc")
)))]
mod lfs {
    pub(crate) type Stat = libc::stat;
    #[cfg(feature = "in-app")]
    pub(super) type StatVfs = libc::statvfs;
    #[cfg(feature = "in-app")]
    pub(super) type Off = libc::off_t;
    pub(super) use libc::{fstatat, open, openat};
    #[cfg(feature = "in-app")]
    pub(super) use libc::{fstat, fstatvfs, posix_fadvise, statvfs};
}

pub(crate) use self::lfs::Stat;

fn path_to_cstring(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains interior NUL byte"))
}

fn check_int(rc: libc::c_int) -> io::Result<libc::c_int> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

fn check_long(rc: libc::c_long) -> io::Result<libc::c_long> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

fn retry_eintr<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match op() {
            Err(err) if err.raw_os_error() == Some(libc::EINTR) => continue,
            other => return other,
        }
    }
}

#[inline]
pub(crate) const fn is_regular(mode: libc::mode_t) -> bool {
    (mode & libc::S_IFMT) == libc::S_IFREG
}

#[inline]
pub(crate) const fn is_dir(mode: libc::mode_t) -> bool {
    (mode & libc::S_IFMT) == libc::S_IFDIR
}

/// Opens `path` with `flags` and `mode` (`0` when not creating), retrying on `EINTR`.
pub(crate) fn open(path: &Path, flags: libc::c_int, mode: libc::c_uint) -> io::Result<OwnedFd> {
    let cpath = path_to_cstring(path)?;
    let raw = retry_eintr(|| {
        // SAFETY: `cpath` is a valid NUL-terminated path; `mode` is passed as `c_uint` for the
        // variadic `open(2)` mode parameter and ignored when `O_CREAT`/`O_TMPFILE` is unset.
        check_int(unsafe { lfs::open(cpath.as_ptr(), flags, mode) })
    })?;
    // SAFETY: `raw >= 0` is a freshly opened, uniquely owned file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

/// Opens `name` relative to directory descriptor `dir`, retrying on `EINTR`.
pub(crate) fn openat(
    dir: BorrowedFd<'_>,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::c_uint,
) -> io::Result<OwnedFd> {
    let raw = retry_eintr(|| {
        // SAFETY: `dir` is a live borrowed descriptor and `name` is a valid NUL-terminated C
        // string; `mode` is passed as `c_uint` for variadic `openat(2)`.
        check_int(unsafe { lfs::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) })
    })?;
    // SAFETY: `raw >= 0` is a freshly opened, uniquely owned file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

/// Calls `fstatat(dir, name, ..., AT_SYMLINK_NOFOLLOW)`.
pub(crate) fn fstatat_nofollow(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<Stat> {
    // SAFETY: `Stat` is a plain C struct initialized on success by `fstatat(2)`.
    let mut st: Stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` is a live descriptor, `name` is a valid C string, and `st` is writable.
    check_int(unsafe {
        lfs::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })?;
    Ok(st)
}

/// Calls `renameat(old_dir, old_name, new_dir, new_name)`.
pub(crate) fn renameat(
    old_dir: BorrowedFd<'_>,
    old_name: &CStr,
    new_dir: BorrowedFd<'_>,
    new_name: &CStr,
) -> io::Result<()> {
    // SAFETY: Both directory descriptors are live and both names are valid C strings.
    check_int(unsafe {
        libc::renameat(
            old_dir.as_raw_fd(),
            old_name.as_ptr(),
            new_dir.as_raw_fd(),
            new_name.as_ptr(),
        )
    })?;
    Ok(())
}

/// Atomically exchanges two directory entries via `SYS_renameat2(..., RENAME_EXCHANGE)`.
///
/// Uses `syscall(SYS_renameat2, ...)` rather than `libc::renameat2` to avoid requiring glibc 2.28+.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn renameat_exchange(
    old_dir: BorrowedFd<'_>,
    old_name: &CStr,
    new_dir: BorrowedFd<'_>,
    new_name: &CStr,
) -> io::Result<()> {
    // SAFETY: `SYS_renameat2` takes `(olddirfd, oldpath, newdirfd, newpath, flags)`. Both
    // descriptors are live and both names are valid C strings; `RENAME_EXCHANGE` is widened to
    // `c_ulong` to match the kernel register/stack slot width on variadic `syscall(2)`.
    check_long(unsafe {
        libc::syscall(
            libc::SYS_renameat2 as libc::c_long,
            old_dir.as_raw_fd(),
            old_name.as_ptr(),
            new_dir.as_raw_fd(),
            new_name.as_ptr(),
            libc::RENAME_EXCHANGE as libc::c_ulong,
        )
    })?;
    Ok(())
}

/// Calls `linkat(old_dir, old_name, new_dir, new_name, 0)`.
pub(crate) fn linkat(
    old_dir: BorrowedFd<'_>,
    old_name: &CStr,
    new_dir: BorrowedFd<'_>,
    new_name: &CStr,
) -> io::Result<()> {
    // SAFETY: Both directory descriptors are live and both names are valid C strings.
    check_int(unsafe {
        libc::linkat(
            old_dir.as_raw_fd(),
            old_name.as_ptr(),
            new_dir.as_raw_fd(),
            new_name.as_ptr(),
            0,
        )
    })?;
    Ok(())
}

/// Calls `unlinkat(dir, name, 0)`.
pub(crate) fn unlinkat(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
    // SAFETY: `dir` is a live descriptor and `name` is a valid C string.
    check_int(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) })?;
    Ok(())
}

/// Calls `fsync(fd)`, retrying on `EINTR`.
pub(crate) fn fsync(fd: BorrowedFd<'_>) -> io::Result<()> {
    retry_eintr(|| {
        // SAFETY: `fd` is a live borrowed descriptor.
        check_int(unsafe { libc::fsync(fd.as_raw_fd()) })
    })?;
    Ok(())
}

/// Calls `fstat(fd)`.
#[cfg(feature = "in-app")]
pub(crate) fn fstat(fd: BorrowedFd<'_>) -> io::Result<Stat> {
    // SAFETY: `Stat` is a plain C struct initialized on success by `fstat(2)`.
    let mut st: Stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is a live borrowed descriptor and `st` is writable.
    check_int(unsafe { lfs::fstat(fd.as_raw_fd(), &mut st) })?;
    Ok(st)
}

/// Calls `fchmod(fd, mode)`.
#[cfg(feature = "in-app")]
pub(crate) fn fchmod(fd: BorrowedFd<'_>, mode: libc::mode_t) -> io::Result<()> {
    // SAFETY: `fd` is a live borrowed descriptor.
    check_int(unsafe { libc::fchmod(fd.as_raw_fd(), mode) })?;
    Ok(())
}

/// Calls `mkdirat(dir, name, mode)`.
#[cfg(feature = "in-app")]
pub(crate) fn mkdirat(dir: BorrowedFd<'_>, name: &CStr, mode: libc::mode_t) -> io::Result<()> {
    // SAFETY: `dir` is a live descriptor and `name` is a valid C string.
    check_int(unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), mode) })?;
    Ok(())
}

/// Calls `ioctl(dst, FICLONE, src)`, retrying on `EINTR`.
#[cfg(feature = "in-app")]
pub(crate) fn ioctl_ficlone(dst: BorrowedFd<'_>, src: BorrowedFd<'_>) -> io::Result<()> {
    let src_arg = std::ptr::without_provenance_mut::<libc::c_void>(src.as_raw_fd() as usize);
    retry_eintr(|| {
        // SAFETY: `dst` and `src` are live borrowed descriptors; Linux `FICLONE` accepts the
        // source file descriptor integer in the pointer-sized variadic argument slot read as
        // `void *` by glibc/musl `ioctl(2)`.
        check_int(unsafe { libc::ioctl(dst.as_raw_fd(), libc::FICLONE, src_arg) })
    })?;
    Ok(())
}

/// Calls `SYS_copy_file_range` with explicit offsets, retrying on `EINTR`.
///
/// Uses `syscall(SYS_copy_file_range, ...)` directly to avoid glibc 2.27+ symbol requirements and
/// glibc/musl `off64_t` vs `off_t` wrapper differences.
#[cfg(feature = "in-app")]
#[allow(clippy::unnecessary_cast)]
pub(crate) fn copy_file_range(
    src: BorrowedFd<'_>,
    in_off: &mut u64,
    dst: BorrowedFd<'_>,
    out_off: &mut u64,
    len: usize,
) -> io::Result<usize> {
    let mut off_in =
        libc::loff_t::try_from(*in_off).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    let mut off_out =
        libc::loff_t::try_from(*out_off).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    let copied = retry_eintr(|| {
        // SAFETY: `SYS_copy_file_range` takes `(fd_in, *mut loff_t, fd_out, *mut loff_t, len,
        // flags)`. Both descriptors are live, `off_in`/`off_out` point to valid writable `loff_t`
        // stack storage, and `flags` is `0` widened to `c_ulong`.
        check_long(unsafe {
            libc::syscall(
                libc::SYS_copy_file_range as libc::c_long,
                src.as_raw_fd(),
                &mut off_in,
                dst.as_raw_fd(),
                &mut off_out,
                len,
                0 as libc::c_ulong,
            )
        })
    })?;
    *in_off = off_in as u64;
    *out_off = off_out as u64;
    Ok(copied as usize)
}

/// Returns `true` when `statvfs(path)` succeeds and reports `ST_NOEXEC`.
#[cfg(feature = "in-app")]
pub(crate) fn statvfs_is_noexec(path: &Path) -> bool {
    let Ok(cpath) = path_to_cstring(path) else {
        return false;
    };
    // SAFETY: `lfs::StatVfs` is a plain C struct initialized on success by `statvfs(3)`.
    let mut st: lfs::StatVfs = unsafe { std::mem::zeroed() };
    // SAFETY: `cpath` is a valid NUL-terminated C string and `st` is writable.
    let rc = unsafe { lfs::statvfs(cpath.as_ptr(), &mut st) };
    rc == 0 && (st.f_flag & libc::ST_NOEXEC) != 0
}

/// Returns `true` when `fstatvfs(fd)` succeeds and reports `ST_NOEXEC`.
#[cfg(feature = "in-app")]
pub(crate) fn fstatvfs_is_noexec(fd: BorrowedFd<'_>) -> bool {
    // SAFETY: `lfs::StatVfs` is a plain C struct initialized on success by `fstatvfs(3)`.
    let mut st: lfs::StatVfs = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is a live borrowed descriptor and `st` is writable.
    let rc = unsafe { lfs::fstatvfs(fd.as_raw_fd(), &mut st) };
    rc == 0 && (st.f_flag & libc::ST_NOEXEC) != 0
}

/// Best-effort `posix_fadvise(fd, offset, len, POSIX_FADV_WILLNEED)`.
#[cfg(feature = "in-app")]
pub(crate) fn fadvise_willneed(fd: BorrowedFd<'_>, offset: u64, len: u64) {
    let (Ok(off), Ok(len)) = (lfs::Off::try_from(offset), lfs::Off::try_from(len)) else {
        return;
    };
    // SAFETY: `fd` is a live borrowed descriptor and `POSIX_FADV_WILLNEED` is a valid advice flag.
    let _ = unsafe { lfs::posix_fadvise(fd.as_raw_fd(), off, len, libc::POSIX_FADV_WILLNEED) };
}

/// Returns `true` when `access(path, X_OK)` succeeds.
#[cfg(feature = "in-app")]
pub(crate) fn access_exec_ok(path: &Path) -> bool {
    let Ok(cpath) = path_to_cstring(path) else {
        return false;
    };
    // SAFETY: `cpath` is a valid NUL-terminated C string and `X_OK` is a valid access mode.
    unsafe { libc::access(cpath.as_ptr(), libc::X_OK) == 0 }
}

/// Returns the calling process's effective UID (`geteuid(2)`).
#[cfg(feature = "in-app")]
pub(crate) fn geteuid() -> u32 {
    // SAFETY: `geteuid(2)` is always safe to call and never fails.
    unsafe { libc::geteuid() }
}

/// Returns the calling process's effective GID (`getegid(2)`).
#[cfg(feature = "in-app")]
pub(crate) fn getegid() -> u32 {
    // SAFETY: `getegid(2)` is always safe to call and never fails.
    unsafe { libc::getegid() }
}

/// Returns `true` when `pid <= 0` or `kill(pid, 0)` reports `ESRCH`.
#[cfg(feature = "in-app")]
pub(crate) fn pid_is_gone(pid: libc::pid_t) -> bool {
    if pid <= 0 {
        return true;
    }
    // SAFETY: `pid > 0` targets a single process ID with null signal `0` (existence check only).
    let rc = unsafe { libc::kill(pid, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Sends `SIGTERM` to a single positive process ID (`pid <= 0` is ignored).
#[cfg(feature = "in-app")]
pub(crate) fn kill_sigterm(pid: libc::pid_t) {
    if pid <= 0 {
        return;
    }
    // SAFETY: `pid > 0` targets a single process ID (never `0` or a negative process group).
    let _ = unsafe { libc::kill(pid, libc::SIGTERM) };
}

/// Attempts a non-blocking `flock(fd, op | LOCK_NB)` (`LOCK_EX` when `exclusive`, else `LOCK_SH`),
/// retrying on `EINTR`. Returns `true` when the lock is acquired.
#[cfg(feature = "in-app")]
pub(crate) fn try_flock(fd: BorrowedFd<'_>, exclusive: bool) -> bool {
    let op = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    retry_eintr(|| {
        // SAFETY: `fd` is a live borrowed descriptor and `op | LOCK_NB` is a valid `flock(2)` op.
        check_int(unsafe { libc::flock(fd.as_raw_fd(), op | libc::LOCK_NB) })
    })
    .is_ok()
}

/// Non-blocking, close-on-exec `inotify` watcher for a single directory.
///
/// The descriptor is closed automatically when dropped, even if `inotify_add_watch` fails during
/// construction.
#[cfg(target_os = "linux")]
pub(super) struct InotifyDirWatch {
    fd: OwnedFd,
}

#[cfg(target_os = "linux")]
impl InotifyDirWatch {
    /// Arms an `inotify` watch on `dir` covering entry creation, rename-in, write/close, metadata
    /// updates, and deletion or relocation of `dir` itself.
    ///
    /// Returns `None` if `dir` contains an interior NUL byte, does not exist yet, or if
    /// `inotify_init1`/`inotify_add_watch` fails (for example `EMFILE` or `ENOSPC`).
    pub(super) fn new(dir: &Path) -> Option<Self> {
        const WATCH_MASK: u32 = libc::IN_CREATE
            | libc::IN_MOVED_TO
            | libc::IN_CLOSE_WRITE
            | libc::IN_MODIFY
            | libc::IN_ATTRIB
            | libc::IN_DELETE_SELF
            | libc::IN_MOVE_SELF;
        let cdir = path_to_cstring(dir).ok()?;
        // SAFETY: `inotify_init1` takes only flags and returns a new descriptor or `-1`.
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 {
            return None;
        }
        // SAFETY: `raw >= 0` is a freshly opened, uniquely owned inotify descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `fd` is a live inotify descriptor and `cdir` is a valid NUL-terminated path.
        let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), cdir.as_ptr(), WATCH_MASK) };
        (wd >= 0).then_some(Self { fd })
    }

    /// Waits up to `timeout` for a queued or new directory event, draining up to a bounded batch
    /// of pending events on wakeup.
    ///
    /// Returns `true` when the watch remains usable (including timeout, `EINTR`, and normal
    /// events), or `false` when the caller should drop the watch and fall back to sleeping (on
    /// `POLLERR`/`POLLHUP`/`POLLNVAL`, a non-`POLLIN` readiness bit, unexpected `poll`/`read`
    /// errors, EOF, or `IN_DELETE_SELF`/`IN_MOVE_SELF`/`IN_IGNORED`).
    pub(super) fn wait(&self, timeout: Duration) -> bool {
        if timeout.is_zero() {
            return true;
        }
        let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid 1-element `pollfd` referencing the live owned descriptor
        // `self.fd`.
        let rc = unsafe { libc::poll(&raw mut pfd, 1, ms) };
        if rc < 0 {
            return io::Error::last_os_error().raw_os_error() == Some(libc::EINTR);
        }
        if rc == 0 {
            return true;
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
            || (pfd.revents & libc::POLLIN) == 0
        {
            return false;
        }
        self.drain()
    }

    fn drain(&self) -> bool {
        const HEADER_SIZE: usize = std::mem::size_of::<libc::inotify_event>();
        const INVALIDATED_MASK: u32 = libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED;
        const MAX_DRAIN_READS: usize = 16;
        let mut buf = [0u8; 4096];
        let mut still_valid = true;
        // Cap `read(2)` calls per wakeup (including `EINTR` retries) so sustained churn or
        // repeated signals cannot starve receipt checks or the caller's deadline; unread events
        // keep `self.fd` level-triggered readable on the next `poll(2)`.
        for _ in 0..MAX_DRAIN_READS {
            // SAFETY: `self.fd` is a live non-blocking inotify descriptor and `buf` provides
            // `buf.len()` writable bytes.
            let n = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                match io::Error::last_os_error().raw_os_error() {
                    Some(code) if code == libc::EINTR => continue,
                    Some(code) if code == libc::EAGAIN || code == libc::EWOULDBLOCK => {
                        return still_valid;
                    }
                    _ => return false,
                }
            }
            if n == 0 {
                return false;
            }
            let len = (n as usize).min(buf.len());
            let mut offset = 0usize;
            while len.saturating_sub(offset) >= HEADER_SIZE {
                // SAFETY: `offset + HEADER_SIZE <= len <= buf.len()` and `libc::inotify_event` is
                // plain initialized data written by `read(2)`.
                let raw = unsafe {
                    std::ptr::read_unaligned(buf.as_ptr().add(offset).cast::<libc::inotify_event>())
                };
                if (raw.mask & INVALIDATED_MASK) != 0 {
                    still_valid = false;
                }
                let Some(next) = offset
                    .checked_add(HEADER_SIZE)
                    .and_then(|end| end.checked_add(raw.len as usize))
                    .filter(|&end| end <= len)
                else {
                    break;
                };
                offset = next;
            }
        }
        still_valid
    }
}
