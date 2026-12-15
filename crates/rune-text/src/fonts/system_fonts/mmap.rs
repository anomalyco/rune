//! First-party read-only OS font file loader (`mmap` on Unix, `MapViewOfFile` on Windows, direct
//! read for small files `< 16 KiB` or as fallback). Replaces `fontique::SourceCache` + `memmap2`.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use std::path::Path;

use crate::fonts::blob::FontBlob;

/// Files below 16 KiB are read directly into an `Arc<[u8]>` to avoid OS virtual-memory mapping
/// setup and page-table overhead for tiny font files.
#[cfg(not(target_arch = "wasm32"))]
const MMAP_THRESHOLD: u64 = 16 * 1024;

/// Loads `path` read-only into a [`FontBlob`], using OS read-only file mapping for files
/// `>= 16 KiB` on Unix and Windows and falling back gracefully to `std::fs::read`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn load_file(path: &Path) -> Option<FontBlob> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let len = usize::try_from(meta.len()).ok()?;
    if meta.len() < MMAP_THRESHOLD {
        let mut buf = Vec::with_capacity(len);
        std::io::Read::read_to_end(&mut &file, &mut buf).ok()?;
        return (!buf.is_empty()).then(|| FontBlob::from_vec(buf));
    }
    if let Some(blob) = map_readonly(&file, len) {
        return Some(blob);
    }
    std::fs::read(path)
        .ok()
        .filter(|buf| !buf.is_empty())
        .map(FontBlob::from_vec)
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
pub(crate) fn load_file(_path: &Path) -> Option<FontBlob> {
    None
}

#[cfg(unix)]
fn map_readonly(file: &std::fs::File, len: usize) -> Option<FontBlob> {
    use std::os::unix::io::AsRawFd;
    use std::ptr::NonNull;
    use std::sync::Arc;

    struct UnixMmap {
        ptr: NonNull<u8>,
        len: usize,
    }

    // SAFETY: The mapping is immutable (`PROT_READ`, `MAP_PRIVATE`) and outlives every borrowed
    // slice via `Arc`.
    unsafe impl Send for UnixMmap {}
    // SAFETY: The mapping is read-only and immutable across all threads.
    unsafe impl Sync for UnixMmap {}

    impl AsRef<[u8]> for UnixMmap {
        #[inline]
        fn as_ref(&self) -> &[u8] {
            // SAFETY: `ptr` was returned by `mmap` for `len` readable bytes and stays mapped until
            // `Drop`.
            unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
        }
    }

    impl Drop for UnixMmap {
        fn drop(&mut self) {
            // SAFETY: `ptr` and `len` match the live `mmap` mapping created in `map_readonly`.
            unsafe {
                libc::munmap(self.ptr.as_ptr().cast(), self.len);
            }
        }
    }

    // SAFETY: `file` is a valid open descriptor and `len > 0` matches its file size.
    let raw = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    if raw == libc::MAP_FAILED || raw.is_null() {
        return None;
    }
    let ptr = NonNull::new(raw.cast::<u8>())?;
    Some(FontBlob::new(Arc::new(UnixMmap { ptr, len })))
}

#[cfg(windows)]
fn map_readonly(file: &std::fs::File, len: usize) -> Option<FontBlob> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::NonNull;
    use std::sync::Arc;

    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
        PAGE_READONLY, UnmapViewOfFile,
    };

    struct WinMmap {
        ptr: NonNull<u8>,
        len: usize,
    }

    // SAFETY: The view is read-only (`PAGE_READONLY` / `FILE_MAP_READ`) and stays mapped until
    // `Drop`.
    unsafe impl Send for WinMmap {}
    // SAFETY: The mapped view is read-only and immutable across all threads.
    unsafe impl Sync for WinMmap {}

    impl AsRef<[u8]> for WinMmap {
        #[inline]
        fn as_ref(&self) -> &[u8] {
            // SAFETY: `ptr` was returned by `MapViewOfFile` for `len` readable bytes.
            unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
        }
    }

    impl Drop for WinMmap {
        fn drop(&mut self) {
            // SAFETY: `ptr` is a live base address returned by `MapViewOfFile`.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.ptr.as_ptr().cast(),
                });
            }
        }
    }

    // SAFETY: `file` is a valid open file handle and `len > 0`.
    let mapping = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            std::ptr::null(),
            PAGE_READONLY,
            0,
            0,
            std::ptr::null(),
        )
    };
    if mapping.is_null() {
        return None;
    }
    // SAFETY: `mapping` is a valid read-only section handle; close it right after mapping the view
    // because Windows retains the section until `UnmapViewOfFile`.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len) };
    // SAFETY: `mapping` is a valid non-null handle owned by this call.
    unsafe {
        CloseHandle(mapping);
    }
    let ptr = NonNull::new(view.Value.cast::<u8>())?;
    Some(FontBlob::new(Arc::new(WinMmap { ptr, len })))
}

#[cfg(not(any(unix, windows, target_arch = "wasm32")))]
fn map_readonly(_file: &std::fs::File, _len: usize) -> Option<FontBlob> {
    None
}