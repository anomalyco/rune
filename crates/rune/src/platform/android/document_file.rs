//! Owned POSIX file stream paired with a platform close guard for Android SAF documents.
//!
//! Kept free of JNI types so descriptor duplication (`FD_CLOEXEC`), read/write forwarding,
//! error-path cleanup, and drop order (closing the duplicated OS descriptor *before* dropping
//! the guard that calls `ParcelFileDescriptor.close()`) are unit-tested on every Unix host.

#![allow(unsafe_code)]

use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::os::fd::{BorrowedFd, RawFd};

/// Wraps a `std::fs::File` alongside a platform guard (on Android, the JNI global ref to the
/// live `ParcelFileDescriptor`), guaranteeing that `file` closes before `_guard` drops.
pub(super) struct ScopedDocumentFile<G> {
    // Declared before `_guard` so Rust's deterministic top-to-bottom drop order closes the
    // duplicated POSIX fd before `ParcelFileDescriptor.close()` closes the original fd and
    // triggers the provider's `OnCloseListener`.
    file: std::fs::File,
    _guard: G,
}

impl<G> ScopedDocumentFile<G> {
    /// Duplicates an open POSIX file descriptor (`FD_CLOEXEC`) into an owned `std::fs::File` and
    /// binds it to the guard returned by `make_guard`.
    ///
    /// If `make_guard` returns an error, the duplicated descriptor is closed before this function
    /// returns so the caller can close the original handle without leaving a duplicate open.
    ///
    /// # Safety
    /// `raw_fd` must be a valid, open file descriptor that remains open for the duration of this
    /// call.
    pub(super) unsafe fn from_borrowed_fd<F>(raw_fd: RawFd, make_guard: F) -> io::Result<Self>
    where
        F: FnOnce() -> io::Result<G>,
    {
        if raw_fd < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid borrowed file descriptor",
            ));
        }
        // SAFETY: caller guarantees `raw_fd` is valid and open for the duration of this call.
        let dup_fd = unsafe { BorrowedFd::borrow_raw(raw_fd) }.try_clone_to_owned()?;
        let guard = make_guard()?;
        Ok(Self {
            file: std::fs::File::from(dup_fd),
            _guard: guard,
        })
    }

    /// Mutable access to the underlying `std::fs::File` (for seek-based `read_range`).
    pub(super) fn file_mut(&mut self) -> &mut std::fs::File {
        &mut self.file
    }
}

impl<G> Read for ScopedDocumentFile<G> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }

    fn read_vectored(&mut self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        self.file.read_vectored(bufs)
    }
}

impl<G> Write for ScopedDocumentFile<G> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        self.file.write_vectored(bufs)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
