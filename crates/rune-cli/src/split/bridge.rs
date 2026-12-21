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

use wasmparser::{BinaryReader, ExternalKind, Operator, OperatorsReader, RelocationType};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::dense::DenseBitSet;
use crate::split::graph::OwnerSlot;
use crate::split::names::DenseNames;
use crate::split::plan::{PlannedExport, PlannedExportTarget};
use crate::split::reloc::{LinkingSymbol, ParsedDataKind, ParsedModule};

pub(super) const SPLIT_GUARD_PREFIX: &str = "__rune_split_guard_";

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

pub(super) fn collect_kept_main_globals(
    module: &ParsedModule, main_funcs: &[u32], main_data: &[u32],
    exports: &[PlannedExport], table_init_expr: Option<&[u8]>,
) -> Result<Vec<u32>, CliError> {
    let (base, total_def) = (module.num_imported_globals, module.defined_globals.len() as u32);
    let total = base as usize + module.defined_globals.len();
    let mut guards = DenseBitSet::new();
    for exp in &module.exports {
        if exp.kind == ExternalKind::Global && exp.name.starts_with(SPLIT_GUARD_PREFIX) && exp.index >= base && (exp.index as usize) < total {
            guards.insert(exp.index);
        }
    }
    if guards.is_empty() { return Ok((0..total_def).map(|i| base + i).collect()); }
    let (mut kept, mut work, mut min_prunable) = (DenseBitSet::with_capacity_bits(total), Vec::new(), base);
    let push = |g: u32, kept: &mut DenseBitSet, work: &mut Vec<u32>| {
        if g >= base && (g as usize) < total && kept.insert(g) { work.push(g); }
    };
    for i in 0..total_def {
        if !guards.contains(base + i) { push(base + i, &mut kept, &mut work); }
    }
    for exp in exports {
        if let PlannedExportTarget::Global(g) = exp.target { push(g, &mut kept, &mut work); }
    }
    for &f in main_funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        for &g in module.edges.used_globals(&body.used_globals) { push(g, &mut kept, &mut work); }
        for r in &body.relocs {
            if let Some(g) = global_reloc_target(module, r.entry.ty, r.entry.index) { push(g, &mut kept, &mut work); }
        }
    }
    // Dynamic active data offsets and table init exprs are copied verbatim without global remapping,
    // so pin every defined global at or below any defined global they read to avoid shifting indices.
    let mut raw_exprs: Vec<(&[u8], bool)> = table_init_expr.into_iter().map(|e| (e, true)).collect();
    for &d in main_data {
        let seg = &module.data_segments[d as usize];
        for r in &seg.relocs {
            if let Some(g) = global_reloc_target(module, r.entry.ty, r.entry.index) { push(g, &mut kept, &mut work); }
        }
        if let ParsedDataKind::Active { offset_expr, offset_const, .. } = &seg.kind {
            raw_exprs.push((offset_expr.as_slice(), offset_const.is_none()));
        }
    }
    for (expr, unremapped) in raw_exprs {
        visit_const_expr_globals(expr, 0, |g| {
            push(g, &mut kept, &mut work);
            if unremapped && g >= base && (g as usize) < total { min_prunable = min_prunable.max(g.saturating_add(1)); }
        })?;
    }
    for g in base..min_prunable.min(base.saturating_add(total_def)) { push(g, &mut kept, &mut work); }
    while let Some(g) = work.pop() {
        let range = &module.defined_globals[(g - base) as usize].init_expr_range;
        visit_const_expr_globals(&module.raw[range.clone()], range.start, |r| push(r, &mut kept, &mut work))?;
    }
    Ok((0..total_def).map(|i| base + i).filter(|&g| kept.contains(g)).collect())
}

pub(super) fn global_reloc_target(module: &ParsedModule, ty: RelocationType, sym_idx: u32) -> Option<u32> {
    if !matches!(ty, RelocationType::GlobalIndexLeb | RelocationType::GlobalIndexI32) { return None; }
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Global { index, .. }) => Some(*index),
        _ => None,
    }
}

fn visit_const_expr_globals(bytes: &[u8], offset: usize, mut visit: impl FnMut(u32)) -> Result<(), CliError> {
    for op in OperatorsReader::new(BinaryReader::new(bytes, offset)) {
        match op.map_err(|e| error_fmt(format_args!("invalid const expr: {e}")))? {
            Operator::GlobalGet { global_index } | Operator::GlobalSet { global_index } => visit(global_index),
            _ => {}
        }
    }
    Ok(())
}
