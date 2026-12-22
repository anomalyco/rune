//! Demotes tiny non-address-taken leaf functions out of `shared` into their calling chunks.
//!
//! Each `shared` export adds an export entry plus one `"h"` import entry per calling chunk and
//! forces the caller to list `"shared"` in `split-manifest.json`. Duplicating a non-address-taken
//! leaf (`<= 32` body bytes, no data/global/table/type/`ref.func` edges, no `main` or `shared`
//! callers, and `1..=3` distinct calling chunks) directly into those chunks drops that bridge
//! overhead and lets leaf-only chunks load without fetching `shared.wasm`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;

use wasmparser::{BinaryReader, ExternalKind, Operator, OperatorsReader, RelocationType, ValType};

use crate::CliError;
use crate::split::dense::{DenseBitSet, SlotMap, check_dense_index};
use crate::split::graph::{OwnerSlot, func_slot};
use crate::split::plan::SPLIT_GUARD_PREFIX;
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

/// Sound fallback for `call_indirect` targets sourced through WebAssembly globals.
///
/// LLVM `--emit-relocs` attaches `TableIndex*` relocations only to `CODE` and `DATA`, not to the
/// `Global` section, and `ParsedGlobal::init_funcs` tracks only `ref.func`. An `i32` global
/// initialized to a `Shared` active `Table(0)` slot (or an imported / unresolved-const global)
/// could therefore hand a `Shared` slot index to a chunk with no `CODE`/`DATA` relocation to
/// `shared`. Normal globals such as `__stack_pointer` sit outside `Table(0)` and leave both sets
/// empty.
#[derive(Default)]
pub(super) struct SharedIndirectGuard {
    /// `FuncType` indices (including structurally identical aliases) of `Shared` active `Table(0)`
    /// slots reachable via `main`-read or exported globals.
    main_leaked_types: DenseBitSet,
    /// Globals whose initial value matches a `Shared` active `Table(0)` slot or has unknown index
    /// provenance (imported or unresolvable const initializer) while `shared` owns a table slot.
    shared_or_unknown_globals: DenseBitSet,
    /// `main`-owned functions that touch a global in `shared_or_unknown_globals`, execute a
    /// `call_indirect` matching `main_leaked_types`, or transitively reference another such func.
    main_tainted_funcs: DenseBitSet,
}

impl SharedIndirectGuard {
    #[inline]
    pub(super) fn is_tainted_main_func(&self, func_idx: u32) -> bool {
        self.main_tainted_funcs.contains(func_idx)
    }

    #[inline]
    pub(super) fn body_matches(&self, module: &ParsedModule, body: &ParsedFuncBody) -> bool {
        if self.main_leaked_types.is_empty()
            && self.shared_or_unknown_globals.is_empty()
            && self.main_tainted_funcs.is_empty()
        {
            return false;
        }
        if !self.main_leaked_types.is_empty()
            && module
                .edges
                .indirect_call_types(&body.indirect_call_types)
                .iter()
                .any(|&ty| self.main_leaked_types.contains(ty))
        {
            return true;
        }
        if !self.shared_or_unknown_globals.is_empty()
            && (module
                .edges
                .used_globals(&body.used_globals)
                .iter()
                .any(|&g| self.shared_or_unknown_globals.contains(g))
                || body.relocs.iter().any(|r| {
                    reloc_global_target(module, r.entry.ty, r.entry.index)
                        .is_some_and(|g| self.shared_or_unknown_globals.contains(g))
                }))
        {
            return true;
        }
        !self.main_tainted_funcs.is_empty()
            && (module
                .edges
                .direct_funcs(&body.direct_funcs)
                .iter()
                .any(|&f| self.main_tainted_funcs.contains(f))
                || body.relocs.iter().any(|r| {
                    reloc_func_target(module, r.entry.ty, r.entry.index)
                        .is_some_and(|f| self.main_tainted_funcs.contains(f))
                }))
    }
}

#[derive(Clone, Copy)]
enum GlobalVal {
    NonIndex,
    Const(u32),
    Unknown,
}

/// Computes the minimal [`SharedIndirectGuard`] covering `Table(0)` slots owned by `Shared` whose
/// indices may originate from imported or defined WebAssembly globals without `CODE`/`DATA` relocs.
pub(super) fn collect_shared_indirect_guard(
    module: &ParsedModule,
    main_funcs: &[u32],
    main_defined_globals: &[u32],
    main_data: &[u32],
    func_slots: &[OwnerSlot],
    shared_funcs: &[u32],
    existing_slots: &SlotMap,
    table64: bool,
) -> Result<SharedIndirectGuard, CliError> {
    let total_globals = module.num_imported_globals as usize + module.defined_globals.len();
    if shared_funcs.is_empty() || total_globals == 0 {
        return Ok(SharedIndirectGuard::default());
    }
    let has_index_global = module
        .imported_globals
        .iter()
        .map(|(_, ty)| ty.content_type)
        .chain(module.defined_globals.iter().map(|g| g.ty.content_type))
        .any(|vt| is_table_index_val(vt, table64));
    if !has_index_global {
        return Ok(SharedIndirectGuard::default());
    }

    let imported_funcs = module.num_imported_funcs;
    let mut shared_slot_types = BTreeMap::new();
    let mut all_shared_types = DenseBitSet::with_capacity_bits(module.types.len());
    for (slot, target_fn) in existing_slots.iter() {
        if func_slot(imported_funcs, func_slots, target_fn) == OwnerSlot::Shared
            && let Ok(ty_idx) = module.func_type_index(target_fn)
        {
            check_dense_index(ty_idx, module.types.len(), "function type")?;
            shared_slot_types.insert(slot, ty_idx);
            insert_equivalent_types(module, ty_idx, &mut all_shared_types);
        }
    }
    if shared_slot_types.is_empty() {
        return Ok(SharedIndirectGuard::default());
    }

    let mut values = Vec::with_capacity(total_globals);
    for g in 0..module.num_imported_globals {
        let val = match module.imported_global(g) {
            Some((_, ty)) if !is_table_index_val(ty.content_type, table64) => GlobalVal::NonIndex,
            _ => GlobalVal::Unknown,
        };
        values.push(val);
    }
    for g in &module.defined_globals {
        let val = if !is_table_index_val(g.ty.content_type, table64) {
            GlobalVal::NonIndex
        } else if g.ty.content_type == ValType::I32 {
            eval_global_i32(module, &g.init_expr_range, &values)
        } else {
            GlobalVal::Unknown
        };
        values.push(val);
    }

    let mut kept_globals = DenseBitSet::with_capacity_bits(total_globals);
    for g in 0..module.num_imported_globals {
        kept_globals.insert(g);
    }
    for &g in main_defined_globals {
        if (g as usize) < total_globals {
            kept_globals.insert(g);
        }
    }

    let mut main_exposed = DenseBitSet::with_capacity_bits(total_globals);
    for exp in &module.exports {
        if exp.kind == ExternalKind::Global
            && !exp.name.starts_with(SPLIT_GUARD_PREFIX)
            && (exp.index as usize) < total_globals
        {
            main_exposed.insert(exp.index);
        }
    }
    for (g_idx, name) in module.global_names.iter() {
        if name == "__stack_pointer" && (g_idx as usize) < total_globals {
            main_exposed.insert(g_idx);
        }
    }
    for &f in main_funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        for &g in module.edges.used_globals(&body.used_globals) {
            if (g as usize) < total_globals { main_exposed.insert(g); }
        }
        for r in &body.relocs {
            if let Some(g) = reloc_global_target(module, r.entry.ty, r.entry.index)
                && (g as usize) < total_globals
            {
                main_exposed.insert(g);
            }
        }
    }

    let mut guard = SharedIndirectGuard {
        main_leaked_types: DenseBitSet::with_capacity_bits(module.types.len()),
        shared_or_unknown_globals: DenseBitSet::with_capacity_bits(total_globals),
        main_tainted_funcs: DenseBitSet::new(),
    };
    for (idx, &val) in values.iter().enumerate() {
        let g = idx as u32;
        if !kept_globals.contains(g) {
            continue;
        }
        match val {
            GlobalVal::NonIndex => {}
            GlobalVal::Const(slot) => {
                if let Some(&ty_idx) = shared_slot_types.get(&slot) {
                    guard.shared_or_unknown_globals.insert(g);
                    if main_exposed.contains(g) {
                        insert_equivalent_types(module, ty_idx, &mut guard.main_leaked_types);
                    }
                }
            }
            GlobalVal::Unknown => {
                guard.shared_or_unknown_globals.insert(g);
                if main_exposed.contains(g) {
                    guard.main_leaked_types.union_with(&all_shared_types);
                }
            }
        }
    }
    // `main_leaked_types` is non-empty whenever any `main` function references a
    // `shared_or_unknown` global (or such a global is exported), so skip the scan when empty.
    if !guard.main_leaked_types.is_empty() {
        let addr_exposed = collect_main_addr_exposed(
            module, main_funcs, main_data, func_slots, existing_slots, &values, &kept_globals, &main_exposed,
        );
        propagate_main_taint(module, main_funcs, func_slots, &addr_exposed, &mut guard);
    }
    Ok(guard)
}

fn collect_main_addr_exposed(
    module: &ParsedModule,
    main_funcs: &[u32],
    main_data: &[u32],
    func_slots: &[OwnerSlot],
    existing_slots: &SlotMap,
    global_values: &[GlobalVal],
    kept_globals: &DenseBitSet,
    main_exposed: &DenseBitSet,
) -> DenseBitSet {
    let imported = module.num_imported_funcs;
    let mut exposed = DenseBitSet::with_capacity_bits(module.total_funcs() as usize);
    let mut mark = |f: u32| {
        if func_slot(imported, func_slots, f) == OwnerSlot::Main { exposed.insert(f); }
    };
    for &d in main_data {
        for r in &module.data_segments[d as usize].relocs {
            if let Some(f) = reloc_func_target(module, r.entry.ty, r.entry.index) { mark(f); }
        }
    }
    for &mf in main_funcs {
        let Some(off) = module.defined_func_offset(mf) else { continue };
        let body = &module.bodies[off];
        for &f in module.edges.ref_funcs(&body.ref_funcs) { mark(f); }
        for r in &body.relocs {
            if !is_direct_call_reloc(module, body, r)
                && let Some(f) = reloc_func_target(module, r.entry.ty, r.entry.index)
            {
                mark(f);
            }
        }
    }
    for (i, g) in module.defined_globals.iter().enumerate() {
        if kept_globals.contains(module.num_imported_globals + i as u32) {
            for &f in &g.init_funcs { mark(f); }
        }
    }
    let (mut kept_slots, mut has_main_unknown) = (BTreeSet::new(), false);
    for (idx, &val) in global_values.iter().enumerate() {
        let g = idx as u32;
        if !kept_globals.contains(g) { continue; }
        match val {
            GlobalVal::Const(slot) => { kept_slots.insert(slot); }
            GlobalVal::Unknown if main_exposed.contains(g) => { has_main_unknown = true; }
            _ => {}
        }
    }
    if has_main_unknown || !kept_slots.is_empty() {
        for (slot, target_fn) in existing_slots.iter() {
            if has_main_unknown || kept_slots.contains(&slot) { mark(target_fn); }
        }
    }
    exposed
}

fn propagate_main_taint(
    module: &ParsedModule,
    main_funcs: &[u32],
    func_slots: &[OwnerSlot],
    addr_exposed: &DenseBitSet,
    guard: &mut SharedIndirectGuard,
) {
    let (imported, num_defs, num_types) = (module.num_imported_funcs, module.bodies.len(), module.types.len());
    if main_funcs.is_empty() || num_defs == 0 { return; }
    let mut tainted = DenseBitSet::with_capacity_bits(module.total_funcs() as usize);
    let mut queue = VecDeque::new();
    let (mut rev_off, mut ty_off) = (vec![0usize; num_defs + 1], vec![0usize; num_types + 1]);
    for &f in main_funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        if guard.body_matches(module, body) {
            if tainted.insert(f) { queue.push_back(f); }
            continue;
        }
        for_each_main_ref(module, body, imported, func_slots, |co| rev_off[co + 1] += 1);
        for &ty in module.edges.indirect_call_types(&body.indirect_call_types) {
            if (ty as usize) < num_types { ty_off[ty as usize + 1] += 1; }
        }
    }
    if queue.is_empty() { return; }
    for i in 0..num_defs { rev_off[i + 1] += rev_off[i]; }
    for i in 0..num_types { ty_off[i + 1] += ty_off[i]; }
    let (mut rev_callers, mut rev_cur) = (vec![0u32; rev_off[num_defs]], rev_off[..num_defs].to_vec());
    let (mut ty_callers, mut ty_cur) = (vec![0u32; ty_off[num_types]], ty_off[..num_types].to_vec());
    if rev_off[num_defs] > 0 || ty_off[num_types] > 0 {
        for &f in main_funcs {
            if tainted.contains(f) { continue; }
            let Some(off) = module.defined_func_offset(f) else { continue };
            let body = &module.bodies[off];
            for_each_main_ref(module, body, imported, func_slots, |co| {
                rev_callers[rev_cur[co]] = f;
                rev_cur[co] += 1;
            });
            for &ty in module.edges.indirect_call_types(&body.indirect_call_types) {
                let ti = ty as usize;
                if ti < num_types { ty_callers[ty_cur[ti]] = f; ty_cur[ti] += 1; }
            }
        }
    }
    while let Some(callee) = queue.pop_front() {
        if let Some(off) = module.defined_func_offset(callee) {
            for &caller in &rev_callers[rev_off[off]..rev_off[off + 1]] {
                if tainted.insert(caller) { queue.push_back(caller); }
            }
        }
        if addr_exposed.contains(callee)
            && let Ok(ty_idx) = module.func_type_index(callee)
            && (ty_idx as usize) < num_types
            && !guard.main_leaked_types.contains(ty_idx)
        {
            let target = &module.types[ty_idx as usize];
            for (ti, ty) in module.types.iter().enumerate() {
                if ty == target && guard.main_leaked_types.insert(ti as u32) {
                    for &mf in &ty_callers[ty_off[ti]..ty_off[ti + 1]] {
                        if tainted.insert(mf) { queue.push_back(mf); }
                    }
                }
            }
        }
    }
    guard.main_tainted_funcs = tainted;
}

fn for_each_main_ref(
    module: &ParsedModule,
    body: &ParsedFuncBody,
    imported: u32,
    func_slots: &[OwnerSlot],
    mut visit: impl FnMut(usize),
) {
    let mut emit = |callee: u32| {
        if func_slot(imported, func_slots, callee) == OwnerSlot::Main
            && let Some(off) = module.defined_func_offset(callee)
        {
            visit(off);
        }
    };
    for &callee in module.edges.direct_funcs(&body.direct_funcs) { emit(callee); }
    for r in &body.relocs {
        if let Some(callee) = reloc_func_target(module, r.entry.ty, r.entry.index) { emit(callee); }
    }
}

#[inline]
fn is_table_index_val(vt: ValType, table64: bool) -> bool {
    vt == ValType::I32 || (table64 && vt == ValType::I64)
}

#[inline]
fn reloc_global_target(module: &ParsedModule, ty: RelocationType, sym_idx: u32) -> Option<u32> {
    if !matches!(ty, RelocationType::GlobalIndexLeb | RelocationType::GlobalIndexI32) {
        return None;
    }
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Global { index, .. }) => Some(*index),
        _ => None,
    }
}

fn insert_equivalent_types(module: &ParsedModule, ty_idx: u32, out: &mut DenseBitSet) {
    if !out.insert(ty_idx) {
        return;
    }
    let Some(target) = module.types.get(ty_idx as usize) else { return };
    for (idx, ty) in module.types.iter().enumerate() {
        if ty == target {
            out.insert(idx as u32);
        }
    }
}

fn eval_global_i32(module: &ParsedModule, range: &Range<usize>, values: &[GlobalVal]) -> GlobalVal {
    if range.start > range.end || range.end > module.raw.len() {
        return GlobalVal::Unknown;
    }
    let mut stack: Vec<i32> = Vec::with_capacity(4);
    for op in OperatorsReader::new(BinaryReader::new(&module.raw[range.clone()], range.start)) {
        match op {
            Ok(Operator::I32Const { value }) => stack.push(value),
            Ok(Operator::GlobalGet { global_index }) => {
                let is_mut = global_index
                    .checked_sub(module.num_imported_globals)
                    .and_then(|d| module.defined_globals.get(d as usize))
                    .is_some_and(|g| g.ty.mutable);
                match values.get(global_index as usize) {
                    Some(&GlobalVal::Const(v)) if !is_mut => stack.push(v as i32),
                    _ => return GlobalVal::Unknown,
                }
            }
            Ok(op @ (Operator::I32Add | Operator::I32Sub | Operator::I32Mul)) => {
                let (Some(rhs), Some(lhs)) = (stack.pop(), stack.pop()) else {
                    return GlobalVal::Unknown;
                };
                stack.push(match op {
                    Operator::I32Add => lhs.wrapping_add(rhs),
                    Operator::I32Sub => lhs.wrapping_sub(rhs),
                    Operator::I32Mul => lhs.wrapping_mul(rhs),
                    _ => unreachable!(),
                });
            }
            Ok(Operator::End) => break,
            _ => return GlobalVal::Unknown,
        }
    }
    if stack.len() == 1 { GlobalVal::Const(stack[0] as u32) } else { GlobalVal::Unknown }
}
