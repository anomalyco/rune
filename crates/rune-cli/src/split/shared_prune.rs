//! Demotes small non-address-taken helpers and acyclic `shared` DAGs into their calling chunks.
//!
//! Each `shared` export adds an export entry plus one `"h"` import entry per calling chunk and
//! forces the caller to list `"shared"` in `split-manifest.json`. Duplicating eligible
//! non-address-taken helpers (including helpers using safe `main`-kept globals such as
//! `__stack_pointer`, multi-value `block`/`loop`/`if` function types without `call_indirect` or
//! `call_ref`, and
//! closed acyclic `shared -> shared` direct-call DAGs) into `1..=3` distinct calling chunks under
//! a caller-count byte budget (`128` / `64` / `32` bytes) drops that bridge overhead and lets
//! helper-only chunks load without fetching `shared.wasm`.

use std::collections::VecDeque;

use wasmparser::{BinaryReader, BlockType, ExternalKind, Operator, OperatorsReader, RelocationType};

use crate::split::dense::DenseBitSet;
use crate::split::graph::{OwnerSlot, func_slot};
use crate::split::reloc::{BodyReloc, LinkingSymbol, ParsedElemItem, ParsedFuncBody, ParsedModule};
use crate::split::shared_guard::{
    collect_demotable_globals, is_direct_call_reloc, is_opcode_reloc, reloc_func_target,
    reloc_global_target,
};
pub(super) use crate::split::shared_guard::{SharedIndirectGuard, collect_shared_indirect_guard};

const MAX_DEMOTE_BYTES_1: usize = 128;
const MAX_DEMOTE_BYTES_2: usize = 64;
const MAX_DEMOTE_BYTES_3: usize = 32;
const MAX_DEMOTE_CHUNKS: usize = 3;
const PINNED: u8 = u8::MAX;
const UNRANKED: u32 = u32::MAX;

#[inline]
const fn max_demote_bytes(chunk_count: usize) -> usize {
    match chunk_count {
        1 => MAX_DEMOTE_BYTES_1,
        2 => MAX_DEMOTE_BYTES_2,
        3 => MAX_DEMOTE_BYTES_3,
        _ => 0,
    }
}

#[derive(Clone, Copy)]
struct CallerSet {
    /// `0..=MAX_DEMOTE_CHUNKS` distinct chunk indices in `chunks[..len]`, or [`PINNED`].
    len: u8,
    chunks: [u32; MAX_DEMOTE_CHUNKS],
}

impl CallerSet {
    const EMPTY: Self = Self { len: 0, chunks: [0; MAX_DEMOTE_CHUNKS] };

    #[inline]
    fn is_pinned(&self) -> bool { self.len == PINNED }

    #[inline]
    fn pin(&mut self) -> bool {
        if self.len == PINNED { return false; }
        self.len = PINNED;
        true
    }

    #[inline]
    fn add_chunk(&mut self, chunk_idx: u32) {
        let n = self.len as usize;
        if n > MAX_DEMOTE_CHUNKS || self.chunks[..n].contains(&chunk_idx) { return; }
        if n == MAX_DEMOTE_CHUNKS { self.len = PINNED; return; }
        self.chunks[n] = chunk_idx;
        self.len += 1;
    }

    #[inline]
    fn union_with(&mut self, other: &Self) {
        if self.len == PINNED { return; }
        if other.len == PINNED { self.len = PINNED; return; }
        for &chunk_idx in &other.chunks[..other.len as usize] {
            self.add_chunk(chunk_idx);
        }
    }

    #[inline]
    fn fits_budget(&self, body_bytes: usize) -> bool {
        let n = self.len as usize;
        (1..=MAX_DEMOTE_CHUNKS).contains(&n) && body_bytes <= max_demote_bytes(n)
    }

    #[inline]
    fn demote_targets(&self) -> Option<&[u32]> {
        let n = self.len as usize;
        (1..=MAX_DEMOTE_CHUNKS).contains(&n).then(|| &self.chunks[..n])
    }
}

/// Removes eligible small helpers and closed acyclic `shared -> shared` DAGs from `shared_funcs`
/// and appends each into its `1..=3` distinct calling feature chunks in `(func_off, chunk_funcs)`.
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
    let n = shared_funcs.len();
    if n == 0 || num_chunks == 0 || n >= UNRANKED as usize {
        return;
    }
    let imported = module.num_imported_funcs;
    let mut shared_rank = vec![UNRANKED; module.bodies.len()];
    let mut body_lens = vec![usize::MAX; n];
    let mut needs_globals = false;
    for (rank, &f) in shared_funcs.iter().enumerate() {
        if let Some(off) = module.defined_func_offset(f) {
            shared_rank[off] = rank as u32;
            let body = &module.bodies[off];
            body_lens[rank] = body.body_range.len();
            if body.body_range.len() <= MAX_DEMOTE_BYTES_1
                && (!body.used_globals.is_empty()
                    || body.relocs.iter().any(|r| r.entry.ty == RelocationType::GlobalIndexLeb))
            {
                needs_globals = true;
            }
        }
    }
    let safe_globals = needs_globals.then(|| collect_demotable_globals(module, func_slots));

    let mut callers = vec![CallerSet::EMPTY; n];
    let mut eligible = vec![false; n];
    for (rank, &f) in shared_funcs.iter().enumerate() {
        let Some(off) = module.defined_func_offset(f) else { callers[rank].pin(); continue; };
        let ok = is_demotable_candidate(
            module, func_slots, &shared_rank, safe_globals.as_ref(), &module.bodies[off],
        );
        eligible[rank] = ok;
        if !ok { callers[rank].pin(); }
    }

    pin_non_call_roots(module, split_func_set, imported, &shared_rank, &mut callers);
    for &f in main_funcs {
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

    resolve_shared_dag(module, imported, &shared_rank, shared_funcs, &eligible, &body_lens, &mut callers);
    apply_demotions(module, func_slots, shared_funcs, func_off, chunk_funcs, &callers);
}

fn resolve_shared_dag(
    module: &ParsedModule,
    imported: u32,
    shared_rank: &[u32],
    shared_funcs: &[u32],
    eligible: &[bool],
    body_lens: &[usize],
    callers: &mut [CallerSet],
) {
    let n = shared_funcs.len();
    let mut edges: Vec<(u32, u32)> = Vec::new();
    for (rank, &f) in shared_funcs.iter().enumerate() {
        let Some(off) = module.defined_func_offset(f) else { continue; };
        let body = &module.bodies[off];
        if !eligible[rank] {
            // Ineligible functions stay in `shared`; pin every `Shared` target they reference,
            // including non-direct-call relocations.
            pin_body_refs(module, body, imported, shared_rank, callers);
            continue;
        }
        for_each_shared_direct_call(module, body, imported, shared_rank, |dst| {
            if dst == rank {
                callers[rank].pin();
            } else {
                edges.push((rank as u32, dst as u32));
            }
        });
    }

    if edges.is_empty() {
        for u in 0..n {
            if !callers[u].is_pinned() && !callers[u].fits_budget(body_lens[u]) {
                callers[u].pin();
            }
        }
        return;
    }

    let mut fwd_off = vec![0usize; n + 1];
    let mut rev_off = vec![0usize; n + 1];
    for &(u, v) in &edges {
        fwd_off[u as usize + 1] += 1;
        rev_off[v as usize + 1] += 1;
    }
    for i in 0..n {
        fwd_off[i + 1] += fwd_off[i];
        rev_off[i + 1] += rev_off[i];
    }
    let mut fwd_dst = vec![0u32; edges.len()];
    let mut rev_src = vec![0u32; edges.len()];
    let mut fwd_cur = fwd_off[..n].to_vec();
    let mut rev_cur = rev_off[..n].to_vec();
    for &(u, v) in &edges {
        let (ui, vi) = (u as usize, v as usize);
        fwd_dst[fwd_cur[ui]] = v;
        fwd_cur[ui] += 1;
        rev_src[rev_cur[vi]] = u;
        rev_cur[vi] += 1;
    }

    // Propagate initial pins in both directions: downward so `shared` never loses a callee, and
    // upward so demoting a caller never introduces a new `shared` bridge import to a pinned callee.
    let mut pin_queue = VecDeque::new();
    for (u, cset) in callers.iter().enumerate() {
        if cset.is_pinned() {
            pin_queue.push_back(u);
        }
    }
    propagate_pins(&fwd_off, &fwd_dst, &rev_off, &rev_src, callers, &mut pin_queue);

    // Remaining unpinned nodes form closed weakly connected components with no pinned neighbors.
    // Run Kahn topological propagation from callers to callees to detect cycles and union
    // transitive calling-chunk sets.
    let mut indeg = vec![0usize; n];
    let mut kahn = VecDeque::new();
    for (u, cset) in callers.iter().enumerate() {
        if cset.is_pinned() { continue; }
        let deg = rev_off[u + 1] - rev_off[u];
        indeg[u] = deg;
        if deg == 0 {
            kahn.push_back(u);
        }
    }
    let mut visited = vec![false; n];
    while let Some(u) = kahn.pop_front() {
        visited[u] = true;
        let u_set = callers[u];
        for &v_u32 in &fwd_dst[fwd_off[u]..fwd_off[u + 1]] {
            let v = v_u32 as usize;
            if !u_set.is_pinned() {
                let was_pinned = callers[v].is_pinned();
                callers[v].union_with(&u_set);
                if !was_pinned && callers[v].is_pinned() {
                    pin_queue.push_back(v);
                }
            }
            indeg[v] -= 1;
            if indeg[v] == 0 {
                kahn.push_back(v);
            }
        }
    }

    // Pin cycle nodes, nodes reachable from cycles, 0-caller nodes (which remain in `shared` and
    // therefore must keep their callees in `shared`), and over-budget nodes, then close pins
    // symmetrically across each weakly connected component in one O(V + E) pass.
    for u in 0..n {
        if !callers[u].is_pinned()
            && (!visited[u] || !callers[u].fits_budget(body_lens[u]))
            && callers[u].pin()
        {
            pin_queue.push_back(u);
        }
    }
    propagate_pins(&fwd_off, &fwd_dst, &rev_off, &rev_src, callers, &mut pin_queue);
}

fn propagate_pins(
    fwd_off: &[usize],
    fwd_dst: &[u32],
    rev_off: &[usize],
    rev_src: &[u32],
    callers: &mut [CallerSet],
    queue: &mut VecDeque<usize>,
) {
    while let Some(u) = queue.pop_front() {
        for &v in &fwd_dst[fwd_off[u]..fwd_off[u + 1]] {
            let vi = v as usize;
            if callers[vi].pin() { queue.push_back(vi); }
        }
        for &p in &rev_src[rev_off[u]..rev_off[u + 1]] {
            let pi = p as usize;
            if callers[pi].pin() { queue.push_back(pi); }
        }
    }
}

fn apply_demotions(
    module: &ParsedModule,
    func_slots: &mut [OwnerSlot],
    shared_funcs: &mut Vec<u32>,
    func_off: &mut Vec<usize>,
    chunk_funcs: &mut Vec<u32>,
    callers: &[CallerSet],
) {
    let num_chunks = func_off.len().saturating_sub(1);
    let (mut extra, mut demoted) = (vec![0usize; num_chunks], 0usize);
    for cset in callers {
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
    for (rank, cset) in callers.iter().enumerate() {
        let f = shared_funcs[rank];
        if let Some(targets) = cset.demote_targets() {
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
fn is_global_op_reloc(module: &ParsedModule, body: &ParsedFuncBody, reloc: &BodyReloc) -> bool {
    is_opcode_reloc(module, body, reloc, RelocationType::GlobalIndexLeb, &[0x23, 0x24])
        && reloc.body_offset.checked_add(5).is_some_and(|end| end <= body.body_range.len())
}

#[inline]
fn is_block_type_reloc(module: &ParsedModule, body: &ParsedFuncBody, reloc: &BodyReloc) -> bool {
    is_opcode_reloc(module, body, reloc, RelocationType::TypeIndexLeb, &[0x02, 0x03, 0x04])
        && reloc.body_offset.checked_add(5).is_some_and(|end| end <= body.body_range.len())
}

#[inline]
fn is_demotable_callee(
    imported: u32,
    func_slots: &[OwnerSlot],
    shared_rank: &[u32],
    func_idx: u32,
) -> bool {
    func_idx < imported
        || func_slot(imported, func_slots, func_idx) == OwnerSlot::Main
        || rank_of(imported, shared_rank, func_idx).is_some()
}

fn is_demotable_candidate(
    module: &ParsedModule,
    func_slots: &[OwnerSlot],
    shared_rank: &[u32],
    safe_globals: Option<&DenseBitSet>,
    body: &ParsedFuncBody,
) -> bool {
    if body.body_range.len() > MAX_DEMOTE_BYTES_1
        || !body.used_data.is_empty()
        || body.uses_bulk_data
        || !body.used_tables.is_empty()
        || !body.indirect_call_types.is_empty()
        || !body.ref_funcs.is_empty()
    {
        return false;
    }
    let used_globals = module.edges.used_globals(&body.used_globals);
    if !used_globals.iter().all(|&g| safe_globals.is_some_and(|s| s.contains(g))) {
        return false;
    }
    if !module.edges.used_types(&body.used_types).iter().all(|&t| (t as usize) < module.types.len()) {
        return false;
    }
    let imported = module.num_imported_funcs;
    module
        .edges
        .direct_funcs(&body.direct_funcs)
        .iter()
        .all(|&c| is_demotable_callee(imported, func_slots, shared_rank, c))
        && body.relocs.iter().all(|r| match r.entry.ty {
            RelocationType::FunctionIndexLeb => is_direct_call_reloc(module, body, r)
                && reloc_func_target(module, r.entry.ty, r.entry.index)
                    .is_some_and(|idx| is_demotable_callee(imported, func_slots, shared_rank, idx)),
            RelocationType::GlobalIndexLeb => is_global_op_reloc(module, body, r)
                && reloc_global_target(module, r.entry.ty, r.entry.index).is_some_and(|g| {
                    safe_globals.is_some_and(|s| s.contains(g)) && used_globals.contains(&g)
                }),
            RelocationType::TypeIndexLeb => {
                is_block_type_reloc(module, body, r) && (r.entry.index as usize) < module.types.len()
            }
            _ => false,
        })
        && body_ops_and_relocs_demotable(module, body)
}

/// Decodes a candidate body's operator stream (using `body.ops_start` recorded by `reloc.rs`
/// from `FunctionBody::get_binary_reader_for_operators`) to reject unrewritten `call_ref` /
/// `return_call_ref` instructions, fail closed on decode errors, and verify each relocation lands
/// on the exact 5-byte immediate of a matching decoded operator rather than a payload byte.
fn body_ops_and_relocs_demotable(module: &ParsedModule, body: &ParsedFuncBody) -> bool {
    if body.body_range.start > body.ops_start
        || body.ops_start >= body.body_range.end
        || body.body_range.end > module.raw.len()
    {
        return false;
    }
    let reloc_count = body.relocs.len();
    let mut matched = [false; 32];
    if reloc_count > matched.len() {
        return false;
    }
    let reader = BinaryReader::new(&module.raw[body.ops_start..body.body_range.end], body.ops_start);
    let mut ops = OperatorsReader::new(reader).into_iter_with_offsets().peekable();
    while let Some(item) = ops.next() {
        let Ok((op, start)) = item else { return false };
        if matches!(
            op,
            Operator::CallRef { .. }
                | Operator::ReturnCallRef { .. }
                | Operator::CallIndirect { .. }
                | Operator::ReturnCallIndirect { .. }
        ) {
            return false;
        }
        if reloc_count == 0 {
            continue;
        }
        let end = match ops.peek() {
            Some(Ok((_, next))) => *next,
            Some(Err(_)) => return false,
            None => body.body_range.end,
        };
        let op_rel_off = start - body.body_range.start;
        if op_rel_off + 6 > end - body.body_range.start {
            continue;
        }
        for (i, r) in body.relocs.iter().enumerate() {
            if r.body_offset != op_rel_off + 1 {
                continue;
            }
            let ok = match r.entry.ty {
                RelocationType::FunctionIndexLeb => {
                    matches!(op, Operator::Call { .. } | Operator::ReturnCall { .. })
                }
                RelocationType::GlobalIndexLeb => {
                    matches!(op, Operator::GlobalGet { .. } | Operator::GlobalSet { .. })
                }
                RelocationType::TypeIndexLeb => matches!(
                    op,
                    Operator::Block { blockty: BlockType::FuncType(_) }
                        | Operator::Loop { blockty: BlockType::FuncType(_) }
                        | Operator::If { blockty: BlockType::FuncType(_) }
                ),
                _ => false,
            };
            if ok {
                matched[i] = true;
            }
        }
    }
    matched[..reloc_count].iter().all(|&m| m)
}

fn for_each_shared_direct_call(
    module: &ParsedModule,
    body: &ParsedFuncBody,
    imported: u32,
    shared_rank: &[u32],
    mut visit: impl FnMut(usize),
) {
    for &callee in module.edges.direct_funcs(&body.direct_funcs) {
        if let Some(rank) = rank_of(imported, shared_rank, callee) {
            visit(rank);
        }
    }
    for r in &body.relocs {
        if is_direct_call_reloc(module, body, r)
            && let Some(idx) = reloc_func_target(module, r.entry.ty, r.entry.index)
            && let Some(rank) = rank_of(imported, shared_rank, idx)
        {
            visit(rank);
        }
    }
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
