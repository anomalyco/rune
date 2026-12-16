//! Safe wrappers for Unix file descriptor creation, duplication, flags, sizing, and seeking.

#![allow(unsafe_code)]

use std::io;
pub use std::io::SeekFrom;
pub use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};

use crate::err::{cv_eintr, cv_neg};

/// Creates a close-on-exec pipe, returning `(read_end, write_end)`.
///
/// Uses `pipe2(O_CLOEXEC)` where available so neither descriptor can leak across a concurrent
/// `exec`, and falls back to `pipe(2)` plus `fcntl(F_SETFD, FD_CLOEXEC)` on Apple and other
/// targets without `pipe2`.
pub fn pipe_cloexec() -> io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "hurd",
    ))]
    {
        pipe2_flags(libc::O_CLOEXEC)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "hurd",
    )))]
    {
        let mut fds: [libc::c_int; 2] = [-1, -1];
        // SAFETY: `fds` is a valid 2-element output buffer for `pipe(2)`.
        cv_neg(unsafe { libc::pipe(fds.as_mut_ptr()) })?;
        // SAFETY: `pipe(2)` succeeded and returned two freshly allocated, uniquely owned fds.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: `pipe(2)` succeeded and returned two freshly allocated, uniquely owned fds.
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        set_cloexec(read_fd.as_fd(), true)?;
        set_cloexec(write_fd.as_fd(), true)?;
        Ok((read_fd, write_fd))
    }
}

/// Creates a close-on-exec, non-blocking pipe, returning `(read_end, write_end)`.
pub fn pipe_cloexec_nonblock() -> io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "hurd",
    ))]
    {
        pipe2_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "hurd",
    )))]
    {
        let (read_fd, write_fd) = pipe_cloexec()?;
        set_nonblocking(read_fd.as_fd(), true)?;
        set_nonblocking(write_fd.as_fd(), true)?;
        Ok((read_fd, write_fd))
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "illumos",
    target_os = "solaris",
    target_os = "hurd",
))]
fn pipe2_flags(flags: libc::c_int) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds: [libc::c_int; 2] = [-1, -1];
    // SAFETY: `fds` is a valid 2-element output buffer for `pipe2(2)`.
    cv_neg(unsafe { libc::pipe2(fds.as_mut_ptr(), flags) })?;
    // SAFETY: `pipe2(2)` succeeded and returned two freshly allocated, uniquely owned fds.
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: `pipe2(2)` succeeded and returned two freshly allocated, uniquely owned fds.
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    Ok((read_fd, write_fd))
}

/// Duplicates `fd` with `FD_CLOEXEC` atomically set via `fcntl(F_DUPFD_CLOEXEC, 0)`.
#[inline]
pub fn dup_cloexec(fd: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    dup_cloexec_above(fd, 0)
}

/// Duplicates `fd` onto the lowest available descriptor `>= min_fd` with `FD_CLOEXEC` set.
pub fn dup_cloexec_above(fd: BorrowedFd<'_>, min_fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: `fd` is a valid borrowed descriptor and `F_DUPFD_CLOEXEC` takes a single `c_int`.
    let dup = cv_neg(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, min_fd) })?;
    // SAFETY: `dup >= 0` is a freshly duplicated, uniquely owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(dup) })
}

/// Sets or clears `FD_CLOEXEC` on `fd` via `fcntl(F_GETFD)` / `fcntl(F_SETFD)`.
pub fn set_cloexec(fd: BorrowedFd<'_>, cloexec: bool) -> io::Result<()> {
    // SAFETY: `fd` is a valid borrowed descriptor.
    let flags = cv_neg(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) })?;
    let updated = if cloexec {
        flags | libc::FD_CLOEXEC
    } else {
        flags & !libc::FD_CLOEXEC
    };
    if updated != flags {
        // SAFETY: `fd` is a valid borrowed descriptor and `updated` is a `c_int` flag mask.
        cv_neg(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, updated) })?;
    }
    Ok(())
}

/// Returns whether `FD_CLOEXEC` is currently set on `fd`.
pub fn is_cloexec(fd: BorrowedFd<'_>) -> io::Result<bool> {
    // SAFETY: `fd` is a valid borrowed descriptor.
    let flags = cv_neg(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) })?;
    Ok((flags & libc::FD_CLOEXEC) != 0)
}

/// Sets or clears `O_NONBLOCK` on `fd` via `fcntl(F_GETFL)` / `fcntl(F_SETFL)`.
pub fn set_nonblocking(fd: BorrowedFd<'_>, nonblocking: bool) -> io::Result<()> {
    // SAFETY: `fd` is a valid borrowed descriptor.
    let flags = cv_neg(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) })?;
    let updated = if nonblocking {
        flags | libc::O_NONBLOCK
    } else {
        flags & !libc::O_NONBLOCK
    };
    if updated != flags {
        // SAFETY: `fd` is a valid borrowed descriptor and `updated` is a `c_int` status mask.
        cv_neg(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, updated) })?;
    }
    Ok(())
}

/// Returns whether `O_NONBLOCK` is currently set on `fd`.
pub fn is_nonblocking(fd: BorrowedFd<'_>) -> io::Result<bool> {
    // SAFETY: `fd` is a valid borrowed descriptor.
    let flags = cv_neg(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) })?;
    Ok((flags & libc::O_NONBLOCK) != 0)
}

/// Suppresses `SIGPIPE` on writes to `fd` via `fcntl(F_SETNOSIGPIPE, 1)` on Apple and NetBSD.
#[cfg(any(target_vendor = "apple", target_os = "netbsd"))]
pub fn set_nosigpipe(fd: BorrowedFd<'_>) -> io::Result<()> {
    let one: libc::c_int = 1;
    // SAFETY: `fd` is a valid borrowed descriptor and `F_SETNOSIGPIPE` accepts a `c_int`.
    cv_neg(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETNOSIGPIPE, one) })?;
    Ok(())
}

/// Resizes the file referred to by `fd` to `len` bytes, retrying on `EINTR`.
pub fn ftruncate(fd: BorrowedFd<'_>, len: u64) -> io::Result<()> {
    let off = libc::off_t::try_from(len).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "ftruncate length exceeds off_t::MAX",
        )
    })?;
    cv_eintr(|| {
        // SAFETY: `fd` is a valid borrowed descriptor and `off` fits in `off_t`.
        cv_neg(unsafe { libc::ftruncate(fd.as_raw_fd(), off) })
    })?;
    Ok(())
}

/// Repositions the file offset of `fd` via `lseek(2)` and returns the resulting byte offset.
pub fn lseek(fd: BorrowedFd<'_>, pos: SeekFrom) -> io::Result<u64> {
    let (offset, whence) = match pos {
        SeekFrom::Start(n) => (
            libc::off_t::try_from(n).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "seek offset exceeds off_t::MAX",
                )
            })?,
            libc::SEEK_SET,
        ),
        SeekFrom::Current(n) => (signed_to_off_t(n)?, libc::SEEK_CUR),
        SeekFrom::End(n) => (signed_to_off_t(n)?, libc::SEEK_END),
    };
    // SAFETY: `fd` is a valid borrowed descriptor and `whence` is a valid `SEEK_*` constant.
    let new_pos = cv_neg(unsafe { libc::lseek(fd.as_raw_fd(), offset, whence) })?;
    Ok(new_pos as u64)
}

/// Reads up to `buf.len()` bytes from `fd` via `read(2)` in a single call, returning `0` on EOF.
pub fn read(fd: BorrowedFd<'_>, buf: &mut [u8]) -> io::Result<usize> {
    // SAFETY: `fd` is valid and `buf` provides `buf.len()` writable bytes.
    let n = cv_neg(unsafe {
        libc::read(
            fd.as_raw_fd(),
            buf.as_mut_ptr().cast::<libc::c_void>(),
            buf.len(),
        )
    })?;
    Ok(n as usize)
}

/// Writes up to `buf.len()` bytes to `fd` via `write(2)` in a single call.
pub fn write(fd: BorrowedFd<'_>, buf: &[u8]) -> io::Result<usize> {
    // SAFETY: `fd` is valid and `buf` provides `buf.len()` readable bytes.
    let n = cv_neg(unsafe {
        libc::write(
            fd.as_raw_fd(),
            buf.as_ptr().cast::<libc::c_void>(),
            buf.len(),
        )
    })?;
    Ok(n as usize)
}

#[inline]
#[allow(clippy::useless_conversion)]
fn signed_to_off_t(n: i64) -> io::Result<libc::off_t> {
    libc::off_t::try_from(n).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "seek offset overflows off_t")
    })
}
