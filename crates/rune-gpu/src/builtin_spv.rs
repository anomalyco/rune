//! Precompiled offline SPIR-V 1.3 shader archive reader and registry for Vulkan backends.
//!
//! Built-in shaders across `rune-render`, `rune-gpu`, `rune-fx`, `rune-light`, and `rune-media`
//! are precompiled offline by `tools/shader-precompile` (`scripts/precompile-spv-shaders.sh`)
//! into word-aligned `.spv` archives with sorted lookup tables:
//! - Flat core (`builtin_flat_vulkan.spv`): minimal always-linked flat shaders (`rect_fast` and
//!   `glyph_compact_unfaded`), embedded directly in `rune-gpu` on Linux and Android.
//! - Uber (`uber_vulkan.spv`): full uber (classic, Windfoil, dual-source), Vulkan pinned,
//!   compact/LCD glyph, fast-image, and blit/clear shaders, registered lazily via
//!   [`register_uber_spv_library`] so flat-only binaries dead-strip them under ThinLTO/FatLTO.
//! - Effects (`effects_vulkan.spv`): offscreen layer-effects, backdrop-blur, `layer_blur`
//!   override specializations, and mipmap shaders, registered lazily via
//!   [`register_effects_spv_library`] so flat-frame binaries dead-strip them under Thin LTO.
//! - Companion crates (`fx_vulkan.spv`, `light_vulkan.spv`, `video_vulkan.spv`): registered
//!   lazily via [`register_builtin_spv_library`] when their renderers initialize.
//!
//! Lookups accept either raw WGSL (LF or CRLF normalized identically) or pre-hashed
//! `"b3:<64-hex>"` sentinels emitted by `crates/rune-render/build.rs` on WGSL-compiler-free
//! native builds, returning zero-copy `&'static [u32]` SPIR-V word slices.

use std::fmt::Write as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_core::sync::RwLock;

/// SPIR-V binary magic word (`0x07230203`).
pub const SPIRV_MAGIC: u32 = 0x0723_0203;

/// SPIR-V 1.3 header version word (`(1 << 16) | (3 << 8)`).
pub const SPIRV_VERSION_1_3: u32 = 0x0001_0300;

#[cfg(any(target_os = "linux", target_os = "android", test))]
#[path = "spv_table.rs"]
pub(crate) mod spv_table;

/// 4-byte aligned wrapper for static `include_bytes!(...)` SPIR-V archives.
///
/// Storing `static ARCHIVE: &AlignedSpv<[u8]> = &AlignedSpv(*include_bytes!("..."));` guarantees
/// 4-byte `.rodata` alignment so [`AlignedSpv::as_words`] borrows `&'static [u32]` directly via
/// `bytemuck::cast_slice` with zero copies and zero `unsafe` code.
#[repr(C, align(4))]
pub struct AlignedSpv<T: ?Sized>(pub T);

impl AlignedSpv<[u8]> {
    /// Raw little-endian SPIR-V archive bytes.
    #[inline]
    pub const fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Zero-copy view of the 4-byte-aligned SPIR-V archive as little-endian `u32` words.
    ///
    /// Returns an empty slice when the byte length is not a multiple of 4 or on big-endian
    /// targets so non-Vulkan big-endian builds stay clean.
    #[inline]
    pub fn as_words(&self) -> &[u32] {
        #[cfg(target_endian = "little")]
        {
            if self.0.len() % 4 != 0 {
                return &[];
            }
            bytemuck::cast_slice(&self.0)
        }
        #[cfg(target_endian = "big")]
        {
            &[]
        }
    }

    /// Slices and validates the SPIR-V module referenced by `entry`.
    #[inline]
    pub fn slice_entry(&self, entry: BuiltinSpvEntry) -> Option<&[u32]> {
        if cfg!(target_endian = "big") || self.0.len() % 4 != 0 {
            return None;
        }
        let words = self.as_words();
        let start = entry.word_offset as usize;
        let len = entry.word_len as usize;
        let end = start.checked_add(len)?;
        let module = words.get(start..end)?;
        if module.len() < 5 || module[0] != SPIRV_MAGIC {
            return None;
        }
        Some(module)
    }
}

/// Sorted lookup entry pointing into a word-aligned `.spv` archive.
///
/// `key` is the 32-hex-char BLAKE3 prefix of normalized LF WGSL (for base shader lookups) or
/// `"<32-hex>|k1=v1,k2=v2"` (for override-specialized variants such as `layer_blur.wgsl`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinSpvEntry {
    pub key: &'static str,
    pub word_offset: u32,
    pub word_len: u32,
}

#[cfg(any(target_os = "linux", target_os = "android", test))]
static FLAT_CORE_ARCHIVE: &AlignedSpv<[u8]> =
    &AlignedSpv(*include_bytes!("shaders/builtin_flat_vulkan.spv"));

#[derive(Clone, Copy)]
struct RegisteredSpvLibrary {
    archive: &'static AlignedSpv<[u8]>,
    entries: &'static [BuiltinSpvEntry],
}

/// Fast-path count of registered crate-local `.spv` archives so core-only lookups skip the lock.
static EXTRA_COUNT: AtomicUsize = AtomicUsize::new(0);
static EXTRA_LIBRARIES: RwLock<Vec<RegisteredSpvLibrary>> = RwLock::new(Vec::new());

/// Lookups that found no precompiled SPIR-V entry.
static MISSES: AtomicUsize = AtomicUsize::new(0);

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !rune_core::env::flag("RUNE_DISABLE_SPV"))
}

/// Parses a pre-hashed `"b3:<64 lowercase hex>"` sentinel into its 32-byte BLAKE3 digest.
///
/// Emitted by `crates/rune-render/build.rs` on WGSL-compiler-free native builds so built-in
/// shader lookups match precompiled archives without embedding raw WGSL source strings.
pub fn parse_prebuilt_blake3(source: &str) -> Option<rune_core::blake3::Hash> {
    let hex = source.strip_prefix("b3:")?;
    if hex.len() != 64 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; 32];
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let hi = nibble(pair[0])?;
        let lo = nibble(pair[1])?;
        *slot = (hi << 4) | lo;
    }
    Some(rune_core::blake3::Hash::from_bytes(out))
}

/// Computes the canonical BLAKE3 digest of `source` with `\r\n` and standalone `\r` normalized
/// to `\n`.
///
/// Pre-hashed `"b3:<64-hex>"` sentinels decode directly without hashing.
pub fn source_hash(source: &str) -> rune_core::blake3::Hash {
    if let Some(prehashed) = parse_prebuilt_blake3(source) {
        return prehashed;
    }
    let bytes = source.as_bytes();
    if !bytes.contains(&b'\r') {
        return rune_core::blake3::hash(bytes);
    }
    let mut hasher = rune_core::blake3::Hasher::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            if start < i {
                hasher.update(&bytes[start..i]);
            }
            hasher.update(b"\n");
            i += if i + 1 < bytes.len() && bytes[i + 1] == b'\n' { 2 } else { 1 };
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        hasher.update(&bytes[start..]);
    }
    hasher.finalize()
}

/// 32-hex-char BLAKE3 key prefix used in sorted `.spv` lookup tables.
#[inline]
pub fn short_hash(hash: &rune_core::blake3::Hash) -> String {
    hash.to_hex()[..32].to_owned()
}

/// Canonical lookup key for `(hash, constants)`: `short_hash(hash)` when `constants` is empty,
/// or `"<32-hex>|k1=v1,k2=v2"` with constant names sorted lexicographically, duplicate keys
/// deduplicated keeping the last value, and `-0.0` normalized to `0.0`.
pub fn variant_key(hash: &rune_core::blake3::Hash, constants: &[(&str, f64)]) -> String {
    let hex = hash.to_hex();
    let short = &hex[..32];
    if constants.is_empty() {
        return short.to_owned();
    }
    let mut sorted: Vec<(usize, &str, f64)> = constants
        .iter()
        .enumerate()
        .map(|(orig_idx, &(k, v))| (orig_idx, k, if v == 0.0 { 0.0 } else { v }))
        .collect();
    sorted.sort_unstable_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(&b.0)));
    let mut write_idx = 0usize;
    for read_idx in 0..sorted.len() {
        if write_idx > 0 && sorted[write_idx - 1].1 == sorted[read_idx].1 {
            sorted[write_idx - 1] = sorted[read_idx];
        } else {
            sorted[write_idx] = sorted[read_idx];
            write_idx += 1;
        }
    }
    sorted.truncate(write_idx);
    let mut key = String::with_capacity(short.len() + 1 + sorted.len() * 12);
    key.push_str(short);
    key.push('|');
    for (idx, &(_, name, val)) in sorted.iter().enumerate() {
        if idx > 0 {
            key.push(',');
        }
        write!(&mut key, "{name}={val}").ok();
    }
    key
}

/// Registers a crate-local precompiled SPIR-V 1.3 archive and its sorted lookup table.
///
/// Called lazily at crate initialization by companion crates (`rune-fx`, `rune-light`,
/// `rune-media`) and by [`register_effects_spv_library`] so binaries that never construct those
/// subsystems dead-strip their `.spv` bytes completely under Thin LTO. Idempotent when called
/// repeatedly with the same static slices.
pub fn register_builtin_spv_library(
    archive: &'static AlignedSpv<[u8]>,
    entries: &'static [BuiltinSpvEntry],
) {
    let bytes = archive.as_bytes();
    if bytes.len() < 20 || bytes.len() % 4 != 0 || entries.is_empty() {
        return;
    }
    let mut libs = EXTRA_LIBRARIES.write();
    if libs.iter().any(|existing| {
        std::ptr::eq(existing.archive.as_bytes(), bytes) && std::ptr::eq(existing.entries, entries)
    }) {
        return;
    }
    libs.push(RegisteredSpvLibrary { archive, entries });
    EXTRA_COUNT.store(libs.len(), Ordering::Release);
}

/// Lazily registers Rune's precompiled uber, Vulkan pinned, LCD glyph, and blit/clear SPIR-V 1.3
/// archive (`uber_vulkan.spv`).
///
/// Flat-only binaries that never reference this call allow ThinLTO/FatLTO to dead-strip
/// `uber_vulkan.spv` and `UBER_ENTRIES` completely. Idempotent; no-op on non-Vulkan targets
/// or when the `uber-shaders` feature is disabled outside tests.
#[inline]
pub fn register_uber_spv_library() {
    #[cfg(all(
        any(target_os = "linux", target_os = "android", test),
        any(feature = "uber-shaders", test),
    ))]
    {
        static UBER_ARCHIVE: &AlignedSpv<[u8]> =
            &AlignedSpv(*include_bytes!("shaders/uber_vulkan.spv"));
        static REGISTERED: OnceLock<()> = OnceLock::new();
        REGISTERED.get_or_init(|| {
            register_builtin_spv_library(UBER_ARCHIVE, spv_table::UBER_ENTRIES);
        });
    }
}

/// Lazily registers Rune's precompiled offscreen layer-effects, backdrop-blur, and mipmap
/// SPIR-V 1.3 archive (`effects_vulkan.spv`).
///
/// Flat-frame binaries that never touch offscreen layers, backdrop blur, or mipmaps never call
/// this, letting Thin LTO dead-strip `effects_vulkan.spv` and `EFFECTS_ENTRIES`. Idempotent;
/// no-op on non-Vulkan targets or when the `effects-shaders` feature is disabled outside tests.
#[inline]
pub fn register_effects_spv_library() {
    #[cfg(all(
        any(target_os = "linux", target_os = "android", test),
        any(feature = "effects-shaders", test),
    ))]
    {
        static EFFECTS_ARCHIVE: &AlignedSpv<[u8]> =
            &AlignedSpv(*include_bytes!("shaders/effects_vulkan.spv"));
        static REGISTERED: OnceLock<()> = OnceLock::new();
        REGISTERED.get_or_init(|| {
            register_builtin_spv_library(EFFECTS_ARCHIVE, spv_table::EFFECTS_ENTRIES);
        });
    }
}

fn find_in_table(
    archive: &'static AlignedSpv<[u8]>,
    entries: &'static [BuiltinSpvEntry],
    key: &str,
) -> Option<&'static [u32]> {
    let idx = entries.binary_search_by(|e| e.key.cmp(key)).ok()?;
    archive.slice_entry(entries[idx])
}

/// Looks up a precompiled SPIR-V 1.3 module by its exact table `key`.
pub fn lookup_builtin_spv_key(key: &str) -> Option<&'static [u32]> {
    if !enabled() {
        return None;
    }
    #[cfg(any(target_os = "linux", target_os = "android", test))]
    if let Some(words) = find_in_table(FLAT_CORE_ARCHIVE, spv_table::FLAT_ENTRIES, key) {
        return Some(words);
    }
    if EXTRA_COUNT.load(Ordering::Acquire) == 0 {
        MISSES.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let libs = EXTRA_LIBRARIES.read();
    for lib in libs.iter() {
        if let Some(words) = find_in_table(lib.archive, lib.entries, key) {
            return Some(words);
        }
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    None
}

/// Looks up a precompiled SPIR-V 1.3 module by precomputed WGSL BLAKE3 `hash`.
#[inline]
pub fn lookup_builtin_spv_by_hash(hash: &rune_core::blake3::Hash) -> Option<&'static [u32]> {
    let hex = hash.to_hex();
    lookup_builtin_spv_key(&hex[..32])
}

/// Looks up a precompiled SPIR-V 1.3 module by precomputed WGSL BLAKE3 `hash` and optional
/// pipeline override `constants` (such as `layer_blur.wgsl`'s `MODE`/`ADDITIVE`).
pub fn lookup_builtin_spv_by_hash_with_constants(
    hash: &rune_core::blake3::Hash,
    constants: &[(&str, f64)],
) -> Option<&'static [u32]> {
    if constants.is_empty() {
        return lookup_builtin_spv_by_hash(hash);
    }
    let key = variant_key(hash, constants);
    lookup_builtin_spv_key(&key)
}

/// Looks up a precompiled SPIR-V 1.3 module for `wgsl` (raw WGSL source or `"b3:<64-hex>"`
/// sentinel).
#[inline]
pub fn lookup_builtin_spv(wgsl: &str) -> Option<&'static [u32]> {
    let hash = source_hash(wgsl);
    lookup_builtin_spv_by_hash(&hash)
}

/// Looks up a precompiled SPIR-V 1.3 module for `wgsl` (raw WGSL source or `"b3:<64-hex>"`
/// sentinel) specialized with `constants`.
#[inline]
pub fn lookup_builtin_spv_with_constants(
    wgsl: &str,
    constants: &[(&str, f64)],
) -> Option<&'static [u32]> {
    let hash = source_hash(wgsl);
    lookup_builtin_spv_by_hash_with_constants(&hash, constants)
}

/// Total number of failed precompiled SPIR-V lookups in this process.
#[doc(hidden)]
#[inline]
pub fn spv_misses() -> usize {
    MISSES.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn flat_archive() -> &'static AlignedSpv<[u8]> {
    FLAT_CORE_ARCHIVE
}

#[cfg(test)]
pub(crate) fn registered_occurrences(
    archive: &'static AlignedSpv<[u8]>,
    entries: &'static [BuiltinSpvEntry],
) -> usize {
    EXTRA_LIBRARIES
        .read()
        .iter()
        .filter(|existing| {
            std::ptr::eq(existing.archive.as_bytes(), archive.as_bytes())
                && std::ptr::eq(existing.entries, entries)
        })
        .count()
}

#[cfg(test)]
#[path = "builtin_spv_tests.rs"]
mod tests;

/// Returns the lowercase hex BLAKE3 digest of a raw `.spv` archive payload.
#[must_use]
pub fn archive_blake3_hex(bytes: &[u8]) -> String {
    rune_core::blake3::hash(bytes).to_hex().to_string()
}
