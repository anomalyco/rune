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
pub const MAX_FONT_FILE_BYTES: u64 = 256 * 1024 * 1024;

#[cfg(any(not(target_arch = "wasm32"), test))]
const _: () = assert!(MAX_FONT_FILE_BYTES <= isize::MAX as u64);

/// Files below 16 KiB are read directly into an `Arc<[u8]>` to avoid OS virtual-memory mapping
/// setup and page-table overhead for tiny font files.
#[cfg(not(target_arch = "wasm32"))]
const MMAP_THRESHOLD: u64 = 16 * 1024;

/// Validates that `byte_len` is non-empty, within [`MAX_FONT_FILE_BYTES`], and fits in `usize`.
#[cfg(any(not(target_arch = "wasm32"), test))]
#[inline]
pub fn checked_font_file_len(byte_len: u64) -> Option<usize> {
    if byte_len == 0 || byte_len > MAX_FONT_FILE_BYTES {
        return None;
    }
    usize::try_from(byte_len).ok()
}

/// Returns whether `path` is a normalized Apple OS-managed font path suitable for read-only
/// `mmap` (callers must resolve symlinks and `..` via `std::fs::canonicalize` first):
///
/// - `/System/Library/Fonts` (and descendants): resides on the read-only, SIP-protected sealed
///   system volume.
/// - `/System/Library/AssetsV2/com_apple_MobileAsset_Font<digits>/<id>.asset/AssetData/...`:
///   firmlinked to the Data volume (not the sealed system volume), SIP-protected and root-owned,
///   and managed by `mobileassetd`. Updates stage a new `<id>.asset` directory and unlink the old
///   one rather than overwriting or truncating `AssetData` files in place, so an open
///   `mmap`-backed inode remains valid until unmapped. Restricting to `<id>.asset/AssetData/...`
///   excludes sibling catalog metadata (such as `com_apple_MobileAsset_Font*.xml`), bundle plists,
///   and other MobileAsset namespaces.
///
/// Any `..` (`ParentDir`) or non-root/prefix component is rejected even if passed directly.
/// Non-SIP directories such as `/Library/Fonts` (admin/installer-writable) and user font folders
/// (`~/Library/Fonts`) remain excluded so they load via [`read_bounded`].
#[cfg(any(target_vendor = "apple", all(test, not(target_arch = "wasm32"))))]
fn is_immutable_apple_font_path(path: &Path) -> bool {
    use std::path::Component;

    fn next_normal(c: Option<Component<'_>>) -> Option<&str> {
        match c {
            Some(Component::Normal(s)) => s.to_str(),
            _ => None,
        }
    }

    let mut components = path.components();
    if components.next() != Some(Component::RootDir)
        || next_normal(components.next()) != Some("System")
        || next_normal(components.next()) != Some("Library")
    {
        return false;
    }
    match next_normal(components.next()) {
        Some("Fonts") => components.all(|c| matches!(c, Component::Normal(_))),
        Some("AssetsV2") => {
            let Some(version) = next_normal(components.next())
                .and_then(|s| s.strip_prefix("com_apple_MobileAsset_Font"))
            else {
                return false;
            };
            if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            let Some(bundle) = next_normal(components.next()) else {
                return false;
            };
            if !bundle.strip_suffix(".asset").is_some_and(|stem| !stem.is_empty()) {
                return false;
            }
            if next_normal(components.next()) != Some("AssetData") {
                return false;
            }
            let mut has_child = false;
            for component in components {
                if !matches!(component, Component::Normal(_)) {
                    return false;
                }
                has_child = true;
            }
            has_child
        }
        _ => false,
    }
}

/// Returns whether an already-canonicalized `canonical` path (no symlinks or `..`) lies inside an
/// OS-managed system font directory suitable for read-only mapping.
#[cfg(not(target_arch = "wasm32"))]
fn is_immutable_canonical_system_font_path(canonical: &Path) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        is_immutable_apple_font_path(canonical)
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

/// Returns whether `path` resolves (after canonicalizing symlinks and `..`) inside an OS-managed
/// system font directory where files are root/system-owned and expected not to be modified or
/// truncated in place out from under a read-only mapping (for example, sealed system volumes or
/// atomically replaced Apple MobileAsset font payloads).
#[cfg(not(target_arch = "wasm32"))]
pub fn is_immutable_system_font_path(path: &Path) -> bool {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return false;
    };
    is_immutable_canonical_system_font_path(&canonical)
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

/// Opens `path` read-only without following a final-component symlink (`O_NOFOLLOW | O_NONBLOCK`
/// on Unix, `FILE_FLAG_OPEN_REPARSE_POINT` on Windows).
#[cfg(not(target_arch = "wasm32"))]
fn open_readonly_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use rune_win32::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

/// Returns whether `meta` (queried from an already-opened handle) describes a regular file that is
/// not a Windows reparse point (symlink, junction, or compressed placeholder).
#[cfg(not(target_arch = "wasm32"))]
fn is_regular_non_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    meta.file_type().is_file()
}

/// Opens `path` read-only and copies it into a bounded owned [`FontBlob`], returning `None` if it
/// cannot be opened, is not a regular file, is empty, or exceeds [`MAX_FONT_FILE_BYTES`].
#[cfg(not(target_arch = "wasm32"))]
fn read_file_bounded(path: &Path) -> Option<FontBlob> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let len = checked_font_file_len(meta.len())?;
    read_bounded(&file, len)
}

/// Loads `path` read-only into a [`FontBlob`].
///
/// Files `> 256 MiB` or empty are rejected before mapping or allocating. To prevent symlink-swap
/// TOCTOU races, `path` is canonicalized before checking whether it lies inside an immutable OS
/// system font directory, and the verified canonical path is then opened directly without
/// following a final-component symlink (`O_NOFOLLOW | O_NONBLOCK` on Unix,
/// `FILE_FLAG_OPEN_REPARSE_POINT` on Windows). Large (`>= 16 KiB`) regular files opened that way
/// use read-only OS file mapping (`mmap` / `MapViewOfFile`); small files, mutable paths, and any
/// symlink/reparse fallback are read safely into bounded owned memory to avoid SIGBUS or undefined
/// behaviour from concurrent external truncation.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_file(path: &Path) -> Option<FontBlob> {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        if is_immutable_canonical_system_font_path(&canonical) {
            if let Ok(file) = open_readonly_no_follow(&canonical) {
                let meta = file.metadata().ok()?;
                if is_regular_non_reparse(&meta) {
                    let len = checked_font_file_len(meta.len())?;
                    if meta.len() >= MMAP_THRESHOLD {
                        if let Some(blob) = map_readonly(&file, len) {
                            return Some(blob);
                        }
                    }
                    return read_bounded(&file, len);
                }
            }
        }
    }
    read_file_bounded(path)
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
pub fn load_file(_path: &Path) -> Option<FontBlob> {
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

    // SAFETY: `load_file` only calls `map_readonly` on a descriptor opened directly from an
    // already-canonicalized path verified by `is_immutable_canonical_system_font_path` using
    // `O_NOFOLLOW | O_NONBLOCK` and confirmed to be a regular file via `fstat` (`file.metadata()`),
    // preventing a mutable symlink swap at the caller's path from redirecting `mmap` to a
    // user-writable file. Because the canonical directory tree is OS-owned (a read-only system
    // volume, SIP-protected tree, or root-owned atomically replaced directory such as Apple
    // MobileAsset font payloads), the read-only (`PROT_READ`, `MAP_PRIVATE`) mapping stays valid
    // while OS protections hold and outlives every borrowed slice via `Arc`.
    unsafe impl Send for UnixMmap {}
    // SAFETY: The mapping is read-only and immutable across all threads while OS protections hold.
    unsafe impl Sync for UnixMmap {}

    impl AsRef<[u8]> for UnixMmap {
        #[inline]
        fn as_ref(&self) -> &[u8] {
            // SAFETY: `ptr` was returned by `mmap` for `len <= MAX_FONT_FILE_BYTES <= isize::MAX`
            // readable bytes of a verified canonical OS-managed system font file opened with
            // `O_NOFOLLOW` (relying on OS protections—such as a read-only volume, SIP, or
            // root-owned atomic replacement—not modifying or truncating it in place) and stays
            // mapped until `Drop`.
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

    // SAFETY: `file` is a valid open descriptor obtained by opening the verified canonical path
    // with `O_NOFOLLOW | O_NONBLOCK` and confirmed to be a regular file via `fstat`;
    // `0 < len <= MAX_FONT_FILE_BYTES` matches that descriptor's size at `metadata` time.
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

    use rune_win32::Win32::Foundation::CloseHandle;
    use rune_win32::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
        PAGE_READONLY, UnmapViewOfFile,
    };

    struct WinMmap {
        ptr: NonNull<u8>,
        len: usize,
    }

    // SAFETY: `load_file` only calls `map_readonly` on a handle opened directly from an
    // already-canonicalized `%SystemRoot%\Fonts` path verified by
    // `is_immutable_canonical_system_font_path` using `FILE_FLAG_OPEN_REPARSE_POINT` and
    // confirmed to be a regular non-reparse file via handle metadata (`file.metadata()`),
    // preventing a mutable symlink or junction swap from redirecting the mapping. The view is
    // read-only (`PAGE_READONLY` / `FILE_MAP_READ`) and stays mapped until `Drop`; Windows also
    // prevents truncation of a file with an active section mapping.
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

    // SAFETY: `file` is a valid open file handle obtained by opening the verified canonical
    // `%SystemRoot%\Fonts` path with `FILE_FLAG_OPEN_REPARSE_POINT` and confirmed to be a regular
    // non-reparse file; `0 < len <= MAX_FONT_FILE_BYTES` matches its size.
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

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "mmap_tests.rs"]
mod tests;
