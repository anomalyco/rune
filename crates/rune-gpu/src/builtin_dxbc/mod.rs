//! Precompiled offline DXBC SM 5.1 shader archive reader and registry for DX12 backends.
//!
//! Built-in shaders across `rune-render`, `rune-gpu`, `rune-fx`, `rune-light`, `rune-media`, and
//! `rune` tooling are precompiled offline on Windows by `tools/shader-precompile --dxbc`
//! (`scripts/precompile-dxbc-shaders.ps1`) into deduplicated `.dxbc` archives with sorted lookup
//! tables:
//! - Flat core (`builtin_flat_dx12.dxbc`): minimal always-linked flat shaders (`rect_fast` and
//!   `glyph_compact_unfaded`), embedded directly in `rune-gpu` on Windows.
//! - Uber (`uber_dx12.dxbc`): full uber (classic, Windfoil, dual-source), pinned per-kind,
//!   compact/LCD glyph, fast-image, and blit/clear shaders, registered lazily via
//!   [`register_uber_dxbc_library`] so flat-only binaries dead-strip them under ThinLTO/FatLTO.
//! - Effects (`effects_dx12.dxbc`): offscreen layer-effects, backdrop-blur, `layer_blur`
//!   override specializations, mipmap, and headless/virtual-desktop tooling shaders, registered
//!   lazily via [`register_effects_dxbc_library`] so flat-frame binaries dead-strip them under
//!   Thin LTO.
//! - Companion crates (`fx_dx12.dxbc`, `light_dx12.dxbc`, `surface_dx12.dxbc`, `grade_dx12.dxbc`):
//!   registered lazily via [`register_builtin_dxbc_library`] when their renderers initialize.
//!
//! Lookups accept either raw WGSL (LF or CRLF normalized identically) or pre-hashed
//! `"b3:<64-hex>"` sentinels emitted by `crates/rune-render/build.rs`, returning zero-copy
//! `&'static [u8]` DXBC container slices without loading `d3dcompiler_47.dll`.
//!
//! Outside Windows, `test`, and the `test-shader-archives` feature, the registry statics and
//! lookup logic compile out into zero-static `#[inline(always)]` no-op stubs so non-Windows
//! builds never pull in `.dxbc` bytes or registry state.

#![forbid(unsafe_code)]

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
use std::cell::Cell;
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
use std::sync::OnceLock;
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
use rune_core::sync::RwLock;

pub use crate::shader_hash::archive_blake3_hex;
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
use crate::shader_hash::{source_hash, variant_key};

/// FourCC magic header shared by FXC DXBC containers (`"DXBC"`).
pub const DXBC_MAGIC: &[u8; 4] = b"DXBC";
/// Minimum valid DXBC container byte length.
pub const DXBC_MIN_LEN: usize = 32;

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test))]
pub(crate) mod table;

/// Sorted lookup entry pointing into a packed `.dxbc` archive.
///
/// `key` is `"<32-hex>:<entry_point>"` (base shader lookup) or
/// `"<32-hex>|k1=v1,k2=v2:<entry_point>"` (override-specialized variant such as `layer_blur.wgsl`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinDxbcEntry {
    pub key: &'static str,
    pub byte_offset: u32,
    pub byte_len: u32,
}

impl BuiltinDxbcEntry {
    /// Slices and validates the DXBC blob referenced by this entry inside `archive`.
    #[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
    #[inline]
    pub fn slice_from(self, archive: &[u8]) -> Option<&[u8]> {
        let start = self.byte_offset as usize;
        let len = self.byte_len as usize;
        let end = start.checked_add(len)?;
        let blob = archive.get(start..end)?;
        if blob.len() < DXBC_MIN_LEN || &blob[..4] != DXBC_MAGIC {
            return None;
        }
        Some(blob)
    }

    /// Slices and validates the DXBC blob referenced by this entry inside `archive`.
    #[cfg(not(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives")))]
    #[inline(always)]
    pub fn slice_from(self, _archive: &[u8]) -> Option<&[u8]> {
        let _ = self;
        None
    }
}

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test))]
static FLAT_CORE_ARCHIVE: &[u8] = include_bytes!("../shaders/builtin_flat_dx12.dxbc");

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
#[derive(Clone, Copy)]
struct RegisteredDxbcLibrary {
    archive: &'static [u8],
    entries: &'static [BuiltinDxbcEntry],
}

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
static EXTRA_COUNT: AtomicUsize = AtomicUsize::new(0);
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
static EXTRA_LIBRARIES: RwLock<Vec<RegisteredDxbcLibrary>> = RwLock::new(Vec::new());
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
static MISSES: AtomicUsize = AtomicUsize::new(0);

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
rune_core::tls::thread_local! {
    static FORCE_ENABLED: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Temporarily overrides precompiled DXBC archive lookups on the calling thread without mutating
/// the process environment.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
#[doc(hidden)]
pub fn with_enabled<R>(enabled: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            FORCE_ENABLED.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(FORCE_ENABLED.with(|c| c.replace(Some(enabled))));
    f()
}

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
fn enabled() -> bool {
    FORCE_ENABLED.with(Cell::get).unwrap_or_else(|| {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| !rune_core::env::flag("RUNE_DISABLE_DXBC"))
    })
}

/// Canonical lookup key for `(hash, constants, entry_point)`.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
pub fn stage_key(
    hash: &rune_core::blake3::Hash,
    constants: &[(&str, f64)],
    entry_point: &str,
) -> String {
    let mut base = variant_key(hash, constants);
    base.push(':');
    base.push_str(entry_point);
    base
}

/// Registers a crate-local precompiled DXBC SM 5.1 archive and its sorted lookup table.
///
/// Called lazily at crate initialization by companion crates (`rune-fx`, `rune-light`,
/// `rune-media`) and by [`register_effects_dxbc_library`] so binaries that never construct those
/// subsystems dead-strip their `.dxbc` bytes completely under Thin LTO. Idempotent when called
/// repeatedly with the same static slices.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
pub fn register_builtin_dxbc_library(
    archive: &'static [u8],
    entries: &'static [BuiltinDxbcEntry],
) {
    if archive.len() < DXBC_MIN_LEN || &archive[..4] != DXBC_MAGIC || entries.is_empty() {
        return;
    }
    let mut libs = EXTRA_LIBRARIES.write();
    if libs.iter().any(|existing| {
        std::ptr::eq(existing.archive, archive) && std::ptr::eq(existing.entries, entries)
    }) {
        return;
    }
    libs.push(RegisteredDxbcLibrary { archive, entries });
    EXTRA_COUNT.store(libs.len(), Ordering::Release);
}

/// Lazily registers Rune's precompiled uber, pinned, LCD glyph, and blit/clear DXBC SM 5.1
/// archive (`uber_dx12.dxbc`).
///
/// Flat-only binaries that never reference this call allow ThinLTO/FatLTO to dead-strip
/// `uber_dx12.dxbc` and `UBER_ENTRIES` completely. Idempotent; no-op on non-Windows targets
/// or when the `uber-shaders` feature is disabled outside tests.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
#[inline]
pub fn register_uber_dxbc_library() {
    #[cfg(all(any(all(target_os = "windows", feature = "dx12-backend"), test), any(feature = "uber-shaders", test)))]
    {
        static UBER_ARCHIVE: &[u8] = include_bytes!("../shaders/uber_dx12.dxbc");
        static REGISTERED: OnceLock<()> = OnceLock::new();
        REGISTERED.get_or_init(|| {
            register_builtin_dxbc_library(UBER_ARCHIVE, table::UBER_ENTRIES);
        });
    }
}

/// Lazily registers Rune's precompiled offscreen layer-effects, backdrop-blur, mipmap, and
/// tooling DXBC SM 5.1 archive (`effects_dx12.dxbc`).
///
/// Flat-frame binaries that never touch offscreen layers, backdrop blur, or mipmaps never call
/// this, letting Thin LTO dead-strip `effects_dx12.dxbc` and `EFFECTS_ENTRIES`. Idempotent;
/// no-op on non-Windows targets or when the `effects-shaders` feature is disabled outside tests.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
#[inline]
pub fn register_effects_dxbc_library() {
    #[cfg(all(
        any(all(target_os = "windows", feature = "dx12-backend"), test),
        any(feature = "effects-shaders", test),
    ))]
    {
        static EFFECTS_ARCHIVE: &[u8] = include_bytes!("../shaders/effects_dx12.dxbc");
        static REGISTERED: OnceLock<()> = OnceLock::new();
        REGISTERED.get_or_init(|| {
            register_builtin_dxbc_library(EFFECTS_ARCHIVE, table::EFFECTS_ENTRIES);
        });
    }
}

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
fn find_in_table(
    archive: &'static [u8],
    entries: &'static [BuiltinDxbcEntry],
    key: &str,
) -> Option<&'static [u8]> {
    let idx = entries.binary_search_by(|e| e.key.cmp(key)).ok()?;
    entries[idx].slice_from(archive)
}

/// Looks up a precompiled DXBC SM 5.1 blob by its exact table `key`.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
pub fn lookup_builtin_dxbc_key(key: &str) -> Option<&'static [u8]> {
    if !enabled() {
        return None;
    }
    #[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test))]
    if let Some(blob) = find_in_table(FLAT_CORE_ARCHIVE, table::FLAT_ENTRIES, key) {
        return Some(blob);
    }
    if EXTRA_COUNT.load(Ordering::Acquire) == 0 {
        MISSES.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let libs = EXTRA_LIBRARIES.read();
    for lib in libs.iter() {
        if let Some(blob) = find_in_table(lib.archive, lib.entries, key) {
            return Some(blob);
        }
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    None
}

/// Looks up a precompiled DXBC SM 5.1 blob by precomputed WGSL BLAKE3 `hash` and `entry_point`.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
#[inline]
pub fn lookup_builtin_dxbc_by_hash(
    hash: &rune_core::blake3::Hash,
    entry_point: &str,
) -> Option<&'static [u8]> {
    let key = stage_key(hash, &[], entry_point);
    lookup_builtin_dxbc_key(&key)
}

/// Looks up a precompiled DXBC SM 5.1 blob by precomputed WGSL BLAKE3 `hash`, `entry_point`, and
/// optional pipeline override `constants`.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
#[inline]
pub fn lookup_builtin_dxbc_by_hash_with_constants(
    hash: &rune_core::blake3::Hash,
    entry_point: &str,
    constants: &[(&str, f64)],
) -> Option<&'static [u8]> {
    let key = stage_key(hash, constants, entry_point);
    lookup_builtin_dxbc_key(&key)
}

/// Looks up a precompiled DXBC SM 5.1 blob for `wgsl` (raw WGSL source or `"b3:<64-hex>"`
/// sentinel) and `entry_point`.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
#[inline]
pub fn lookup_builtin_dxbc(wgsl: &str, entry_point: &str) -> Option<&'static [u8]> {
    let hash = source_hash(wgsl);
    lookup_builtin_dxbc_by_hash(&hash, entry_point)
}

/// Looks up a precompiled DXBC SM 5.1 blob for `wgsl` (raw WGSL source or `"b3:<64-hex>"`
/// sentinel), `entry_point`, and override `constants`.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
#[inline]
pub fn lookup_builtin_dxbc_with_constants(
    wgsl: &str,
    entry_point: &str,
    constants: &[(&str, f64)],
) -> Option<&'static [u8]> {
    let hash = source_hash(wgsl);
    lookup_builtin_dxbc_by_hash_with_constants(&hash, entry_point, constants)
}

/// Total number of failed precompiled DXBC lookups in this process.
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives"))]
#[doc(hidden)]
#[inline]
pub fn dxbc_misses() -> usize {
    MISSES.load(Ordering::Relaxed)
}

#[cfg(not(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives")))]
#[rustfmt::skip]
mod stub {
    use rune_core::blake3::Hash;
    use super::BuiltinDxbcEntry;

    #[inline(always)] pub fn stage_key(_: &Hash, _: &[(&str, f64)], _: &str) -> String { String::new() }
    #[inline(always)] pub fn register_builtin_dxbc_library(_: &'static [u8], _: &'static [BuiltinDxbcEntry]) {}
    #[inline(always)] pub fn register_uber_dxbc_library() {}
    #[inline(always)] pub fn register_effects_dxbc_library() {}
    #[inline(always)] pub fn lookup_builtin_dxbc_key(_: &str) -> Option<&'static [u8]> { None }
    #[inline(always)] pub fn lookup_builtin_dxbc_by_hash(_: &Hash, _: &str) -> Option<&'static [u8]> { None }
    #[inline(always)] pub fn lookup_builtin_dxbc_by_hash_with_constants(_: &Hash, _: &str, _: &[(&str, f64)]) -> Option<&'static [u8]> { None }
    #[inline(always)] pub fn lookup_builtin_dxbc(_: &str, _: &str) -> Option<&'static [u8]> { None }
    #[inline(always)] pub fn lookup_builtin_dxbc_with_constants(_: &str, _: &str, _: &[(&str, f64)]) -> Option<&'static [u8]> { None }
    #[doc(hidden)] #[inline(always)] pub fn with_enabled<R>(_: bool, f: impl FnOnce() -> R) -> R { f() }
    #[doc(hidden)] #[inline(always)] pub fn dxbc_misses() -> usize { 0 }
}
#[cfg(not(any(all(target_os = "windows", feature = "dx12-backend"), test, feature = "test-shader-archives")))]
pub use stub::*;

#[cfg(test)]
pub(crate) fn flat_archive() -> &'static [u8] {
    FLAT_CORE_ARCHIVE
}

#[cfg(test)]
pub(crate) fn registered_occurrences(
    archive: &'static [u8],
    entries: &'static [BuiltinDxbcEntry],
) -> usize {
    EXTRA_LIBRARIES
        .read()
        .iter()
        .filter(|existing| {
            std::ptr::eq(existing.archive, archive) && std::ptr::eq(existing.entries, entries)
        })
        .count()
}

#[cfg(test)]
mod tests;
