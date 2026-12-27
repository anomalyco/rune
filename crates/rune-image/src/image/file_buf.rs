//! Bounded file-byte reader for encoded images.
//!
//! On Apple platforms, `libmalloc` retains freed multi-megabyte heap allocations in its large
//! cache as dirty pages that `malloc_zone_pressure_relief` does not reclaim. Reading encoded image
//! files at or above [`APPLE_MMAP_THRESHOLD`] into an anonymous `mmap` region bypasses `libmalloc`
//! and returns every page to the kernel immediately on `Drop` (without the `SIGBUS` hazard of a
//! file-backed mapping when a file is concurrently truncated).

use std::io::{self, Read};

use super::EncodedBytes;

/// Upper bound on eager heap preallocation for regular-file reads (matches `decode.rs`).
const MAX_PREALLOC: usize = 16 * 1024 * 1024;

/// Files at or above this size use an anonymous `mmap` buffer on Apple platforms so transient
/// encoded image bytes never enter `libmalloc`'s large cache.
#[cfg(target_vendor = "apple")]
pub(crate) const APPLE_MMAP_THRESHOLD: u64 = 1024 * 1024;

#[derive(Debug)]
pub(crate) enum ReadFileError {
    Io(io::Error),
    TooLarge,
}

/// Owned, anonymous `mmap`-backed byte buffer released directly via `munmap` on [`Drop`].
#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
pub(crate) struct MappedBytes {
    ptr: std::ptr::NonNull<u8>,
    len: usize,
    cap: usize,
}

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
// SAFETY: `MappedBytes` uniquely owns its private anonymous `mmap` region and exposes only shared
// `&[u8]` slices once returned from `read_mapped`.
unsafe impl Send for MappedBytes {}

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
// SAFETY: `MappedBytes` has no interior mutability and only yields immutable `&[u8]` borrows.
unsafe impl Sync for MappedBytes {}

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
impl MappedBytes {
    fn alloc(cap: usize) -> Option<Self> {
        use std::ffi::{c_int, c_void};
        const PROT_READ: c_int = 0x01;
        const PROT_WRITE: c_int = 0x02;
        const MAP_PRIVATE: c_int = 0x0002;
        const MAP_ANON: c_int = 0x1000;

        unsafe extern "C" {
            fn mmap(
                addr: *mut c_void,
                len: usize,
                prot: c_int,
                flags: c_int,
                fd: c_int,
                offset: i64,
            ) -> *mut c_void;
        }

        if cap == 0 || cap > isize::MAX as usize {
            return None;
        }
        // SAFETY: Requests a fresh, zero-filled, private anonymous mapping of `cap` bytes from
        // Darwin `libSystem` (`fd = -1`, `offset = 0`). `MAP_FAILED` (`(void *)-1`) and null are
        // rejected before constructing `NonNull`.
        let raw = unsafe {
            mmap(
                std::ptr::null_mut(),
                cap,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANON,
                -1,
                0,
            )
        };
        if raw.is_null() || raw.addr() == usize::MAX {
            return None;
        }
        let ptr = std::ptr::NonNull::new(raw.cast::<u8>())?;
        Some(Self { ptr, len: 0, cap })
    }

    #[inline]
    fn as_full_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` points to a live, uniquely owned, kernel-zero-initialized anonymous
        // mapping of `self.cap` bytes (`self.cap <= isize::MAX`).
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.cap) }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` is valid for `self.cap` bytes and `self.len <= self.cap` bytes are
        // initialized and immutable for the lifetime of `&self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
impl Drop for MappedBytes {
    fn drop(&mut self) {
        use std::ffi::{c_int, c_void};
        unsafe extern "C" {
            fn munmap(addr: *mut c_void, len: usize) -> c_int;
        }
        // SAFETY: `self.ptr` and `self.cap` come directly from a successful `mmap` in `alloc` and
        // are unmapped exactly once on drop.
        let _ = unsafe { munmap(self.ptr.as_ptr().cast::<c_void>(), self.cap) };
    }
}

/// Reads the remainder of a regular file after an already-sniffed `prefix`, enforcing
/// `max_file_bytes`.
pub(crate) fn read_with_prefix(
    reader: &mut dyn Read,
    prefix: &[u8],
    file_len: u64,
    max_file_bytes: u64,
) -> Result<EncodedBytes, ReadFileError> {
    if file_len > max_file_bytes || (prefix.len() as u64) > max_file_bytes {
        return Err(ReadFileError::TooLarge);
    }

    #[cfg(target_vendor = "apple")]
    if file_len >= APPLE_MMAP_THRESHOLD
        && let Ok(expected) = usize::try_from(file_len)
        && expected >= prefix.len()
        && let Some(mut mapped) = MappedBytes::alloc(expected)
    {
        let mut filled = prefix.len();
        {
            let buf = mapped.as_full_mut_slice();
            buf[..filled].copy_from_slice(prefix);
            while filled < expected {
                match reader.read(&mut buf[filled..expected]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(ReadFileError::Io(e)),
                }
            }
        }
        mapped.len = filled;
        if filled < expected {
            return Ok(EncodedBytes::Mapped(mapped));
        }
        // Probe one byte to detect concurrent file growth past the stat length.
        let mut extra = [0u8; 1];
        loop {
            match reader.read(&mut extra) {
                Ok(0) => return Ok(EncodedBytes::Mapped(mapped)),
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(ReadFileError::Io(e)),
            }
        }
        let seen = (filled as u64).saturating_add(1);
        if seen > max_file_bytes {
            return Err(ReadFileError::TooLarge);
        }
        let mut out = Vec::new();
        if out.try_reserve_exact(filled.saturating_add(1)).is_err() {
            return Err(ReadFileError::TooLarge);
        }
        out.extend_from_slice(mapped.as_slice());
        out.push(extra[0]);
        drop(mapped);
        let rem_limit = max_file_bytes.saturating_sub(seen).saturating_add(1);
        reader.take(rem_limit).read_to_end(&mut out).map_err(ReadFileError::Io)?;
        if out.len() as u64 > max_file_bytes {
            return Err(ReadFileError::TooLarge);
        }
        return Ok(EncodedBytes::Owned(out));
    }

    let cap = usize::try_from(file_len.min(max_file_bytes))
        .unwrap_or(MAX_PREALLOC)
        .min(MAX_PREALLOC)
        .max(prefix.len());
    let mut out = Vec::new();
    if out.try_reserve_exact(cap).is_err() {
        return Err(ReadFileError::TooLarge);
    }
    out.extend_from_slice(prefix);
    let rem_limit = max_file_bytes.saturating_sub(prefix.len() as u64).saturating_add(1);
    reader.take(rem_limit).read_to_end(&mut out).map_err(ReadFileError::Io)?;
    if out.len() as u64 > max_file_bytes {
        return Err(ReadFileError::TooLarge);
    }
    Ok(EncodedBytes::Owned(out))
}
