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

use wasmparser::{BinaryReader, Operator, OperatorsReader};

use crate::CliError;
use crate::split::dense::DenseMap;
use crate::split::graph::Owner;
use crate::split::patch::{PatchMaps, patch_data_relocs, write_section, write_sleb128_i64, write_uleb128_u32};
use crate::split::plan::ModulePlan;
use crate::split::reloc::{ParsedData, ParsedDataKind, ParsedModule};

/// Maximum empty alignment gap (in bytes) bridged with zero bytes between two `main` active
/// segments. Matches typical 16-byte SIMD/struct alignment without inflating sparse `.rodata`.
pub(super) const MAX_MAIN_GAP: u32 = 16;

/// One emitted Section 11 data segment covering one or more input `module.data_segments` entries.
pub(super) struct EmittedDataGroup {
    pub(super) memory_index: u32,
    pub(super) base_offset: u32,
    pub(super) total_len: usize,
    pub(super) coalesceable: bool,
    pub(super) members: Vec<u32>,
}

/// Returns every input data-segment index referenced by `memory.init` or `data.drop` in `funcs`.
pub(super) fn collect_indexed_data_segments(
    module: &ParsedModule,
    funcs: &[u32],
) -> Result<BTreeSet<u32>, CliError> {
    let mut out = BTreeSet::new();
    for &f in funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        if !body.uses_bulk_data {
            continue;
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
    indexed: &BTreeSet<u32>,
) -> Vec<EmittedDataGroup> {
    let is_main = plan.owner == Owner::Main;
    let (all_spans, dynamic_mems) = if is_main {
        build_occupied_spans(module)
    } else {
        (BTreeMap::new(), BTreeSet::new())
    };
    let mut groups: Vec<EmittedDataGroup> = Vec::with_capacity(plan.data_segments.len());
    for &d_idx in &plan.data_segments {
        let seg = &module.data_segments[d_idx as usize];
        let seg_len = seg.data.len();
        let (mem, off, can_coalesce) = match seg.kind {
            ParsedDataKind::Active { memory_index, offset_const: Some(off), .. }
                if !indexed.contains(&d_idx) =>
            {
                (memory_index, off, true)
            }
            _ => (0, 0, false),
        };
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
            let max_gap = if is_main && !dynamic_mems.contains(&mem) { MAX_MAIN_GAP } else { 0 };
            if gap <= max_gap && (gap == 0 || range_is_empty(all_spans.get(&mem), prev_end, off)) {
                prev.total_len += gap as usize + seg_len;
                prev.members.push(d_idx);
                continue;
            }
        }
        groups.push(EmittedDataGroup {
            memory_index: mem,
            base_offset: off,
            total_len: seg_len,
            coalesceable: can_coalesce,
            members: vec![d_idx],
        });
    }
    groups
}

/// Encodes Section 11 (Data) from `groups`, applying `reloc.DATA` patches to every member segment.
pub(super) fn write_data_section(
    module: &ParsedModule,
    groups: &[EmittedDataGroup],
    patch_maps: &PatchMaps<'_>,
    func_code_offsets: &DenseMap,
    out: &mut Vec<u8>,
) -> Result<(), CliError> {
    if groups.is_empty() {
        return Ok(());
    }
    let mut cap = 5usize;
    for group in groups {
        let first = &module.data_segments[group.members[0] as usize];
        let header = match &first.kind {
            ParsedDataKind::Passive => 1,
            ParsedDataKind::Active { memory_index, offset_expr, offset_const } => {
                let mem = if *memory_index == 0 { 1 } else { 6 };
                let off = if offset_const.is_some() { 7 } else { offset_expr.len() };
                mem + off
            }
        };
        let payload = if group.members.len() == 1 { first.data.len() } else { group.total_len };
        cap = cap.saturating_add(header).saturating_add(5).saturating_add(payload);
    }
    let mut sec = Vec::with_capacity(cap);
    write_uleb128_u32(groups.len() as u32, &mut sec);
    for group in groups {
        let first = &module.data_segments[group.members[0] as usize];
        match &first.kind {
            ParsedDataKind::Passive => sec.push(0x01),
            ParsedDataKind::Active { memory_index, offset_expr, offset_const } => {
                if *memory_index == 0 {
                    sec.push(0x00);
                } else {
                    sec.push(0x02);
                    write_uleb128_u32(*memory_index, &mut sec);
                }
                if let Some(off) = offset_const {
                    sec.push(0x41);
                    write_sleb128_i64(i64::from(*off), &mut sec);
                    sec.push(0x0B);
                } else {
                    sec.extend_from_slice(offset_expr);
                }
            }
        }
        if group.members.len() == 1 {
            write_uleb128_u32(first.data.len() as u32, &mut sec);
            append_patched_segment(module, first, patch_maps, func_code_offsets, &mut sec)?;
            continue;
        }
        let mut total_len = 0usize;
        let mut cursor = group.base_offset;
        for &d_idx in &group.members {
            let seg = &module.data_segments[d_idx as usize];
            let off = active_const_offset(&seg.kind)?;
            if off > cursor {
                total_len += (off - cursor) as usize;
            }
            total_len += seg.data.len();
            cursor = off.wrapping_add(seg.data.len() as u32);
        }
        write_uleb128_u32(total_len as u32, &mut sec);
        let mut cursor = group.base_offset;
        for &d_idx in &group.members {
            let seg = &module.data_segments[d_idx as usize];
            let off = active_const_offset(&seg.kind)?;
            if off > cursor {
                sec.resize(sec.len() + (off - cursor) as usize, 0);
            }
            append_patched_segment(module, seg, patch_maps, func_code_offsets, &mut sec)?;
            cursor = off.wrapping_add(seg.data.len() as u32);
        }
    }
    write_section(11, &sec, out);
    Ok(())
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

/// Builds sorted, merged (strictly disjoint) occupied active byte intervals per memory, plus the
/// set of memories containing any dynamic (non-constant-offset) active segment.
fn build_occupied_spans(module: &ParsedModule) -> (BTreeMap<u32, Vec<(u32, u32)>>, BTreeSet<u32>) {
    let mut by_mem: BTreeMap<u32, Vec<(u32, u32)>> = BTreeMap::new();
    let mut dynamic = BTreeSet::new();
    for seg in &module.data_segments {
        match seg.kind {
            ParsedDataKind::Active { memory_index, offset_const: Some(off), .. } => {
                let len = u32::try_from(seg.data.len()).unwrap_or(u32::MAX);
                let end = off.saturating_add(len);
                if end > off {
                    by_mem.entry(memory_index).or_default().push((off, end));
                }
            }
            ParsedDataKind::Active { memory_index, offset_const: None, .. } => {
                dynamic.insert(memory_index);
            }
            ParsedDataKind::Passive => {}
        }
    }
    for spans in by_mem.values_mut() {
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
    (by_mem, dynamic)
}

/// True iff `[start, end)` is disjoint from every interval in the sorted disjoint slice `spans`.
fn range_is_empty(spans: Option<&Vec<(u32, u32)>>, start: u32, end: u32) -> bool {
    let Some(spans) = spans else { return true };
    let pos = spans.partition_point(|&(s, _)| s < end);
    !(pos > 0 && spans[pos - 1].1 > start)
}