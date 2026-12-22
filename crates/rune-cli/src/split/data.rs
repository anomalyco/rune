//! Active data-segment coalescing for `rune split`.
//!
//! Linking a large Rust/Wasm app with `--no-merge-data-segments` so each `.rodata` item can be
//! assigned to its owning chunk can emit more than 100,000 tiny active segments, exceeding the
//! WebAssembly / `wasmparser` / `wasm-bindgen` validation ceiling of 100,000 data segments per
//! module and adding per-segment header overhead.
//!
//! After reachability partitioning assigns each segment to `main`, `shared`, or a feature chunk,
//! this pass merges adjacent same-owner active constant-offset segments back together:
//! - Exact-contiguous runs (`prev_end == next_offset`) merge in every emitted module.
//! - Small alignment gaps (`<= 16` bytes) zero-fill and merge **only** in `main` (which runs once
//!   against freshly zero-initialized linear memory at instantiation), strictly when the gap does
//!   not overlap any other data segment in the input module and the memory contains no dynamic
//!   (non-constant-offset) active segment. Non-`main` chunks stay exact-contiguous so loading a
//!   chunk later cannot overwrite memory between its segments.
//! - Passive segments and segments referenced by `memory.init` or `data.drop` never coalesce so
//!   their 1-to-1 `data_map` indices remain valid.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::slice;

use wasmparser::{BinaryReader, ExternalKind, Operator, OperatorsReader, RelocationType};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::dense::{DenseBitSet, DenseMap, check_dense_index};
use crate::split::graph::Owner;
use crate::split::patch::{
    PatchMaps, patch_data_relocs, sleb128_len, uleb128_len, write_section, write_sleb128_i64,
    write_streamed_section, write_uleb128_u32,
};
use crate::split::plan::{ModulePlan, PlannedExport, PlannedExportTarget, SPLIT_GUARD_PREFIX};
use crate::split::reloc::{LinkingSymbol, ParsedData, ParsedDataKind, ParsedModule};

/// Maximum empty alignment gap (in bytes) bridged with zero bytes between two `main` active
/// segments. Matches typical 16-byte SIMD/struct alignment without inflating sparse `.rodata`.
pub(super) const MAX_MAIN_GAP: u32 = 16;

/// Exclusive upper bound for direct dense `memory_index` storage in [`OccupiedSpans`].
/// Indices at or above this limit spill into lazy `BTreeMap`/`BTreeSet` overflow so malformed
/// modules cannot force huge allocations.
const DENSE_MEMORY_LIMIT: usize = 256;

/// One emitted Section 11 data segment covering one or more input `module.data_segments` entries.
pub(super) struct EmittedDataGroup {
    pub(super) memory_index: u32,
    pub(super) base_offset: u32,
    pub(super) total_len: usize,
    pub(super) coalesceable: bool,
    member_range: Range<u32>,
}

/// Flat CSR storage for emitted Section 11 data-segment groups and their input segment indices.
///
/// Packs every group's member indices contiguously into `members` instead of allocating one
/// `Vec<u32>` per group (critical under `--no-merge-data-segments` with 100,000+ active segments).
pub(super) struct EmittedDataGroups {
    pub(super) groups: Vec<EmittedDataGroup>,
    members: Vec<u32>,
}

impl EmittedDataGroups {
    /// Returns the number of emitted data-segment groups.
    pub(super) fn len(&self) -> usize {
        self.groups.len()
    }

    /// Returns `true` if there are no emitted data-segment groups.
    pub(super) fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Iterates over emitted groups in emission order.
    pub(super) fn iter(&self) -> slice::Iter<'_, EmittedDataGroup> {
        self.groups.iter()
    }

    /// Returns the contiguous input `module.data_segments` indices belonging to `group`.
    pub(super) fn members(&self, group: &EmittedDataGroup) -> &[u32] {
        &self.members[group.member_range.start as usize..group.member_range.end as usize]
    }
}

/// Returns every input data-segment index referenced by `memory.init` or `data.drop` in `funcs`.
///
/// Rejects indices at or above `module.data_segments.len()` before inserting into `DenseBitSet`.
pub(super) fn collect_indexed_data_segments(
    module: &ParsedModule,
    funcs: &[u32],
) -> Result<DenseBitSet, CliError> {
    let data_len = module.data_segments.len();
    let mut out = DenseBitSet::new();
    let mut reserved = false;
    for &f in funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        if !body.uses_bulk_data {
            continue;
        }
        if !reserved {
            out = DenseBitSet::with_capacity_bits(data_len);
            reserved = true;
        }
        let mut reader = OperatorsReader::new(BinaryReader::new(
            &module.raw[body.ops_start..body.body_range.end],
            body.ops_start,
        ));
        while !reader.eof() {
            let op = reader.read().map_err(|err| {
                CliError::new(format!("failed decoding bulk-memory op in func {f}: {err}"))
            })?;
            match op {
                Operator::MemoryInit { data_index, .. } | Operator::DataDrop { data_index } => {
                    check_dense_index(data_index, data_len, "data segment")?;
                    out.insert(data_index);
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

/// Groups canonically sorted `plan.data_segments` into coalesced output segments.
pub(super) fn coalesce_data_segments(
    module: &ParsedModule,
    plan: &ModulePlan,
    indexed: &DenseBitSet,
) -> EmittedDataGroups {
    let is_main = plan.owner == Owner::Main;
    let occupied = if is_main { build_occupied_spans(module) } else { OccupiedSpans::default() };
    let seg_count = plan.data_segments.len();
    assert!(u32::try_from(seg_count).is_ok(), "data segment count exceeds u32::MAX");
    let mut groups: Vec<EmittedDataGroup> = Vec::with_capacity(seg_count);
    let mut members: Vec<u32> = Vec::with_capacity(seg_count);
    for &d_idx in &plan.data_segments {
        let seg = &module.data_segments[d_idx as usize];
        let seg_len = seg.data.len();
        let (mem, off, can_coalesce) = match seg.kind {
            ParsedDataKind::Active { memory_index, offset_const: Some(off), .. }
                if !indexed.contains(d_idx) =>
            {
                (memory_index, off, true)
            }
            _ => (0, 0, false),
        };
        let member_start = members.len() as u32;
        members.push(d_idx);
        let member_end = members.len() as u32;
        if can_coalesce
            && let Some(seg_len_u32) = u32::try_from(seg_len).ok()
            && off.checked_add(seg_len_u32).is_some()
            && let Some(prev) = groups.last_mut()
            && prev.coalesceable
            && prev.memory_index == mem
            && let Some(prev_len_u32) = u32::try_from(prev.total_len).ok()
            && let Some(prev_end) = prev.base_offset.checked_add(prev_len_u32)
            && let Some(gap) = off.checked_sub(prev_end)
        {
            let max_gap = if is_main && !occupied.is_dynamic(mem) { MAX_MAIN_GAP } else { 0 };
            if gap <= max_gap && (gap == 0 || range_is_empty(occupied.spans(mem), prev_end, off)) {
                debug_assert_eq!(prev.member_range.end, member_start);
                prev.total_len += gap as usize + seg_len;
                prev.member_range.end = member_end;
                continue;
            }
        }
        groups.push(EmittedDataGroup {
            memory_index: mem,
            base_offset: off,
            total_len: seg_len,
            coalesceable: can_coalesce,
            member_range: member_start..member_end,
        });
    }
    EmittedDataGroups { groups, members }
}

/// Returns the exact encoded Section 11 payload byte length (excluding the section header), or `0`
/// when `groups` is empty.
pub(super) fn data_section_payload_len(module: &ParsedModule, groups: &EmittedDataGroups) -> usize {
    if groups.is_empty() {
        return 0;
    }
    let mut total = uleb128_len(groups.len() as u32);
    for group in groups.iter() {
        let members = groups.members(group);
        let first = &module.data_segments[members[0] as usize];
        let header = match &first.kind {
            ParsedDataKind::Passive => 1,
            ParsedDataKind::Active { memory_index, offset_expr, offset_const } => {
                let mem = if *memory_index == 0 { 1 } else { 1 + uleb128_len(*memory_index) };
                let off = match offset_const {
                    Some(off) => 2 + sleb128_len(i64::from(*off)),
                    None => offset_expr.len(),
                };
                mem + off
            }
        };
        let payload = if members.len() == 1 { first.data.len() } else { group.total_len };
        total = total
            .saturating_add(header)
            .saturating_add(uleb128_len(payload as u32))
            .saturating_add(payload);
    }
    total
}

/// Streams Section 11 (Data) directly into `out`, applying `reloc.DATA` patches to every member.
pub(super) fn write_data_section(
    module: &ParsedModule,
    groups: &EmittedDataGroups,
    patch_maps: &PatchMaps<'_>,
    func_code_offsets: &DenseMap,
    out: &mut Vec<u8>,
) -> Result<(), CliError> {
    if groups.is_empty() {
        return Ok(());
    }
    let exact_payload_len = data_section_payload_len(module, groups);
    let exact_u32 = u32::try_from(exact_payload_len)
        .map_err(|_| CliError::new("encoded wasm data section exceeds u32::MAX bytes"))?;
    let total_bytes = 1usize
        .checked_add(uleb128_len(exact_u32))
        .and_then(|n| n.checked_add(exact_payload_len))
        .ok_or_else(|| CliError::new("encoded wasm data section exceeds address space"))?;
    out.reserve(total_bytes);
    write_streamed_section(11, exact_u32, out, |data, sec_payload_start| {
        write_uleb128_u32(groups.len() as u32, data);
        for group in groups.iter() {
            let members = groups.members(group);
            let first = &module.data_segments[members[0] as usize];
            match &first.kind {
                ParsedDataKind::Passive => data.push(0x01),
                ParsedDataKind::Active { memory_index, offset_expr, offset_const } => {
                    if *memory_index == 0 {
                        data.push(0x00);
                    } else {
                        data.push(0x02);
                        write_uleb128_u32(*memory_index, data);
                    }
                    if let Some(off) = offset_const {
                        data.push(0x41);
                        write_sleb128_i64(i64::from(*off), data);
                        data.push(0x0B);
                    } else {
                        data.extend_from_slice(offset_expr);
                    }
                }
            }
            if members.len() == 1 {
                write_uleb128_u32(first.data.len() as u32, data);
                append_patched_segment(module, first, patch_maps, func_code_offsets, data)?;
                continue;
            }
            write_uleb128_u32(group.total_len as u32, data);
            let payload_start = data.len();
            let mut cursor = group.base_offset;
            for &d_idx in members {
                let seg = &module.data_segments[d_idx as usize];
                let off = active_const_offset(&seg.kind)?;
                if off > cursor {
                    data.resize(data.len() + (off - cursor) as usize, 0);
                }
                append_patched_segment(module, seg, patch_maps, func_code_offsets, data)?;
                cursor = off.wrapping_add(seg.data.len() as u32);
            }
            debug_assert_eq!(data.len() - payload_start, group.total_len);
        }
        debug_assert_eq!(data.len() - sec_payload_start, exact_payload_len);
        Ok(())
    })
}

fn active_const_offset(kind: &ParsedDataKind) -> Result<u32, CliError> {
    match kind {
        ParsedDataKind::Active { offset_const: Some(off), .. } => Ok(*off),
        _ => Err(CliError::new("non-constant active segment in coalesced data group")),
    }
}

fn append_patched_segment(
    module: &ParsedModule,
    seg: &ParsedData,
    patch_maps: &PatchMaps<'_>,
    func_code_offsets: &DenseMap,
    sec: &mut Vec<u8>,
) -> Result<(), CliError> {
    let seg_start = sec.len();
    sec.extend_from_slice(&seg.data);
    if !seg.relocs.is_empty() {
        patch_data_relocs(module, &seg.relocs, patch_maps, func_code_offsets, &mut sec[seg_start..])?;
    }
    Ok(())
}

/// Sorted, merged (strictly disjoint) occupied active byte intervals per memory, plus the set of
/// memories containing any dynamic (non-constant-offset) active segment.
#[derive(Default)]
struct OccupiedSpans {
    by_mem: Vec<Vec<(u32, u32)>>,
    dynamic: DenseBitSet,
    overflow_by_mem: BTreeMap<u32, Vec<(u32, u32)>>,
    overflow_dynamic: BTreeSet<u32>,
}

impl OccupiedSpans {
    fn is_dynamic(&self, memory_index: u32) -> bool {
        if (memory_index as usize) < DENSE_MEMORY_LIMIT {
            self.dynamic.contains(memory_index)
        } else {
            self.overflow_dynamic.contains(&memory_index)
        }
    }

    fn spans(&self, memory_index: u32) -> &[(u32, u32)] {
        let idx = memory_index as usize;
        if idx < DENSE_MEMORY_LIMIT {
            self.by_mem.get(idx).map_or(&[], Vec::as_slice)
        } else {
            self.overflow_by_mem.get(&memory_index).map_or(&[], Vec::as_slice)
        }
    }
}

/// Builds sorted, merged (strictly disjoint) occupied active byte intervals per memory, plus the
/// set of memories containing any dynamic (non-constant-offset) active segment.
fn build_occupied_spans(module: &ParsedModule) -> OccupiedSpans {
    let mut occupied = OccupiedSpans::default();
    for seg in &module.data_segments {
        match seg.kind {
            ParsedDataKind::Active { memory_index, offset_const: Some(off), .. } => {
                let len = u32::try_from(seg.data.len()).unwrap_or(u32::MAX);
                let end = off.saturating_add(len);
                if end > off {
                    let idx = memory_index as usize;
                    if idx < DENSE_MEMORY_LIMIT {
                        if idx >= occupied.by_mem.len() {
                            occupied.by_mem.resize_with(idx + 1, Vec::new);
                        }
                        occupied.by_mem[idx].push((off, end));
                    } else {
                        occupied.overflow_by_mem.entry(memory_index).or_default().push((off, end));
                    }
                }
            }
            ParsedDataKind::Active { memory_index, offset_const: None, .. } => {
                if (memory_index as usize) < DENSE_MEMORY_LIMIT {
                    occupied.dynamic.insert(memory_index);
                } else {
                    occupied.overflow_dynamic.insert(memory_index);
                }
            }
            ParsedDataKind::Passive => {}
        }
    }
    for spans in &mut occupied.by_mem {
        sort_and_merge_spans(spans);
    }
    for spans in occupied.overflow_by_mem.values_mut() {
        sort_and_merge_spans(spans);
    }
    occupied
}

fn sort_and_merge_spans(spans: &mut Vec<(u32, u32)>) {
    if spans.len() < 2 {
        return;
    }
    rune_core::sort::small_sort_unstable_by(spans, |a, b| a < b);
    let mut write = 0usize;
    for read in 0..spans.len() {
        let (s, e) = spans[read];
        if write > 0 && s <= spans[write - 1].1 {
            spans[write - 1].1 = spans[write - 1].1.max(e);
        } else {
            spans[write] = (s, e);
            write += 1;
        }
    }
    spans.truncate(write);
}

/// True iff `[start, end)` is disjoint from every interval in the sorted disjoint slice `spans`.
fn range_is_empty(spans: &[(u32, u32)], start: u32, end: u32) -> bool {
    let pos = spans.partition_point(|&(s, _)| s < end);
    !(pos > 0 && spans[pos - 1].1 > start)
}
/// Emits Section 9 (Element) with contiguous active `Table(0)` function runs, an optional
/// declarative segment for surviving `ref.func` targets, and explicit `ref.null func` runs
/// when overwriting slots of an imported or explicitly initialized `Table(0)`.
pub(super) fn write_element_section(
    mapped_active: &[(u32, u32)],
    declared: &DenseBitSet,
    null_elements: &[u32],
    sec: &mut Vec<u8>,
    out: &mut Vec<u8>,
) {
    if mapped_active.is_empty() && declared.is_empty() && null_elements.is_empty() {
        return;
    }
    let runs = coalesce_element_runs(mapped_active);
    let null_runs = coalesce_slot_runs(null_elements);
    sec.clear();
    write_uleb128_u32((runs.len() + usize::from(!declared.is_empty()) + null_runs.len()) as u32, sec);
    for (start_slot, range) in runs {
        sec.extend_from_slice(&[0x00, 0x41]);
        write_sleb128_i64(start_slot as i32 as i64, sec);
        sec.push(0x0B);
        write_uleb128_u32(range.len() as u32, sec);
        for &(_, mapped) in &mapped_active[range] {
            write_uleb128_u32(mapped, sec);
        }
    }
    if !declared.is_empty() {
        sec.extend_from_slice(&[0x03, 0x00]);
        write_uleb128_u32(declared.len() as u32, sec);
        for out_idx in declared {
            write_uleb128_u32(out_idx, sec);
        }
    }
    for (start_slot, len) in null_runs {
        sec.extend_from_slice(&[0x04, 0x41]);
        write_sleb128_i64(start_slot as i32 as i64, sec);
        sec.push(0x0B);
        write_uleb128_u32(len, sec);
        for _ in 0..len {
            sec.extend_from_slice(&[0xD0, 0x70, 0x0B]); // ref.null func; end
        }
    }
    write_section(9, sec, out);
}

fn coalesce_element_runs(entries: &[(u32, u32)]) -> Vec<(u32, Range<usize>)> {
    let mut runs: Vec<(u32, Range<usize>)> = Vec::new();
    for (idx, &(slot, _)) in entries.iter().enumerate() {
        if let Some((start, range)) = runs.last_mut()
            && start.checked_add(range.len() as u32) == Some(slot)
        {
            range.end = idx + 1;
            continue;
        }
        runs.push((slot, idx..idx + 1));
    }
    runs
}

fn coalesce_slot_runs(slots: &[u32]) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &slot in slots {
        if let Some((start, len)) = runs.last_mut()
            && start.checked_add(*len) == Some(slot)
        {
            *len += 1;
            continue;
        }
        runs.push((slot, 1));
    }
    runs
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

fn global_reloc_target(module: &ParsedModule, ty: RelocationType, sym_idx: u32) -> Option<u32> {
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