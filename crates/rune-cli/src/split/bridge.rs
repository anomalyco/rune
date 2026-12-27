//! Frequency-ranked, bijective base-62 bridge export naming for `rune split`.
//!
//! Each emitted chunk (and `shared`) imports any needed cross-module symbol at most once via a
//! `DenseBitSet`, so the total number of occurrences of a bridge export name `s` across all
//! emitted `.wasm` files is `1 + importer_modules(s)`. Ranking each of the five prefix namespaces
//! (`_h`, `_w`, `_m`, `_g`, `_s`) independently by `(Reverse(importer_modules), symbol_key, idx)`
//! and assigning bijective base-62 suffixes (`0..z` -> 1 byte, `00..zz` -> 2 bytes,
//! `000..zzz` -> 3 bytes for the first 242,234 symbols) minimizes raw export/import table bytes
//! for this alphabet while staying deterministic and hash-seed-independent.
//!
//! Collision-disambiguation suffixes from [`unique_name`] (`<base>_<n>` with `n >= 1`) insert `'_'`
//! at index `>= 3`, which is disjoint from `[0-9A-Za-z]+`, so a disambiguated name can never
//! collide with any primary `<prefix><base62>` rank.

use std::cmp::Reverse;
#[cfg(test)]
use std::collections::BTreeSet;
use std::collections::HashSet;

use wasmparser::TableType;

use crate::split::dense::{DenseBitSet, DenseMap};
use crate::split::graph::OwnerSlot;
use crate::split::names::DenseNames;
use crate::split::patch::encode_func_type;
use crate::split::plan::PlannedElemTarget;
use crate::split::reloc::ParsedModule;

pub(super) const HOST_BRIDGE_PREFIX: &str = "_h";
pub(super) const GENERIC_WRAPPER_PREFIX: &str = "_w";
pub(super) const MAIN_FUNC_BRIDGE_PREFIX: &str = "_m";
pub(super) const MAIN_GLOBAL_BRIDGE_PREFIX: &str = "_g";
pub(super) const SHARED_FUNC_BRIDGE_PREFIX: &str = "_s";

const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Tracks `module_stamp` transitions while scanning functions grouped contiguously by importing
/// [`OwnerSlot`] (`Shared`, then `Chunk(0)`, `Chunk(1)`, ...).
pub(super) struct ModuleStampCursor {
    current: OwnerSlot,
    stamp: u32,
}

impl ModuleStampCursor {
    pub(super) fn new() -> Self {
        Self { current: OwnerSlot::Unassigned, stamp: 0 }
    }

    /// Returns the nonzero stamp for `slot`, advancing it upon entering a new importing module.
    #[inline]
    pub(super) fn stamp_for(&mut self, slot: OwnerSlot) -> u32 {
        if slot != self.current {
            debug_assert!(
                match (self.current, slot) {
                    (OwnerSlot::Unassigned, OwnerSlot::Shared | OwnerSlot::Chunk(_))
                    | (OwnerSlot::Shared, OwnerSlot::Chunk(_)) => true,
                    (OwnerSlot::Chunk(prev), OwnerSlot::Chunk(next)) => next > prev,
                    _ => false,
                },
                "shared_funcs and chunk_funcs must be grouped contiguously by OwnerSlot",
            );
            self.current = slot;
            self.stamp += 1;
        }
        self.stamp
    }
}

/// Counts distinct importing modules (`shared` plus each feature chunk) referencing each
/// WebAssembly function or global index without allocating a bitset per module.
///
/// Callers must supply non-decreasing nonzero `module_stamp` values obtained from
/// [`ModuleStampCursor`] as they advance across contiguously grouped importing modules.
#[derive(Debug, Default)]
pub(super) struct ImporterCounts {
    /// `(distinct_importer_modules, last_module_stamp)` indexed by WASM item index.
    entries: Vec<(u32, u32)>,
    limit: usize,
}

impl ImporterCounts {
    /// Creates an empty counter that records no entries (used when all importer counts are zero).
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Creates an empty counter bounded to indices strictly below `limit`.
    pub(super) fn with_limit(limit: usize) -> Self {
        Self { entries: Vec::new(), limit: limit.min(u32::MAX as usize) }
    }

    /// Records that the module identified by `module_stamp` imports `idx`.
    ///
    /// Repeated calls for the same `(idx, module_stamp)` pair count once.
    #[inline]
    pub(super) fn record(&mut self, idx: u32, module_stamp: u32) {
        debug_assert!(module_stamp != 0, "module_stamp must be nonzero");
        let slot_idx = idx as usize;
        if slot_idx >= self.limit {
            return;
        }
        if slot_idx >= self.entries.len() {
            self.entries.resize(slot_idx + 1, (0, 0));
        }
        let slot = &mut self.entries[slot_idx];
        if slot.1 != module_stamp {
            debug_assert!(slot.1 < module_stamp, "module_stamp must be non-decreasing per item");
            slot.1 = module_stamp;
            slot.0 += 1;
        }
    }

    /// Records every index in `indices` for `module_stamp`.
    pub(super) fn record_all(&mut self, indices: &[u32], module_stamp: u32) {
        for &idx in indices {
            self.record(idx, module_stamp);
        }
    }

    /// Returns the number of distinct importing modules recorded for `idx` (0 if never recorded).
    #[inline]
    pub(super) fn count(&self, idx: u32) -> u32 {
        self.entries.get(idx as usize).map_or(0, |&(count, _)| count)
    }
}

/// Encodes a zero-based `rank` in bijective base-62 prefixed with `prefix`:
/// - `0..62` -> 1 char (`0..z`)
/// - `62..3_906` -> 2 chars (`00..zz`)
/// - `3_906..242_234` -> 3 chars (`000..zzz`)
/// - `242_234..` -> 4+ chars (at most 6 chars for `u32::MAX`).
pub(super) fn encode_ranked_export_name(prefix: &str, rank: u32) -> String {
    // `62^6 = 56_800_235_584 > u32::MAX`, so every `u32` rank fits in at most 6 base-62 digits.
    let mut digits = [0u8; 8];
    let mut len = 0usize;
    let mut n = u64::from(rank) + 1;
    while n > 0 {
        n -= 1;
        digits[len] = BASE62[(n % 62) as usize];
        len += 1;
        n /= 62;
    }
    let mut out = String::with_capacity(prefix.len() + len);
    out.push_str(prefix);
    for &byte in digits[..len].iter().rev() {
        out.push(char::from(byte));
    }
    out
}

/// Returns the next unique bridge export name, reserving it in `used`.
///
/// Named symbols consume `*next_rank` and produce `<prefix><bijective base62>`; unnamed symbols
/// preserve the existing `<fallback><idx>` name without consuming a rank.
pub(super) fn next_bridge_name(
    prefix: &str,
    has_name: bool,
    next_rank: &mut u32,
    fallback: &str,
    idx: u32,
    used: &mut HashSet<String>,
) -> String {
    let base = if has_name {
        let rank = *next_rank;
        *next_rank += 1;
        encode_ranked_export_name(prefix, rank)
    } else {
        format!("{fallback}{idx}")
    };
    unique_name(&base, used)
}

/// Minimum base-62 suffix length for `--stable-names` bridge exports (`62^6 ≈ 5.68e10`).
const STABLE_HASH_MIN_LEN: usize = 6;

/// Encodes a 32-byte BLAKE3 digest of `(prefix, key)` as 44 base-62 digits and picks the shortest
/// unused prefix of length `>= 6`, lengthening on collision (and falling back to [`unique_name`]
/// only for identical keys such as duplicate symbol names).
pub(super) fn stable_bridge_name(
    prefix: &str,
    key: &[u8],
    used: &mut HashSet<String>,
) -> String {
    let mut hasher = rune_core::blake3::Hasher::new();
    hasher.update(b"rune-split-bridge-v1\0");
    hasher.update(prefix.as_bytes());
    hasher.update(&[0]);
    hasher.update(key);
    let digest = hasher.finalize();
    let bytes = digest.as_bytes();

    let mut encoded = [0u8; 44];
    let (lo_out, hi_out) = encoded.split_at_mut(22);
    for (half, out) in [(&bytes[..16], lo_out), (&bytes[16..], hi_out)] {
        let mut buf = [0u8; 16];
        buf.copy_from_slice(half);
        let mut v = u128::from_le_bytes(buf);
        for slot in out.iter_mut() {
            *slot = BASE62[(v % 62) as usize];
            v /= 62;
        }
    }

    let mut candidate = String::with_capacity(prefix.len() + encoded.len());
    candidate.push_str(prefix);
    for &b in &encoded[..STABLE_HASH_MIN_LEN] {
        candidate.push(char::from(b));
    }
    if !used.contains(&candidate) {
        used.insert(candidate.clone());
        return candidate;
    }
    for &b in &encoded[STABLE_HASH_MIN_LEN..] {
        candidate.push(char::from(b));
        if !used.contains(&candidate) {
            used.insert(candidate.clone());
            return candidate;
        }
    }
    unique_name(&candidate, used)
}

/// Picks either a `--stable-names` hash or a frequency-ranked bridge name for a host import.
pub(super) fn pick_host_bridge_name(
    key: Option<(&str, &str)>,
    stable: bool,
    next_rank: &mut u32,
    idx: u32,
    used: &mut HashSet<String>,
) -> String {
    if stable && let Some((module, name)) = key {
        let mut buf = Vec::with_capacity(4 + module.len() + name.len());
        buf.extend_from_slice(&(module.len() as u32).to_le_bytes());
        buf.extend_from_slice(module.as_bytes());
        buf.extend_from_slice(name.as_bytes());
        return stable_bridge_name(HOST_BRIDGE_PREFIX, &buf, used);
    }
    next_bridge_name(HOST_BRIDGE_PREFIX, key.is_some(), next_rank, "__rune_host_", idx, used)
}

/// Picks either a `--stable-names` hash or a frequency-ranked bridge name for a defined function.
///
/// Under `--stable-names`, unnamed defined functions hash their signature and raw body bytes so
/// inserting an unrelated function earlier in the module does not shift their bridge export name.
pub(super) fn pick_func_bridge_name(
    module: &ParsedModule,
    prefix: &str,
    fallback: &str,
    idx: u32,
    stable: bool,
    next_rank: &mut u32,
    used: &mut HashSet<String>,
) -> String {
    let sym = module.func_names.get(idx);
    if stable {
        if let Some(name) = sym {
            return stable_bridge_name(prefix, name.as_bytes(), used);
        }
        if let Some(off) = module.defined_func_offset(idx) {
            let body = &module.raw[module.bodies[off].body_range.clone()];
            let mut buf = Vec::with_capacity(16 + body.len());
            buf.extend_from_slice(b"\0anon-fn\0");
            if let Ok(ty_idx) = module.func_type_index(idx)
                && let Some(ty) = module.types.get(ty_idx as usize)
            {
                encode_func_type(ty, &mut buf).ok();
            }
            buf.extend_from_slice(body);
            return stable_bridge_name(prefix, &buf, used);
        }
    }
    next_bridge_name(prefix, sym.is_some(), next_rank, fallback, idx, used)
}

/// Picks either a `--stable-names` hash or a frequency-ranked bridge name for a global symbol.
pub(super) fn pick_symbol_bridge_name(
    prefix: &str,
    sym: Option<&str>,
    fallback: &str,
    idx: u32,
    stable: bool,
    next_rank: &mut u32,
    used: &mut HashSet<String>,
) -> String {
    if stable && let Some(name) = sym {
        return stable_bridge_name(prefix, name.as_bytes(), used);
    }
    next_bridge_name(prefix, sym.is_some(), next_rank, fallback, idx, used)
}

/// Collects `(input_func_idx, table_slot)` trampolines for a chunk, sorting by slot under
/// `--stable-names` so unrelated input-index shifts do not reorder emitted trampolines.
pub(super) fn collect_chunk_trampolines(
    trampolines: &DenseBitSet,
    dispatch_slots: &DenseMap,
    stable: bool,
) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> =
        trampolines.iter().filter_map(|c| dispatch_slots.get(c).map(|s| (c, s))).collect();
    if stable {
        out.sort_unstable_by_key(|&(f, s)| (s, f));
    }
    out
}

/// Computes a chunk's imported `__indirect_function_table` limits. Under `--stable-names`, binds
/// only the minimum slot bound referenced by this chunk (with no maximum) so growing `main`'s
/// table for another chunk does not rewrite untouched chunks.
pub(super) fn chunk_table_import_type(
    base: TableType,
    active_elements: &[(u32, PlannedElemTarget)],
    trampolines: &[(u32, u32)],
    stable: bool,
) -> TableType {
    if !stable {
        return base;
    }
    let min_needed = active_elements
        .iter()
        .map(|&(s, _)| u64::from(s) + 1)
        .chain(trampolines.iter().map(|&(_, s)| u64::from(s) + 1))
        .max()
        .unwrap_or(0);
    TableType { initial: min_needed.min(base.initial), maximum: None, ..base }
}

/// Returns host imports sorted deterministically by `(Reverse(importer_modules), (mod, name), idx)`.
pub(super) fn rank_host_imports<'a>(
    module: &'a ParsedModule,
    hosts: &DenseBitSet,
    importers: &ImporterCounts,
) -> Vec<(u32, Option<(&'a str, &'a str)>)> {
    if hosts.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<_> = hosts
        .iter()
        .map(|f| (f, module.imported_func(f).map(|(i, _)| (i.module.as_str(), i.name.as_str()))))
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| {
        (Reverse(importers.count(a.0)), a.1, a.0) < (Reverse(importers.count(b.0)), b.1, b.0)
    });
    out
}

/// Returns item indices in `ids` sorted deterministically by `(Reverse(importer_modules), name, idx)`.
pub(super) fn rank_by_symbol(
    ids: &DenseBitSet,
    names: &DenseNames,
    importers: &ImporterCounts,
) -> Vec<u32> {
    if ids.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<u32> = ids.iter().collect();
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| {
        (Reverse(importers.count(*a)), names.get(*a), *a)
            < (Reverse(importers.count(*b)), names.get(*b), *b)
    });
    out
}

/// Counts ranked `_w*` wrappers already present in `export_names` so table-only generic import
/// shims emitted later continue from the next unused `_w` rank.
pub(super) fn count_generic_wrapper_ranks<'a>(export_names: impl Iterator<Item = &'a str>) -> u32 {
    export_names.filter(|name| name.starts_with(GENERIC_WRAPPER_PREFIX)).count() as u32
}

/// Inserts `base` into `used`, appending `_1`, `_2`, ... only when `base` is already taken.
///
/// Uses `std::collections::HashSet` (SipHash) so attacker-controlled export names cannot trigger
/// quadratic hash-flooding.
pub(super) fn unique_name(base: &str, used: &mut HashSet<String>) -> String {
    if !used.contains(base) {
        used.insert(base.to_owned());
        return base.to_owned();
    }
    for n in 1u32.. {
        let candidate = format!("{base}_{n}");
        if !used.contains(candidate.as_str()) {
            used.insert(candidate.clone());
            return candidate;
        }
    }
    unreachable!()
}

/// Test-only `BTreeSet` counterpart of [`unique_name`].
#[cfg(test)]
pub(super) fn unique_export_name(base: &str, used: &mut BTreeSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    for n in 1u32.. {
        let candidate = format!("{base}_{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}
