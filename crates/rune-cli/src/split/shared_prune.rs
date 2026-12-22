//! Demotes tiny non-address-taken leaf functions out of `shared` into their calling chunks.
//!
//! Each `shared` export adds an export entry plus one `"h"` import entry per calling chunk and
//! forces the caller to list `"shared"` in `split-manifest.json`. Duplicating a non-address-taken
//! leaf (`<= 32` body bytes, no data/global/table/type/`ref.func` edges, no `main` or `shared`
//! callers, and `1..=3` distinct calling chunks) directly into those chunks drops that bridge
//! overhead and lets leaf-only chunks load without fetching `shared.wasm`.

use wasmparser::{ExternalKind, RelocationType};

use crate::split::dense::DenseBitSet;
use crate::split::graph::{OwnerSlot, func_slot};
use crate::split::reloc::{BodyReloc, LinkingSymbol, ParsedElemItem, ParsedFuncBody, ParsedModule};

const MAX_DEMOTE_BODY_BYTES: usize = 32;
const MAX_DEMOTE_CHUNKS: usize = 3;
const PINNED: u8 = u8::MAX;
const UNRANKED: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct CallerSet {
    /// `0..=MAX_DEMOTE_CHUNKS` distinct chunk indices in `chunks[..len]`, or [`PINNED`].
    len: u8,
    chunks: [u32; MAX_DEMOTE_CHUNKS],
}

impl CallerSet {
    const EMPTY: Self = Self { len: 0, chunks: [0; MAX_DEMOTE_CHUNKS] };

    #[inline]
    fn pin(&mut self) { self.len = PINNED; }

    #[inline]
    fn add_chunk(&mut self, chunk_idx: u32) {
        let n = self.len as usize;
        if n > MAX_DEMOTE_CHUNKS || self.chunks[..n].contains(&chunk_idx) { return; }
        if n == MAX_DEMOTE_CHUNKS { self.len = PINNED; return; }
        self.chunks[n] = chunk_idx;
        self.len += 1;
    }

    #[inline]
    fn demote_targets(&self) -> Option<&[u32]> {
        let n = self.len as usize;
        (1..=MAX_DEMOTE_CHUNKS).contains(&n).then(|| &self.chunks[..n])
    }
}

/// Removes eligible tiny leaf functions from `shared_funcs` and appends each into its `1..=3`
/// distinct calling feature chunks in the `(func_off, chunk_funcs)` CSR table.
///
/// Demoted functions are cleared to [`OwnerSlot::Unassigned`] in `func_slots` so downstream
/// `plan_cross_module_exports` and `build_chunk_plan` neither emit `shared` bridge imports/exports
/// nor mark `refs_shared_symbol`; each receiving chunk emits the body locally in `defined_funcs`.
pub(super) fn demote_tiny_shared_leaves(
    module: &ParsedModule,
    split_func_set: &DenseBitSet,
    main_funcs: &[u32],
    func_slots: &mut [OwnerSlot],
    shared_funcs: &mut Vec<u32>,
    func_off: &mut Vec<usize>,
    chunk_funcs: &mut Vec<u32>,
) {
    let num_chunks = func_off.len().saturating_sub(1);
    if shared_funcs.is_empty() || num_chunks == 0 || shared_funcs.len() >= UNRANKED as usize {
        return;
    }
    let imported = module.num_imported_funcs;
    let mut shared_rank = vec![UNRANKED; module.bodies.len()];
    let mut callers = vec![CallerSet::EMPTY; shared_funcs.len()];
    for (rank, &f) in shared_funcs.iter().enumerate() {
        let Some(off) = module.defined_func_offset(f) else { callers[rank].pin(); continue; };
        shared_rank[off] = rank as u32;
        if !is_demotable_leaf(module, func_slots, &module.bodies[off]) { callers[rank].pin(); }
    }

    pin_non_call_roots(module, split_func_set, imported, &shared_rank, &mut callers);
    for &f in main_funcs.iter().chain(shared_funcs.iter()) {
        if let Some(off) = module.defined_func_offset(f) {
            pin_body_refs(module, &module.bodies[off], imported, &shared_rank, &mut callers);
        }
    }
    for c in 0..num_chunks {
        let chunk_idx = c as u32;
        for &f in &chunk_funcs[func_off[c]..func_off[c + 1]] {
            if let Some(off) = module.defined_func_offset(f) {
                record_chunk_refs(module, &module.bodies[off], chunk_idx, imported, &shared_rank, &mut callers);
            }
        }
    }

    let (mut extra, mut demoted) = (vec![0usize; num_chunks], 0usize);
    for cset in &callers {
        if let Some(targets) = cset.demote_targets() {
            demoted += 1;
            for &c in targets { extra[c as usize] += 1; }
        }
    }
    if demoted == 0 { return; }

    let mut new_off = vec![0usize; num_chunks + 1];
    for c in 0..num_chunks {
        new_off[c + 1] = new_off[c] + (func_off[c + 1] - func_off[c]) + extra[c];
    }
    let mut new_chunk_funcs = vec![0u32; new_off[num_chunks]];
    let mut cursor = vec![0usize; num_chunks];
    for c in 0..num_chunks {
        let (old, dst) = (&chunk_funcs[func_off[c]..func_off[c + 1]], new_off[c]);
        new_chunk_funcs[dst..dst + old.len()].copy_from_slice(old);
        cursor[c] = dst + old.len();
    }

    let mut write = 0usize;
    for rank in 0..shared_funcs.len() {
        let f = shared_funcs[rank];
        if let Some(targets) = callers[rank].demote_targets() {
            for &c in targets {
                let ci = c as usize;
                new_chunk_funcs[cursor[ci]] = f;
                cursor[ci] += 1;
            }
            if let Some(off) = module.defined_func_offset(f) {
                func_slots[off] = OwnerSlot::Unassigned;
            }
        } else {
            shared_funcs[write] = f;
            write += 1;
        }
    }
    shared_funcs.truncate(write);
    *func_off = new_off;
    *chunk_funcs = new_chunk_funcs;
}

#[inline]
fn rank_of(imported: u32, shared_rank: &[u32], func_idx: u32) -> Option<usize> {
    let rank = *shared_rank.get(func_idx.checked_sub(imported)? as usize)?;
    (rank != UNRANKED).then_some(rank as usize)
}

#[inline]
fn pin_func(imported: u32, shared_rank: &[u32], callers: &mut [CallerSet], func_idx: u32) {
    if let Some(rank) = rank_of(imported, shared_rank, func_idx) { callers[rank].pin(); }
}

#[inline]
fn reloc_func_target(module: &ParsedModule, ty: RelocationType, sym_idx: u32) -> Option<u32> {
    if matches!(ty, RelocationType::TypeIndexLeb | RelocationType::TableNumberLeb | RelocationType::SectionOffsetI32) {
        return None;
    }
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Func { index, .. }) => Some(*index),
        _ => None,
    }
}

#[inline]
fn is_direct_call_reloc(module: &ParsedModule, body: &ParsedFuncBody, reloc: &BodyReloc) -> bool {
    reloc.entry.ty == RelocationType::FunctionIndexLeb
        && reloc.body_offset > 0
        && reloc.body_offset < body.body_range.len()
        && body.body_range.start.checked_add(reloc.body_offset).is_some_and(|pos| {
            pos <= module.raw.len() && matches!(module.raw[pos - 1], 0x10 | 0x12)
        })
}

#[inline]
fn is_main_or_imported(imported: u32, func_slots: &[OwnerSlot], func_idx: u32) -> bool {
    func_idx < imported || func_slot(imported, func_slots, func_idx) == OwnerSlot::Main
}

fn is_demotable_leaf(module: &ParsedModule, func_slots: &[OwnerSlot], body: &ParsedFuncBody) -> bool {
    if body.body_range.len() > MAX_DEMOTE_BODY_BYTES
        || !body.used_data.is_empty()
        || !body.used_globals.is_empty()
        || body.uses_bulk_data
        || !body.used_tables.is_empty()
        || !body.used_types.is_empty()
        || !body.ref_funcs.is_empty()
    {
        return false;
    }
    let imported = module.num_imported_funcs;
    module.edges.direct_funcs(&body.direct_funcs).iter().all(|&c| is_main_or_imported(imported, func_slots, c))
        && body.relocs.iter().all(|r| {
            is_direct_call_reloc(module, body, r)
                && reloc_func_target(module, r.entry.ty, r.entry.index)
                    .is_some_and(|idx| is_main_or_imported(imported, func_slots, idx))
        })
}

fn pin_non_call_roots(
    module: &ParsedModule,
    split_func_set: &DenseBitSet,
    imported: u32,
    shared_rank: &[u32],
    callers: &mut [CallerSet],
) {
    for f in split_func_set { pin_func(imported, shared_rank, callers, f); }
    for exp in &module.exports {
        if exp.kind == ExternalKind::Func { pin_func(imported, shared_rank, callers, exp.index); }
    }
    if let Some(start) = module.start_func { pin_func(imported, shared_rank, callers, start); }
    for init in &module.linking.init_funcs {
        if let Some(LinkingSymbol::Func { index, .. }) = module.linking.symbols.get(init.symbol_index as usize) {
            pin_func(imported, shared_rank, callers, *index);
        }
    }
    for g in &module.defined_globals {
        for &f in &g.init_funcs { pin_func(imported, shared_rank, callers, f); }
    }
    for elem in &module.elements {
        for &item in &elem.funcs {
            if let ParsedElemItem::Func(f) = item { pin_func(imported, shared_rank, callers, f); }
        }
    }
    for &f in &module.edges.ref_funcs { pin_func(imported, shared_rank, callers, f); }
    for seg in &module.data_segments {
        for r in &seg.relocs {
            if let Some(idx) = reloc_func_target(module, r.entry.ty, r.entry.index) {
                pin_func(imported, shared_rank, callers, idx);
            }
        }
    }
}

fn pin_body_refs(
    module: &ParsedModule,
    body: &ParsedFuncBody,
    imported: u32,
    shared_rank: &[u32],
    callers: &mut [CallerSet],
) {
    for &callee in module.edges.direct_funcs(&body.direct_funcs) {
        pin_func(imported, shared_rank, callers, callee);
    }
    for r in &body.relocs {
        if let Some(idx) = reloc_func_target(module, r.entry.ty, r.entry.index) {
            pin_func(imported, shared_rank, callers, idx);
        }
    }
}

fn record_chunk_refs(
    module: &ParsedModule,
    body: &ParsedFuncBody,
    chunk_idx: u32,
    imported: u32,
    shared_rank: &[u32],
    callers: &mut [CallerSet],
) {
    for &callee in module.edges.direct_funcs(&body.direct_funcs) {
        if let Some(rank) = rank_of(imported, shared_rank, callee) {
            callers[rank].add_chunk(chunk_idx);
        }
    }
    for r in &body.relocs {
        if let Some(idx) = reloc_func_target(module, r.entry.ty, r.entry.index)
            && let Some(rank) = rank_of(imported, shared_rank, idx)
        {
            if is_direct_call_reloc(module, body, r) { callers[rank].add_chunk(chunk_idx); } else { callers[rank].pin(); }
        }
    }
}
