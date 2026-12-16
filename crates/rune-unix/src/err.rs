//! Error-conversion and `EINTR` retry helpers for Unix syscalls.

use std::io;

/// Signed integer syscall return value checked by [`cv_neg`].
pub trait IsNeg: Copy {
    /// Returns `true` when `self < 0`.
    fn is_neg(self) -> bool;
}

impl IsNeg for i32 {
    #[inline]
    fn is_neg(self) -> bool {
        self < 0
    }
}

impl IsNeg for i64 {
    #[inline]
    fn is_neg(self) -> bool {
        self < 0
    }
}

impl IsNeg for isize {
    #[inline]
    fn is_neg(self) -> bool {
        self < 0
    }
}

/// Returns the error representing the current thread's `errno`.
#[inline]
pub fn last_os_error() -> io::Error {
    io::Error::last_os_error()
}

/// Converts a signed Unix syscall return value into an [`io::Result`], returning
/// [`last_os_error`] whenever `ret < 0`.
#[inline]
pub fn cv_neg<T: IsNeg>(ret: T) -> io::Result<T> {
    if ret.is_neg() {
        Err(last_os_error_cold())
    } else {
        Ok(ret)
    }
}

/// Retries `op` while it fails with [`io::ErrorKind::Interrupted`] (`EINTR`).
#[inline]
pub fn cv_eintr<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match op() {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

#[cold]
#[inline(never)]
fn last_os_error_cold() -> io::Error {
    io::Error::last_os_error()
}
