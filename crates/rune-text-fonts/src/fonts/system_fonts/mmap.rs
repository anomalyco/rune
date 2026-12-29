//! First-party read-only OS font file loader (`mmap` on Unix, `MapViewOfFile` on Windows for
//! canonical immutable OS system font directories; bounded owned read for small `< 16 KiB` files
//! and any user-writable / mutable paths). Replaces `fontique::SourceCache` + `memmap2`.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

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
/// `mmap` (callers must resolve symlinks and `..` via `std::fs::canonicalize` or the live
/// descriptor/handle first):
///
/// - `/System/Library/Fonts` (and descendants): resides on the read-only, SIP-protected sealed
///   system volume.
/// - `/System/Library/PrivateFrameworks/FontServices.framework/{Versions/<ver>/Resources/{Reserved,Fonts},Resources/{Reserved,Fonts},CorePrivate}/...`:
///   Apple-shipped reserved and bundled font payloads (such as `PingFangUI.ttc` returned by
///   CoreText's public `kCTFontURLAttribute`) on the read-only, SIP-protected sealed system
///   volume. Restricting to those subdirectories excludes framework binaries, plists, and bundles.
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
    fn has_only_normal_children(components: std::path::Components<'_>) -> bool {
        let mut has_child = false;
        for component in components {
            if !matches!(component, Component::Normal(_)) {
                return false;
            }
            has_child = true;
        }
        has_child
    }

    match next_normal(components.next()) {
        Some("Fonts") => components.all(|c| matches!(c, Component::Normal(_))),
        Some("PrivateFrameworks") => {
            if next_normal(components.next()) != Some("FontServices.framework") {
                return false;
            }
            match next_normal(components.next()) {
                Some("Versions") => {
                    next_normal(components.next()).is_some_and(|ver| !ver.is_empty())
                        && next_normal(components.next()) == Some("Resources")
                        && matches!(next_normal(components.next()), Some("Reserved" | "Fonts"))
                        && has_only_normal_children(components)
                }
                Some("Resources") => {
                    matches!(next_normal(components.next()), Some("Reserved" | "Fonts"))
                        && has_only_normal_children(components)
                }
                Some("CorePrivate") => has_only_normal_children(components),
                _ => false,
            }
        }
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
            next_normal(components.next()) == Some("AssetData")
                && has_only_normal_children(components)
        }
        _ => false,
    }
}

/// Classification of a normalized non-Apple, non-Android Unix font path.
#[cfg(any(
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
    all(test, not(target_arch = "wasm32"))
))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UnixFontPathKind {
    /// `/usr/share/fonts` or `/usr/local/share/fonts` (OS package-managed directories).
    SystemDir,
    /// `/nix/store/<entry>` or `/gnu/store/<entry>` (and descendants): immutable package-manager
    /// stores managed by `nix-daemon` / `guix-daemon` (and mounted read-only on NixOS / Guix
    /// System). Callers additionally check live metadata via [`is_root_readonly_store_meta`] to
    /// exclude user-owned single-user stores and writable files.
    PackageStore,
}

/// Classifies a normalized non-Apple, non-Android Unix font path (callers must resolve symlinks
/// and `..` via `std::fs::canonicalize` or the live descriptor first):
///
/// - `/usr/share/fonts` and `/usr/local/share/fonts` (and descendants) -> [`UnixFontPathKind::SystemDir`].
/// - `/nix/store/<entry>` and `/gnu/store/<entry>` (and descendants) -> [`UnixFontPathKind::PackageStore`],
///   excluding the store root itself, dot-prefixed internal directories (such as `.links`), and
///   `.lock` / `.drv` store metadata files.
///
/// Any `..` (`ParentDir`) or non-root/prefix component is rejected even if passed directly.
#[cfg(any(
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
    all(test, not(target_arch = "wasm32"))
))]
fn classify_unix_font_path(path: &Path) -> Option<UnixFontPathKind> {
    use std::path::Component;

    fn next_normal(c: Option<Component<'_>>) -> Option<&str> {
        match c {
            Some(Component::Normal(s)) => s.to_str(),
            _ => None,
        }
    }

    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return None;
    }
    match next_normal(components.next()) {
        Some("usr") => match next_normal(components.next()) {
            Some("share") => {
                if next_normal(components.next()) == Some("fonts")
                    && components.all(|c| matches!(c, Component::Normal(_)))
                {
                    Some(UnixFontPathKind::SystemDir)
                } else {
                    None
                }
            }
            Some("local") => {
                if next_normal(components.next()) == Some("share")
                    && next_normal(components.next()) == Some("fonts")
                    && components.all(|c| matches!(c, Component::Normal(_)))
                {
                    Some(UnixFontPathKind::SystemDir)
                } else {
                    None
                }
            }
            _ => None,
        },
        Some("nix" | "gnu") => {
            if next_normal(components.next()) != Some("store") {
                return None;
            }
            let entry = next_normal(components.next())?;
            if entry.is_empty()
                || entry.starts_with('.')
                || entry.ends_with(".lock")
                || entry.ends_with(".drv")
            {
                return None;
            }
            if components.all(|c| matches!(c, Component::Normal(_))) {
                Some(UnixFontPathKind::PackageStore)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Returns whether Unix file ownership (`uid`) and permission bits (`mode`) satisfy the
/// immutability invariant required for `/nix/store` and `/gnu/store` mappings: root-owned (`uid == 0`)
/// with no write bits (`mode & 0o222 == 0`), matching `nix-daemon` / `guix-daemon` finalized store
/// entries while excluding single-user mutable stores and writable/in-progress build files.
#[cfg(any(
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
    all(test, not(target_arch = "wasm32"))
))]
fn is_root_readonly_store_meta(uid: u32, mode: u32) -> bool {
    uid == 0 && (mode & 0o222) == 0
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
fn is_root_readonly_store_metadata(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    is_root_readonly_store_meta(meta.uid(), meta.mode())
}

#[cfg(any(
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
    all(test, not(target_arch = "wasm32"))
))]
fn is_immutable_unix_font_meta(canonical: &Path, uid: u32, mode: u32) -> bool {
    match classify_unix_font_path(canonical) {
        Some(UnixFontPathKind::SystemDir) => true,
        Some(UnixFontPathKind::PackageStore) => is_root_readonly_store_meta(uid, mode),
        None => false,
    }
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
fn is_immutable_unix_font(canonical: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    is_immutable_unix_font_meta(canonical, meta.uid(), meta.mode())
}

/// Returns whether an already-canonicalized `canonical` path (no symlinks or `..`) lies inside an
/// OS-managed system font directory eligible for read-only mapping (path-only check; Unix package
/// stores additionally verify root ownership and read-only permissions on live file metadata via
/// [`is_immutable_canonical_system_font`]).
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
        classify_unix_font_path(canonical).is_some()
    }
    #[cfg(windows)]
    {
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

/// Returns whether an already-canonicalized `canonical` path and its live `meta` satisfy the
/// immutability requirements for read-only mapping.
#[cfg(not(target_arch = "wasm32"))]
fn is_immutable_canonical_system_font(canonical: &Path, meta: &std::fs::Metadata) -> bool {
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    {
        is_immutable_unix_font(canonical, meta)
    }
    #[cfg(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    {
        let _ = meta;
        is_immutable_canonical_system_font_path(canonical)
    }
}

/// Returns whether `path` resolves (after canonicalizing symlinks and `..`) inside an OS-managed
/// system font directory where files are root/system-owned and expected not to be modified or
/// truncated in place out from under a read-only mapping (for example, sealed system volumes,
/// atomically replaced Apple MobileAsset font payloads, or root-owned read-only `/nix/store` and
/// `/gnu/store` package stores).
#[cfg(not(target_arch = "wasm32"))]
pub fn is_immutable_system_font_path(path: &Path) -> bool {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return false;
    };
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    {
        match classify_unix_font_path(&canonical) {
            Some(UnixFontPathKind::SystemDir) => true,
            Some(UnixFontPathKind::PackageStore) => std::fs::symlink_metadata(&canonical)
                .ok()
                .is_some_and(|meta| is_root_readonly_store_metadata(&meta)),
            None => false,
        }
    }
    #[cfg(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    {
        is_immutable_canonical_system_font_path(&canonical)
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

/// Returns whether `meta` (from an open handle) has Windows' `FILE_ATTRIBUTE_REPARSE_POINT` flag.
#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(any(windows, target_arch = "wasm32")))]
fn is_reparse_point(_meta: &std::fs::Metadata) -> bool { false }

/// Returns whether `meta` (queried from an already-opened handle) describes a regular file that is
/// not a Windows reparse point (symlink, junction, or compressed placeholder).
#[cfg(not(target_arch = "wasm32"))]
fn is_regular_non_reparse(meta: &std::fs::Metadata) -> bool {
    !is_reparse_point(meta) && meta.file_type().is_file()
}

/// Returns whether an [`open_readonly_no_follow`] error indicates a final-component symlink or
/// unhandled reparse point that should retry through [`load_via_canonical_fallback`].
#[cfg(any(unix, windows))]
fn is_nofollow_symlink_error(err: &std::io::Error) -> bool {
    #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
    { err.raw_os_error() == Some(libc::EMLINK) }
    #[cfg(target_os = "netbsd")]
    { err.raw_os_error() == Some(libc::EFTYPE) }
    #[cfg(all(unix, not(any(target_os = "freebsd", target_os = "dragonfly", target_os = "netbsd"))))]
    { err.raw_os_error() == Some(libc::ELOOP) }
    #[cfg(windows)]
    { err.raw_os_error() == Some(1920) } // ERROR_CANT_ACCESS_FILE
}

#[cfg(not(any(unix, windows, target_arch = "wasm32")))]
fn is_nofollow_symlink_error(_err: &std::io::Error) -> bool { false }

/// Returns whether a Linux/Android `/proc/self/fd/<fd>` link target is a live absolute path
/// (rejecting `" (deleted)"` suffixes, unreachable `"//deleted"` prefixes, and pseudo-files).
#[cfg(any(target_os = "linux", target_os = "android", all(test, not(target_arch = "wasm32"))))]
fn is_live_proc_fd_target(bytes: &[u8]) -> bool {
    bytes.starts_with(b"/") && !bytes.starts_with(b"//") && !bytes.ends_with(b" (deleted)")
}

/// Canonicalizes `path` and verifies it matches `meta`'s `(st_dev, st_ino)` without following a
/// final-component symlink after canonicalization.
#[cfg(all(unix, not(target_vendor = "apple")))]
fn canonical_path_matching_inode(path: &Path, meta: &std::fs::Metadata) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    if meta.nlink() == 0 { return None; }
    let canonical = std::fs::canonicalize(path).ok()?;
    let can_meta = std::fs::symlink_metadata(&canonical).ok()?;
    if can_meta.file_type().is_file() && can_meta.dev() == meta.dev() && can_meta.ino() == meta.ino() {
        Some(canonical)
    } else {
        None
    }
}

/// Resolves the canonical path of an open handle via `GetFinalPathNameByHandleW` (flags `0` =
/// `FILE_NAME_NORMALIZED | VOLUME_NAME_DOS`, matching `std::fs::canonicalize`'s `\\?\` and
/// `\\?\UNC\` output) without opening a second handle.
#[cfg(windows)]
fn canonical_path_of_file(file: &std::fs::File, _path: &Path, _meta: &std::fs::Metadata) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use rune_win32::Win32::Foundation::HANDLE;
    const STACK_UTF16_LEN: usize = 512;
    const MAX_UTF16_LEN: usize = 65_536;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(h: HANDLE, buf: *mut u16, len: u32, flags: u32) -> u32;
    }
    let handle = file.as_raw_handle();
    let query = |buf: &mut [u16]| -> usize {
        let Ok(cap) = u32::try_from(buf.len()) else { return 0 };
        // SAFETY: `handle` stays live for this call; `buf` holds `cap` writable UTF-16 code units.
        let len = unsafe { GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), cap, 0) };
        len as usize
    };
    let mut stack_buf = [0u16; STACK_UTF16_LEN];
    let len = query(&mut stack_buf);
    if len == 0 { return None; }
    if len < stack_buf.len() {
        return Some(PathBuf::from(OsString::from_wide(&stack_buf[..len])));
    }
    let mut heap_buf = Vec::new();
    let mut needed = len.saturating_add(1);
    for _ in 0..4 {
        if needed > MAX_UTF16_LEN { return None; }
        heap_buf.resize(needed, 0);
        let got = query(&mut heap_buf);
        if got == 0 { return None; }
        if got < heap_buf.len() {
            return Some(PathBuf::from(OsString::from_wide(&heap_buf[..got])));
        }
        needed = got.saturating_add(1);
    }
    None
}

/// Resolves the canonical path of an open descriptor via `fcntl(F_GETPATH)` (preserving APFS
/// firmlinks so `/System/Library/AssetsV2/...` matches `std::fs::canonicalize`).
#[cfg(target_vendor = "apple")]
fn canonical_path_of_file(file: &std::fs::File, _path: &Path, meta: &std::fs::Metadata) -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt, io::AsRawFd};
    if meta.nlink() == 0 { return None; }
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: `file` stays live for this call; `F_GETPATH` writes a NUL-terminated path into a
    // caller-supplied buffer of at least `PATH_MAX` bytes.
    let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr().cast::<libc::c_char>()) };
    if rc < 0 { return None; }
    let bytes = CStr::from_bytes_until_nul(&buf).ok()?.to_bytes();
    if bytes.is_empty() { return None; }
    Some(PathBuf::from(OsStr::from_bytes(bytes)))
}

/// Resolves the canonical path of an open descriptor via `/proc/self/fd/<fd>`, rejecting unlinked
/// entries and falling back to `(st_dev, st_ino)`-verified `std::fs::canonicalize` without `/proc`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn canonical_path_of_file(file: &std::fs::File, path: &Path, meta: &std::fs::Metadata) -> Option<PathBuf> {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt, io::AsRawFd};
    if meta.nlink() == 0 { return None; }
    match std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())) {
        Ok(target) => if is_live_proc_fd_target(target.as_os_str().as_bytes()) { Some(target) } else { None },
        Err(_) => canonical_path_matching_inode(path, meta),
    }
}

#[cfg(all(unix, not(target_vendor = "apple"), not(any(target_os = "linux", target_os = "android"))))]
fn canonical_path_of_file(_file: &std::fs::File, path: &Path, meta: &std::fs::Metadata) -> Option<PathBuf> {
    canonical_path_matching_inode(path, meta)
}

#[cfg(not(any(unix, windows, target_arch = "wasm32")))]
fn canonical_path_of_file(_file: &std::fs::File, _path: &Path, _meta: &std::fs::Metadata) -> Option<PathBuf> {
    None
}

/// Opens `path` read-only (`O_NONBLOCK` on Unix so a symlink to a FIFO never blocks) and copies it
/// into a bounded owned [`FontBlob`], returning `None` if unreadable, non-regular, empty, or over
/// [`MAX_FONT_FILE_BYTES`].
#[cfg(not(target_arch = "wasm32"))]
fn read_file_bounded(path: &Path) -> Option<FontBlob> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() { return None; }
    read_bounded(&file, checked_font_file_len(meta.len())?)
}

#[cfg(not(target_arch = "wasm32"))]
fn map_or_read_bounded(file: &std::fs::File, len: usize, allow_mmap: bool) -> Option<FontBlob> {
    if allow_mmap {
        if let Some(blob) = map_readonly(file, len) { return Some(blob); }
    }
    read_bounded(file, len)
}

/// Loads an already-opened regular non-reparse file, skipping canonical-path lookup below
/// [`MMAP_THRESHOLD`] and verifying immutability from the live handle at or above it.
#[cfg(not(target_arch = "wasm32"))]
fn load_opened_regular(file: &std::fs::File, path: &Path, meta: &std::fs::Metadata) -> Option<FontBlob> {
    let len = checked_font_file_len(meta.len())?;
    let allow_mmap = meta.len() >= MMAP_THRESHOLD
        && canonical_path_of_file(file, path, meta)
            .as_deref()
            .is_some_and(|canonical| is_immutable_canonical_system_font(canonical, meta));
    map_or_read_bounded(file, len, allow_mmap)
}

/// Fallback for final-component symlinks and Windows reparse points: canonicalizes `path` first so
/// links to immutable OS system fonts still map after re-opening with [`open_readonly_no_follow`].
#[cfg(not(target_arch = "wasm32"))]
fn load_via_canonical_fallback(path: &Path) -> Option<FontBlob> {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        if is_immutable_canonical_system_font_path(&canonical) {
            if let Ok(file) = open_readonly_no_follow(&canonical) {
                let meta = file.metadata().ok()?;
                if is_regular_non_reparse(&meta) {
                    let len = checked_font_file_len(meta.len())?;
                    let allow_mmap = meta.len() >= MMAP_THRESHOLD
                        && is_immutable_canonical_system_font(&canonical, &meta);
                    return map_or_read_bounded(&file, len, allow_mmap);
                }
            }
        }
    }
    read_file_bounded(path)
}

/// Loads `path` read-only into a [`FontBlob`].
///
/// Opens `path` once without following a final-component symlink (`O_NOFOLLOW | O_NONBLOCK` on
/// Unix, `FILE_FLAG_OPEN_REPARSE_POINT` on Windows) and rejects empty, non-regular, or `> 256 MiB`
/// files from handle metadata. Regular files `< 16 KiB` read directly without canonicalization.
/// Files `>= 16 KiB` resolve their canonical path from the live handle (`GetFinalPathNameByHandleW`
/// on Windows, `F_GETPATH` on Apple, `/proc/self/fd` with `(st_dev, st_ino)` fallback on
/// Linux/Android, and `(st_dev, st_ino)`-verified canonicalization on other Unix) and map read-only
/// only inside immutable OS system font directories. Final-component symlinks and Windows reparse
/// points retry via [`load_via_canonical_fallback`] (relying on the OS-owned-directory invariant
/// without re-checking `nlink()`); direct opens already unlinked in their metadata snapshot, as
/// well as mutable or unmappable files, copy into bounded owned memory to avoid concurrent-truncation SIGBUS.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_file(path: &Path) -> Option<FontBlob> {
    match open_readonly_no_follow(path) {
        Ok(file) => {
            let meta = file.metadata().ok()?;
            if is_regular_non_reparse(&meta) {
                return load_opened_regular(&file, path, &meta);
            }
            let retry_reparse = is_reparse_point(&meta);
            drop(file);
            if retry_reparse { load_via_canonical_fallback(path) } else { None }
        }
        Err(err) if is_nofollow_symlink_error(&err) => load_via_canonical_fallback(path),
        Err(_) => None,
    }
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

    // SAFETY: `load_file` only calls `map_readonly` on a descriptor opened with
    // `O_NOFOLLOW | O_NONBLOCK`, confirmed regular via `fstat` (`file.metadata()`), whose canonical
    // path—resolved from the live descriptor (or pre-open on the symlink fallback)—and live
    // metadata passed `is_immutable_canonical_system_font`,
    // preventing a mutable symlink swap at the caller's path from redirecting `mmap` to a
    // user-writable file. Because the canonical directory tree is OS-owned (a read-only system
    // volume, SIP-protected tree, root-owned read-only `/nix/store` or `/gnu/store` package store,
    // or root-owned atomically replaced directory such as Apple MobileAsset font payloads), the
    // read-only (`PROT_READ`, `MAP_PRIVATE`) mapping stays valid while OS protections hold and
    // outlives every borrowed slice via `Arc`.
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

    // SAFETY: `file` is a valid open descriptor opened with `O_NOFOLLOW | O_NONBLOCK`, confirmed
    // regular via `fstat`, and verified immutable via its live canonical path (or pre-open on the
    // symlink fallback);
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

    // SAFETY: `load_file` only calls `map_readonly` on a handle opened with
    // `FILE_FLAG_OPEN_REPARSE_POINT`, confirmed regular non-reparse via `file.metadata()`, whose
    // canonical `%SystemRoot%\Fonts` path—resolved from the live handle (or pre-open on the
    // reparse-point fallback)—passed `is_immutable_canonical_system_font_path`,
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

    // SAFETY: `file` is a valid open file handle opened with `FILE_FLAG_OPEN_REPARSE_POINT`,
    // confirmed regular non-reparse, and verified immutable via its live canonical
    // `%SystemRoot%\Fonts` path (or pre-open on the reparse-point fallback); `0 < len <= MAX_FONT_FILE_BYTES`.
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

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod single_open_tests {
    use std::path::PathBuf;

    use super::{MMAP_THRESHOLD, is_live_proc_fd_target, load_file};

    fn fresh_temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rune-mmap-{tag}-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn canonical_path_of_file_matches_canonicalize_for_regular_file() {
        use super::{canonical_path_of_file, is_regular_non_reparse, open_readonly_no_follow};

        let dir = fresh_temp_dir("canonical");
        let file_path = dir.join("regular.ttf");
        std::fs::write(&file_path, [0x3Cu8; 64]).expect("write regular file");

        let file = open_readonly_no_follow(&file_path).expect("open regular file");
        let meta = file.metadata().expect("read file metadata");
        assert!(is_regular_non_reparse(&meta));
        let expected = std::fs::canonicalize(&file_path).expect("canonicalize regular file");
        assert_eq!(canonical_path_of_file(&file, &file_path, &meta), Some(expected));

        drop(file);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn proc_fd_deleted_and_pseudo_targets_are_rejected() {
        for accepted in [
            b"/usr/share/fonts/DejaVuSans.ttf".as_slice(),
            b"/system/fonts/Roboto-Regular.ttf".as_slice(),
            b"/tmp/font.otf".as_slice(),
        ] {
            assert!(is_live_proc_fd_target(accepted));
        }
        for rejected in [
            b"/usr/share/fonts/DejaVuSans.ttf (deleted)".as_slice(),
            b"/ (deleted)".as_slice(),
            b" (deleted)".as_slice(),
            b"//deleted".as_slice(),
            b"".as_slice(),
            b"relative/font.ttf".as_slice(),
            b"anon_inode:[eventfd]".as_slice(),
            b"pipe:[12345]".as_slice(),
            b"memfd:font (deleted)".as_slice(),
        ] {
            assert!(!is_live_proc_fd_target(rejected));
        }
    }

    #[test]
    fn small_empty_missing_and_dir_paths_behave_as_expected() {
        let dir = fresh_temp_dir("small");
        let small_path = dir.join("small.ttf");
        let empty_path = dir.join("empty.ttf");
        let small_bytes = vec![0x42u8; (MMAP_THRESHOLD as usize) - 1];
        std::fs::write(&small_path, &small_bytes).expect("write small file");
        std::fs::write(&empty_path, b"").expect("write empty file");

        let loaded = load_file(&small_path).expect("small file loads");
        assert_eq!(loaded.data(), small_bytes.as_slice());
        assert!(load_file(&empty_path).is_none());
        assert!(load_file(&dir).is_none());
        assert!(load_file(&dir.join("missing.ttf")).is_none());

        #[cfg(unix)]
        {
            use super::{canonical_path_of_file, load_opened_regular, open_readonly_no_follow};

            // Unlinking proves `< MMAP_THRESHOLD` reads directly from the open descriptor without
            // resolving a canonical path.
            let file = open_readonly_no_follow(&small_path).expect("open small file");
            std::fs::remove_file(&small_path).expect("unlink small file");
            let meta = file.metadata().expect("metadata after unlink");
            assert!(canonical_path_of_file(&file, &small_path, &meta).is_none());
            let direct = load_opened_regular(&file, &small_path, &meta)
                .expect("small unlinked descriptor still reads");
            assert_eq!(direct.data(), small_bytes.as_slice());
            drop(file);
        }

        drop(std::fs::remove_dir_all(&dir));
    }

    #[cfg(unix)]
    #[test]
    fn unix_unlinked_large_descriptor_rejects_canonical_and_reads_owned() {
        use super::{canonical_path_of_file, load_opened_regular, open_readonly_no_follow};

        let dir = fresh_temp_dir("unlinked-large");
        let file_path = dir.join("large.ttf");
        let payload = vec![0x7Eu8; (MMAP_THRESHOLD as usize) + 64];
        std::fs::write(&file_path, &payload).expect("write large file");

        let file = open_readonly_no_follow(&file_path).expect("open large file");
        std::fs::remove_file(&file_path).expect("unlink large file");
        let meta = file.metadata().expect("metadata after unlink");
        assert!(canonical_path_of_file(&file, &file_path, &meta).is_none());
        let loaded = load_opened_regular(&file, &file_path, &meta)
            .expect("unlinked large file falls back to bounded read");
        assert_eq!(loaded.data(), payload.as_slice());

        drop(file);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[cfg(unix)]
    #[test]
    fn unix_final_and_intermediate_symlinks_load_expected_bytes() {
        use std::os::unix::fs::symlink;

        use super::{canonical_path_of_file, open_readonly_no_follow};

        let dir = fresh_temp_dir("symlink-fallback");
        let sub = dir.join("sub");
        let sub_link = dir.join("sub-link");
        std::fs::create_dir_all(&sub).expect("create subdir");
        symlink(&sub, &sub_link).expect("create dir symlink");

        let small_target = sub.join("small.ttf");
        let large_target = sub.join("large.ttf");
        let small_link = dir.join("small-link.ttf");
        let large_link = dir.join("large-link.ttf");
        let dangling_link = dir.join("dangling.ttf");
        let small_bytes = vec![0x11u8; 128];
        let large_bytes = vec![0x22u8; (MMAP_THRESHOLD as usize) + 128];
        std::fs::write(&small_target, &small_bytes).expect("write small target");
        std::fs::write(&large_target, &large_bytes).expect("write large target");
        symlink(&small_target, &small_link).expect("symlink small");
        symlink(&large_target, &large_link).expect("symlink large");
        symlink(dir.join("absent.ttf"), &dangling_link).expect("symlink dangling");

        // Intermediate symlink opens directly in one call without hitting the fallback.
        let via_dir = sub_link.join("large.ttf");
        let file = open_readonly_no_follow(&via_dir).expect("open through dir symlink");
        let meta = file.metadata().expect("metadata through dir symlink");
        let expected = std::fs::canonicalize(&via_dir).expect("canonicalize via dir symlink");
        assert_eq!(canonical_path_of_file(&file, &via_dir, &meta), Some(expected));
        drop(file);

        assert_eq!(load_file(&via_dir).expect("load via dir symlink").data(), large_bytes.as_slice());
        assert_eq!(load_file(&small_link).expect("load small symlink").data(), small_bytes.as_slice());
        assert_eq!(load_file(&large_link).expect("load large symlink").data(), large_bytes.as_slice());
        assert!(load_file(&dangling_link).is_none());

        drop(std::fs::remove_dir_all(&dir));
    }

    #[cfg(all(unix, not(target_vendor = "apple")))]
    #[test]
    fn unix_inode_fallback_matches_same_file_and_rejects_mismatch() {
        use super::{canonical_path_matching_inode, open_readonly_no_follow};

        let dir = fresh_temp_dir("inode-fallback");
        let a = dir.join("a.ttf");
        let b = dir.join("b.ttf");
        std::fs::write(&a, [1u8; 32]).expect("write a");
        std::fs::write(&b, [2u8; 32]).expect("write b");

        let file_a = open_readonly_no_follow(&a).expect("open a");
        let meta_a = file_a.metadata().expect("metadata a");
        let expected_a = std::fs::canonicalize(&a).expect("canonicalize a");
        assert_eq!(canonical_path_matching_inode(&a, &meta_a), Some(expected_a));
        assert!(canonical_path_matching_inode(&b, &meta_a).is_none());

        drop(file_a);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[cfg(unix)]
    #[test]
    fn unix_fifo_and_symlink_to_fifo_return_none_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::{ffi::OsStrExt, fs::symlink};

        let dir = fresh_temp_dir("fifo");
        let fifo = dir.join("pipe.ttf");
        let link = dir.join("pipe-link.ttf");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).expect("fifo path has no NUL");
        // SAFETY: `c_fifo` is a valid NUL-terminated path for the duration of `mkfifo`.
        let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());
        symlink(&fifo, &link).expect("symlink fifo");

        assert!(load_file(&fifo).is_none());
        assert!(load_file(&link).is_none());

        drop(std::fs::remove_dir_all(&dir));
    }
}
