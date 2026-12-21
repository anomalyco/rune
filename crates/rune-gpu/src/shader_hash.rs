//! Canonical BLAKE3 hashing and lookup-key helpers shared by precompiled shader archives.
//!
//! Accepts raw WGSL source (normalizing `\r\n` and standalone `\r` to `\n`) as well as pre-hashed
//! `"b3:<64-hex>"` sentinels emitted by `crates/rune-render/build.rs` on WGSL-compiler-free native
//! builds.

#![forbid(unsafe_code)]

use std::fmt::Write as _;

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
            i += if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                2
            } else {
                1
            };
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

/// 32-hex-char BLAKE3 key prefix used in sorted precompiled shader lookup tables.
#[inline]
pub fn short_hash(hash: &rune_core::blake3::Hash) -> String {
    hash.to_hex()[..32].to_owned()
}

/// Sorts pipeline override `constants` lexicographically by name, deduplicates duplicate keys
/// keeping the last value (matching `BTreeMap::insert`), and normalizes `-0.0` to `0.0`.
pub(crate) fn canonicalize_constants<'a>(constants: &[(&'a str, f64)]) -> Vec<(&'a str, f64)> {
    if constants.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<(usize, &'a str, f64)> = constants
        .iter()
        .enumerate()
        .map(|(orig_idx, &(k, v))| (orig_idx, k, if v == 0.0 { 0.0 } else { v }))
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut sorted, |a, b| (a.1, a.0) < (b.1, b.0));
    let mut out: Vec<(&'a str, f64)> = Vec::with_capacity(sorted.len());
    for (_, name, val) in sorted {
        if let Some(last) = out.last_mut() && last.0 == name {
            last.1 = val;
        } else {
            out.push((name, val));
        }
    }
    out
}

/// Canonical lookup key for `(hash, constants)`: `short_hash(hash)` when `constants` is empty,
/// or `"<32-hex>|k1=v1,k2=v2"` with constant names sorted lexicographically, duplicate keys
/// deduplicated keeping the last value, and `-0.0` normalized to `0.0`.
pub fn variant_key(hash: &rune_core::blake3::Hash, constants: &[(&str, f64)]) -> String {
    let hex = hash.to_hex();
    let short = &hex[..32];
    let canonical = canonicalize_constants(constants);
    if canonical.is_empty() {
        return short.to_owned();
    }
    let mut key = String::with_capacity(short.len() + 1 + canonical.len() * 12);
    key.push_str(short);
    key.push('|');
    for (idx, &(name, val)) in canonical.iter().enumerate() {
        if idx > 0 {
            key.push(',');
        }
        write!(&mut key, "{name}={val}").ok();
    }
    key
}

/// Returns the lowercase hex BLAKE3 digest of a raw precompiled shader archive payload.
#[must_use]
pub fn archive_blake3_hex(bytes: &[u8]) -> String {
    rune_core::blake3::hash(bytes).to_hex().to_string()
}

#[cfg(test)]
#[path = "shader_hash_tests.rs"]
mod tests;
