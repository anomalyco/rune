//! First-party read-only OS font file loader (`mmap` on Unix, `MapViewOfFile` on Windows for
//! canonical immutable OS system font directories; bounded owned read for small `< 16 KiB` files
//! and any user-writable / mutable paths). Replaces `fontique::SourceCache` + `memmap2`.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use std::path::Path;

use crate::fonts::blob::FontBlob;

/// Hard upper bound on a single font file loaded from disk (256 MiB, strictly `<= isize::MAX`),
/// enforced before calling `mmap`, `MapViewOfFile`, or heap allocation.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) const MAX_FONT_FILE_BYTES: u64 = 256 * 1024 * 1024;

#[cfg(any(not(target_arch = "wasm32"), test))]
const _: () = assert!(MAX_FONT_FILE_BYTES <= isize::MAX as u64);

/// Files below 16 KiB are read directly into an `Arc<[u8]>` to avoid OS virtual-memory mapping
/// setup and page-table overhead for tiny font files.
#[cfg(not(target_arch = "wasm32"))]
const MMAP_THRESHOLD: u64 = 16 * 1024;

/// Validates that `byte_len` is non-empty, within [`MAX_FONT_FILE_BYTES`], and fits in `usize`.
#[cfg(any(not(target_arch = "wasm32"), test))]
#[inline]
pub(crate) fn checked_font_file_len(byte_len: u64) -> Option<usize> {
    if byte_len == 0 || byte_len > MAX_FONT_FILE_BYTES {
        return None;
    }
    usize::try_from(byte_len).ok()
}

/// Returns whether `path` resolves (after canonicalizing symlinks and `..`) inside an immutable
/// OS-managed system font directory where files are root/system-owned packages and cannot be
/// truncated out from under a read-only mapping.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_immutable_system_font_path(path: &Path) -> bool {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return false;
    };
    #[cfg(target_vendor = "apple")]
    {
        canonical.starts_with("/System/Library/Fonts") || canonical.starts_with("/Library/Fonts")
    }
    #[cfg(target_os = "android")]
    {
        canonical.starts_with("/system/fonts") || canonical.starts_with("/product/fonts")
    }
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    {
        canonical.starts_with("/usr/share/fonts") || canonical.starts_with("/usr/local/share/fonts")
    }
    #[cfg(windows)]
    {
        use std::path::PathBuf;
        use std::sync::OnceLock;
        static SYS_FONTS_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
        let dir = SYS_FONTS_DIR.get_or_init(|| {
            let root = std::env::var_os("SystemRoot")
                .or_else(|| std::env::var_os("WINDIR"))
                .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
            std::fs::canonicalize(root.join("Fonts")).ok()
        });
        let Some(sys_dir) = dir.as_deref() else {
            return false;
        };
        // Canonical Windows paths use `\\?\C:\Windows\Fonts`; compare ASCII case-insensitively.
        let sys_str = sys_dir.to_string_lossy();
        let can_str = canonical.to_string_lossy();
        let Some(rest) = can_str.get(sys_str.len()..) else {
            return false;
        };
        can_str[..sys_str.len()].eq_ignore_ascii_case(&sys_str)
            && (rest.is_empty() || rest.starts_with('\\') || rest.starts_with('/'))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = canonical;
        false
    }
}

/// Reads an already-opened file into an owned [`FontBlob`] with a strict [`MAX_FONT_FILE_BYTES`]
/// ceiling so concurrent file growth can never trigger unbounded allocation.
#[cfg(not(target_arch = "wasm32"))]
fn read_bounded(file: &std::fs::File, hint_len: usize) -> Option<FontBlob> {
    use std::io::Read;
    let mut buf = Vec::with_capacity(hint_len);
    let mut limited = file.take(MAX_FONT_FILE_BYTES + 1);
    limited.read_to_end(&mut buf).ok()?;
    if buf.is_empty() || (buf.len() as u64) > MAX_FONT_FILE_BYTES {
        return None;
    }
    Some(FontBlob::from_vec(buf))
}

/// Loads `path` read-only into a [`FontBlob`].
///
/// Files `> 256 MiB` or empty are rejected before mapping or allocating. Large (`>= 16 KiB`)
/// files inside canonical immutable OS system font directories use read-only OS file mapping
/// (`mmap` / `MapViewOfFile`); small files and all user/mutable paths are read safely into owned
/// memory to avoid SIGBUS or undefined behaviour from concurrent external truncation.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn load_file(path: &Path) -> Option<FontBlob> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let len = checked_font_file_len(meta.len())?;
    if meta.len() >= MMAP_THRESHOLD && is_immutable_system_font_path(path) {
        if let Some(blob) = map_readonly(&file, len) {
            return Some(blob);
        }
    }
    read_bounded(&file, len)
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

    // SAFETY: The mapping is read-only (`PROT_READ`, `MAP_PRIVATE`) over an OS-managed immutable
    // system font file (`is_immutable_system_font_path` verified) and outlives every borrowed
    // slice via `Arc`.
    unsafe impl Send for UnixMmap {}
    // SAFETY: The mapping is read-only and immutable across all threads.
    unsafe impl Sync for UnixMmap {}

    impl AsRef<[u8]> for UnixMmap {
        #[inline]
        fn as_ref(&self) -> &[u8] {
            // SAFETY: `ptr` was returned by `mmap` for `len <= MAX_FONT_FILE_BYTES <= isize::MAX`
            // readable bytes of an immutable OS system font file and stays mapped until `Drop`.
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

    // SAFETY: `file` is a valid open descriptor for a canonical OS system font file and
    // `0 < len <= MAX_FONT_FILE_BYTES` matches its file size.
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

    // SAFETY: The view is read-only (`PAGE_READONLY` / `FILE_MAP_READ`) over an OS-managed
    // `%SystemRoot%\Fonts` file (`is_immutable_system_font_path` verified) and stays mapped until
    // `Drop`. Windows also prevents truncation of a file with an active section mapping.
    unsafe impl Send for WinMmap {}
    // SAFETY: The mapped view is read-only and immutable across all threads.
    unsafe impl Sync for WinMmap {}

    impl AsRef<[u8]> for WinMmap {
        #[inline]
        fn as_ref(&self) -> &[u8] {
            // SAFETY: `ptr` was returned by `MapViewOfFile` for `len <= MAX_FONT_FILE_BYTES <= isize::MAX`
            // readable bytes of an immutable OS system font file and stays mapped until `Drop`.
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

    // SAFETY: `file` is a valid open file handle for a `%SystemRoot%\Fonts` file and
    // `0 < len <= MAX_FONT_FILE_BYTES`.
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