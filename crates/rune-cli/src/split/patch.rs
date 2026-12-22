//! LLVM WebAssembly relocation patching (`reloc.CODE` and `reloc.DATA`) and LEB128 helpers.
//!
//! Preserves exact 5-byte / 10-byte padded LEB128 and 4-byte / 8-byte fixed-width relocation
//! encodings with addends, and treats `R_WASM_TYPE_INDEX_LEB` as a direct WASM type-section index.

use std::ops::Range;

use wasmparser::{
    AbstractHeapType, DefinedDataSymbol, FuncType, GlobalType, HeapType, MemoryType, RefType,
    RelocationEntry, RelocationType, SymbolFlags, TableType, ValType,
};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::dense::DenseMap;
use crate::split::reloc::{BodyReloc, DataReloc, LinkingSymbol, ParsedDataKind, ParsedModule};

/// Deferred `FunctionOffsetI32`/`FunctionOffsetI64` patch resolved once Code body offsets are known.
#[derive(Debug, Clone, Copy)]
pub struct DeferredFuncOffsetPatch {
    pub offset: usize,
    pub target_input_func: u32,
    pub addend: i64,
    pub is_64: bool,
}

/// Remapping context used when patching `reloc.CODE` and `reloc.DATA`.
pub struct PatchMaps<'a> {
    pub module_name: &'a str,
    pub type_map: &'a DenseMap,
    pub func_map: &'a DenseMap,
    pub global_map: &'a DenseMap,
    pub table_slots: &'a DenseMap,
}

/// Reusable scratch buffers for patching and rewriting one function body without per-body `Vec` allocations.
#[derive(Default)]
pub(super) struct BodyEmitScratch {
    pub(super) patched_body: Vec<u8>,
    pub(super) patched_ranges: Vec<Range<usize>>,
    pub(super) deferred: Vec<DeferredFuncOffsetPatch>,
    pub(super) final_body: Vec<u8>,
    pub(super) remapped_deferred: Vec<DeferredFuncOffsetPatch>,
}

/// Copies `raw_body` into `scratch.patched_body`, patches all `reloc.CODE` entries in place,
/// sorts `scratch.patched_ranges` ascending by start offset when unsorted, and populates
/// `scratch.deferred` in original relocation order.
///
/// Clears all `BodyEmitScratch` buffers on entry while keeping their existing heap capacities.
pub(super) fn patch_code_relocs_into(
    module: &ParsedModule,
    raw_body: &[u8],
    relocs: &[BodyReloc],
    maps: &PatchMaps<'_>,
    scratch: &mut BodyEmitScratch,
) -> Result<(), CliError> {
    scratch.patched_body.clear();
    scratch.patched_body.extend_from_slice(raw_body);
    scratch.patched_ranges.clear();
    scratch.patched_ranges.reserve(relocs.len());
    scratch.deferred.clear();
    scratch.final_body.clear();
    scratch.remapped_deferred.clear();
    patch_code_relocs_slices(
        module,
        relocs,
        maps,
        &mut scratch.patched_body,
        &mut scratch.patched_ranges,
        &mut scratch.deferred,
    )?;
    if !scratch.patched_ranges.is_sorted_by_key(|r| r.start) {
        scratch.patched_ranges.sort_unstable_by_key(|r| (r.start, r.end));
    }
    Ok(())
}

/// Returns whether any range in `ranges` (sorted ascending by `start`) overlaps
/// `rel_start..rel_end` under `r.start < rel_end && rel_start < r.end`, advancing `cur`
/// past ranges ending at or before `rel_start`.
pub(super) fn has_overlapping_range(
    ranges: &[Range<usize>],
    cur: &mut usize,
    rel_start: usize,
    rel_end: usize,
) -> bool {
    while *cur < ranges.len() && ranges[*cur].end <= rel_start {
        *cur += 1;
    }
    let mut j = *cur;
    while j < ranges.len() && ranges[j].start < rel_end {
        if rel_start < ranges[j].end {
            return true;
        }
        j += 1;
    }
    false
}

/// Appends remapped `FunctionOffset*` patches from `deferred` that lie completely inside
/// `rel_range`, using `cur` when `sorted` is true and scanning linearly in original order
/// otherwise so overlapping unsorted patches keep their sequential write order.
pub(super) fn remap_deferred_in_op(
    deferred: &[DeferredFuncOffsetPatch],
    sorted: bool,
    cur: &mut usize,
    rel_range: Range<usize>,
    out_pos: usize,
    remapped: &mut Vec<DeferredFuncOffsetPatch>,
) -> Result<(), CliError> {
    if !sorted {
        for &d in deferred {
            let width = if d.is_64 { 8usize } else { 4usize };
            if rel_range.start <= d.offset
                && d.offset.checked_add(width).is_some_and(|e| e <= rel_range.end)
            {
                push_remapped_deferred(d, rel_range.start, out_pos, remapped)?;
            }
        }
        return Ok(());
    }
    while *cur < deferred.len() && deferred[*cur].offset < rel_range.start {
        *cur += 1;
    }
    let mut j = *cur;
    while j < deferred.len() && deferred[j].offset < rel_range.end {
        let d = deferred[j];
        let width = if d.is_64 { 8usize } else { 4usize };
        if d.offset.checked_add(width).is_some_and(|e| e <= rel_range.end) {
            push_remapped_deferred(d, rel_range.start, out_pos, remapped)?;
        }
        j += 1;
    }
    Ok(())
}

fn push_remapped_deferred(
    d: DeferredFuncOffsetPatch,
    rel_start: usize,
    out_pos: usize,
    remapped: &mut Vec<DeferredFuncOffsetPatch>,
) -> Result<(), CliError> {
    let offset = out_pos.checked_add(d.offset - rel_start).ok_or_else(|| {
        error_fmt(format_args!(
            "remapped deferred FunctionOffset offset overflows usize at {out_pos}"
        ))
    })?;
    remapped.push(DeferredFuncOffsetPatch { offset, ..d });
    Ok(())
}

/// Returns the symbol index of the first `FunctionIndexLeb` relocation in `relocs` whose
/// `body_offset` lies in `range`, using `cur` when `sorted` is true and scanning linearly otherwise.
pub(super) fn find_func_index_reloc_symbol(
    relocs: &[BodyReloc],
    sorted: bool,
    cur: &mut usize,
    range: Range<usize>,
) -> Option<u32> {
    if !sorted {
        return relocs
            .iter()
            .find(|r| {
                r.entry.ty == RelocationType::FunctionIndexLeb
                    && range.start <= r.body_offset
                    && r.body_offset < range.end
            })
            .map(|r| r.entry.index);
    }
    while *cur < relocs.len() && relocs[*cur].body_offset < range.start {
        *cur += 1;
    }
    let mut j = *cur;
    while j < relocs.len() && relocs[j].body_offset < range.end {
        if relocs[j].entry.ty == RelocationType::FunctionIndexLeb {
            return Some(relocs[j].entry.index);
        }
        j += 1;
    }
    None
}

/// Patches all `reloc.CODE` entries directly inside `body_buf` (preserving 5/10-byte LEB widths),
/// returning byte ranges patched by relocations and any deferred `FunctionOffset*` patches.
pub fn patch_code_relocs(
    module: &ParsedModule,
    relocs: &[BodyReloc],
    maps: &PatchMaps<'_>,
    body_buf: &mut [u8],
) -> Result<(Vec<Range<usize>>, Vec<DeferredFuncOffsetPatch>), CliError> {
    let mut patched_ranges = Vec::with_capacity(relocs.len());
    let mut deferred = Vec::new();
    patch_code_relocs_slices(module, relocs, maps, body_buf, &mut patched_ranges, &mut deferred)?;
    Ok((patched_ranges, deferred))
}

fn patch_code_relocs_slices(
    module: &ParsedModule,
    relocs: &[BodyReloc],
    maps: &PatchMaps<'_>,
    body_buf: &mut [u8],
    patched_ranges: &mut Vec<Range<usize>>,
    deferred: &mut Vec<DeferredFuncOffsetPatch>,
) -> Result<(), CliError> {
    for reloc in relocs {
        let off = reloc.body_offset;
        let extent = reloc.entry.ty.extent();
        let end = off.checked_add(extent).filter(|&e| e <= body_buf.len()).ok_or_else(|| {
            error_fmt(format_args!(
                "`reloc.CODE` {:?} range at offset {off} (width {extent}) out of bounds for body length {} in `{}`",
                reloc.entry.ty,
                body_buf.len(),
                maps.module_name
            ))
        })?;

        match reloc.entry.ty {
            RelocationType::FunctionIndexLeb => {
                let old_fn = resolve_func_sym(module, reloc.entry.index)?;
                let new_fn = lookup(maps.func_map, old_fn, "FunctionIndexLeb", maps.module_name)?;
                body_buf[off..end].copy_from_slice(&encode_uleb128_u32_padded5(new_fn));
            }
            RelocationType::FunctionIndexI32 => {
                let old_fn = resolve_func_sym(module, reloc.entry.index)?;
                let new_fn = lookup(maps.func_map, old_fn, "FunctionIndexI32", maps.module_name)?;
                body_buf[off..end].copy_from_slice(&new_fn.to_le_bytes());
            }
            RelocationType::TypeIndexLeb => {
                // `R_WASM_TYPE_INDEX_LEB` indexes the WASM Type section directly, NOT the symtab!
                let new_ty =
                    lookup(maps.type_map, reloc.entry.index, "TypeIndexLeb", maps.module_name)?;
                body_buf[off..end].copy_from_slice(&encode_uleb128_u32_padded5(new_ty));
            }
            RelocationType::GlobalIndexLeb => {
                let old_g = resolve_global_sym(module, reloc.entry.index)?;
                let new_g = lookup(maps.global_map, old_g, "GlobalIndexLeb", maps.module_name)?;
                body_buf[off..end].copy_from_slice(&encode_uleb128_u32_padded5(new_g));
            }
            RelocationType::GlobalIndexI32 => {
                let old_g = resolve_global_sym(module, reloc.entry.index)?;
                let new_g = lookup(maps.global_map, old_g, "GlobalIndexI32", maps.module_name)?;
                body_buf[off..end].copy_from_slice(&new_g.to_le_bytes());
            }
            RelocationType::TableIndexSleb => {
                let slot = resolve_table_slot(module, reloc.entry.index, maps)?;
                body_buf[off..end].copy_from_slice(&encode_sleb128_i32_padded5(slot as i32));
            }
            RelocationType::TableIndexI32 => {
                let slot = resolve_table_slot(module, reloc.entry.index, maps)?;
                body_buf[off..end].copy_from_slice(&slot.to_le_bytes());
            }
            RelocationType::TableIndexSleb64 => {
                let slot = resolve_table_slot(module, reloc.entry.index, maps)?;
                body_buf[off..end].copy_from_slice(&encode_sleb128_i64_padded10(slot as i64));
            }
            RelocationType::TableIndexI64 => {
                let slot = resolve_table_slot(module, reloc.entry.index, maps)?;
                body_buf[off..end].copy_from_slice(&(slot as u64).to_le_bytes());
            }
            RelocationType::TableNumberLeb => {
                // Table 0 (`__indirect_function_table`) remains table 0 in main and all chunks.
                body_buf[off..end].copy_from_slice(&encode_uleb128_u32_padded5(0));
            }
            RelocationType::MemoryAddrLeb => {
                if let Some(addr) = resolve_memory_addr(module, reloc.entry)? {
                    let v = u32::try_from(addr).map_err(|_| {
                        error_fmt(format_args!("MemoryAddrLeb address {addr} out of u32 range"))
                    })?;
                    body_buf[off..end].copy_from_slice(&encode_uleb128_u32_padded5(v));
                }
            }
            RelocationType::MemoryAddrSleb => {
                if let Some(addr) = resolve_memory_addr(module, reloc.entry)? {
                    let v = i32::try_from(addr).map_err(|_| {
                        error_fmt(format_args!("MemoryAddrSleb address {addr} out of i32 range"))
                    })?;
                    body_buf[off..end].copy_from_slice(&encode_sleb128_i32_padded5(v));
                }
            }
            RelocationType::MemoryAddrI32 => {
                if let Some(addr) = resolve_memory_addr(module, reloc.entry)? {
                    let v = u32::try_from(addr).map_err(|_| {
                        error_fmt(format_args!("MemoryAddrI32 address {addr} out of u32 range"))
                    })?;
                    body_buf[off..end].copy_from_slice(&v.to_le_bytes());
                }
            }
            RelocationType::MemoryAddrLeb64 => {
                if let Some(addr) = resolve_memory_addr(module, reloc.entry)? {
                    let v = u64::try_from(addr).map_err(|_| {
                        error_fmt(format_args!("MemoryAddrLeb64 address {addr} out of u64 range"))
                    })?;
                    body_buf[off..end].copy_from_slice(&encode_uleb128_u64_padded10(v));
                }
            }
            RelocationType::MemoryAddrSleb64 => {
                if let Some(addr) = resolve_memory_addr(module, reloc.entry)? {
                    body_buf[off..end].copy_from_slice(&encode_sleb128_i64_padded10(addr));
                }
            }
            RelocationType::MemoryAddrI64 => {
                if let Some(addr) = resolve_memory_addr(module, reloc.entry)? {
                    let v = u64::try_from(addr).map_err(|_| {
                        error_fmt(format_args!("MemoryAddrI64 address {addr} out of u64 range"))
                    })?;
                    body_buf[off..end].copy_from_slice(&v.to_le_bytes());
                }
            }
            RelocationType::FunctionOffsetI32 | RelocationType::FunctionOffsetI64 => {
                let old_fn = resolve_func_sym(module, reloc.entry.index)?;
                deferred.push(DeferredFuncOffsetPatch {
                    offset: off,
                    target_input_func: old_fn,
                    addend: reloc.entry.addend,
                    is_64: matches!(reloc.entry.ty, RelocationType::FunctionOffsetI64),
                });
            }
            other => {
                return Err(error_fmt(format_args!(
                    "unsupported `reloc.CODE` relocation type {:?} in `{}`",
                    other, maps.module_name
                )));
            }
        }
        patched_ranges.push(off..end);
    }

    Ok(())
}

/// Patches all `reloc.DATA` entries inside a single data segment's payload bytes.
pub fn patch_data_relocs(
    module: &ParsedModule,
    relocs: &[DataReloc],
    maps: &PatchMaps<'_>,
    func_code_offsets: &DenseMap,
    data_buf: &mut [u8],
) -> Result<(), CliError> {
    for reloc in relocs {
        let off = reloc.data_offset;
        let extent = reloc.entry.ty.extent();
        let end = off.checked_add(extent).filter(|&e| e <= data_buf.len()).ok_or_else(|| {
            error_fmt(format_args!(
                "`reloc.DATA` {:?} range at offset {off} (width {extent}) out of bounds for data length {} in `{}`",
                reloc.entry.ty,
                data_buf.len(),
                maps.module_name
            ))
        })?;

        match reloc.entry.ty {
            RelocationType::TableIndexI32 => {
                let slot = resolve_table_slot(module, reloc.entry.index, maps)?;
                data_buf[off..end].copy_from_slice(&slot.to_le_bytes());
            }
            RelocationType::TableIndexI64 => {
                let slot = resolve_table_slot(module, reloc.entry.index, maps)?;
                data_buf[off..end].copy_from_slice(&(slot as u64).to_le_bytes());
            }
            RelocationType::MemoryAddrI32 => {
                if let Some(addr) = resolve_memory_addr(module, reloc.entry)? {
                    let v = u32::try_from(addr).map_err(|_| {
                        error_fmt(format_args!("reloc.DATA MemoryAddrI32 {addr} out of u32 range"))
                    })?;
                    data_buf[off..end].copy_from_slice(&v.to_le_bytes());
                }
            }
            RelocationType::MemoryAddrI64 => {
                if let Some(addr) = resolve_memory_addr(module, reloc.entry)? {
                    let v = u64::try_from(addr).map_err(|_| {
                        error_fmt(format_args!("reloc.DATA MemoryAddrI64 {addr} out of u64 range"))
                    })?;
                    data_buf[off..end].copy_from_slice(&v.to_le_bytes());
                }
            }
            RelocationType::FunctionIndexI32 => {
                let old_fn = resolve_func_sym(module, reloc.entry.index)?;
                let new_fn = lookup(maps.func_map, old_fn, "FunctionIndexI32", maps.module_name)?;
                data_buf[off..end].copy_from_slice(&new_fn.to_le_bytes());
            }
            RelocationType::GlobalIndexI32 => {
                let old_g = resolve_global_sym(module, reloc.entry.index)?;
                let new_g = lookup(maps.global_map, old_g, "GlobalIndexI32", maps.module_name)?;
                data_buf[off..end].copy_from_slice(&new_g.to_le_bytes());
            }
            RelocationType::FunctionOffsetI32 | RelocationType::FunctionOffsetI64 => {
                let old_fn = resolve_func_sym(module, reloc.entry.index)?;
                let code_off = lookup(
                    func_code_offsets,
                    old_fn,
                    "FunctionOffset",
                    maps.module_name,
                )?;
                let is_64 = matches!(reloc.entry.ty, RelocationType::FunctionOffsetI64);
                let val =
                    checked_func_offset(code_off, reloc.entry.addend, is_64, maps.module_name)?;
                if is_64 {
                    data_buf[off..end].copy_from_slice(&val.to_le_bytes());
                } else {
                    data_buf[off..end].copy_from_slice(&(val as u32).to_le_bytes());
                }
            }
            other => {
                return Err(error_fmt(format_args!(
                    "unsupported `reloc.DATA` relocation type {:?} in `{}`",
                    other, maps.module_name
                )));
            }
        }
    }
    Ok(())
}

/// Applies deferred `FunctionOffsetI32`/`FunctionOffsetI64` patches onto an assembled Code section.
pub fn apply_deferred_func_offsets(
    code_sec: &mut [u8],
    patches: &[(usize, DeferredFuncOffsetPatch)],
    func_code_offsets: &DenseMap,
    module_name: &str,
) -> Result<(), CliError> {
    for &(sec_base, patch) in patches {
        let target_off = lookup(
            func_code_offsets,
            patch.target_input_func,
            "FunctionOffset",
            module_name,
        )?;
        let val = checked_func_offset(target_off, patch.addend, patch.is_64, module_name)?;
        let width = if patch.is_64 { 8usize } else { 4usize };
        let pos = sec_base.checked_add(patch.offset).ok_or_else(|| {
            error_fmt(format_args!(
                "deferred FunctionOffset offset {sec_base} + {} overflows usize in `{module_name}`",
                patch.offset
            ))
        })?;
        let end = pos.checked_add(width).filter(|&e| e <= code_sec.len()).ok_or_else(|| {
            error_fmt(format_args!(
                "deferred FunctionOffset range at offset {pos} (width {width}) out of bounds for code section length {} in `{module_name}`",
                code_sec.len()
            ))
        })?;
        if patch.is_64 {
            code_sec[pos..end].copy_from_slice(&val.to_le_bytes());
        } else {
            code_sec[pos..end].copy_from_slice(&(val as u32).to_le_bytes());
        }
    }
    Ok(())
}

fn checked_func_offset(
    base_off: u32,
    addend: i64,
    is_64: bool,
    module_name: &str,
) -> Result<u64, CliError> {
    let kind = if is_64 { "FunctionOffsetI64" } else { "FunctionOffsetI32" };
    let sum = i64::from(base_off).checked_add(addend).ok_or_else(|| {
        error_fmt(format_args!(
            "{kind} offset {base_off} + addend {addend} overflows i64 in `{module_name}`"
        ))
    })?;
    if is_64 {
        u64::try_from(sum).map_err(|_| {
            error_fmt(format_args!("{kind} offset {sum} out of u64 range in `{module_name}`"))
        })
    } else {
        u32::try_from(sum).map(u64::from).map_err(|_| {
            error_fmt(format_args!("{kind} offset {sum} out of u32 range in `{module_name}`"))
        })
    }
}

fn resolve_func_sym(module: &ParsedModule, sym_idx: u32) -> Result<u32, CliError> {
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Func { index, .. }) => Ok(*index),
        _ => Err(error_fmt(format_args!(
            "relocation symbol index {sym_idx} is not a function symbol in `linking`"
        ))),
    }
}

fn resolve_global_sym(module: &ParsedModule, sym_idx: u32) -> Result<u32, CliError> {
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Global { index, .. }) => Ok(*index),
        _ => Err(error_fmt(format_args!(
            "relocation symbol index {sym_idx} is not a global symbol in `linking`"
        ))),
    }
}

fn resolve_table_slot(
    module: &ParsedModule,
    sym_idx: u32,
    maps: &PatchMaps<'_>,
) -> Result<u32, CliError> {
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Func { flags, index, .. }) => {
            if flags.contains(SymbolFlags::UNDEFINED) && flags.contains(SymbolFlags::BINDING_WEAK) {
                return Ok(0);
            }
            lookup(maps.table_slots, *index, "TableIndex", maps.module_name)
        }
        _ => Err(error_fmt(format_args!(
            "relocation symbol index {sym_idx} is not a function symbol in `linking`"
        ))),
    }
}

fn resolve_memory_addr(
    module: &ParsedModule,
    entry: RelocationEntry,
) -> Result<Option<i64>, CliError> {
    match module.linking.symbols.get(entry.index as usize) {
        Some(LinkingSymbol::Data { symbol: None, .. }) => Ok(None),
        Some(LinkingSymbol::Data { symbol: Some(DefinedDataSymbol { index, offset, .. }), .. }) => {
            let Some(seg) = module.data_segments.get(*index as usize) else {
                return Ok(None);
            };
            let base = match seg.kind {
                ParsedDataKind::Active { offset_const: Some(b), .. } => i64::from(b),
                _ => {
                    return Err(error_fmt(format_args!(
                        "MemoryAddr relocation targets non-constant or passive data segment {index}"
                    )));
                }
            };
            let addr = base
                .checked_add(i64::from(*offset))
                .and_then(|v| v.checked_add(entry.addend))
                .ok_or_else(|| {
                    error_fmt(format_args!(
                        "MemoryAddr relocation address {base} + {offset} + {} overflows i64",
                        entry.addend
                    ))
                })?;
            Ok(Some(addr))
        }
        _ => Err(error_fmt(format_args!(
            "MemoryAddr relocation symbol index {} is not a data symbol",
            entry.index
        ))),
    }
}

fn lookup(
    map: &DenseMap,
    old_idx: u32,
    kind: &str,
    module_name: &str,
) -> Result<u32, CliError> {
    map.get(old_idx).ok_or_else(|| {
        error_fmt(format_args!(
            "missing remapped {kind} index {old_idx} while patching `{module_name}`"
        ))
    })
}

/// Encodes `value` as a fixed-width 5-byte padded unsigned LEB128 (`u32`).
pub fn encode_uleb128_u32_padded5(mut value: u32) -> [u8; 5] {
    let mut out = [0u8; 5];
    for slot in &mut out[..4] {
        *slot = ((value & 0x7F) as u8) | 0x80;
        value >>= 7;
    }
    out[4] = (value & 0x0F) as u8;
    out
}

/// Encodes `value` as a fixed-width 5-byte padded signed LEB128 (`i32`).
pub fn encode_sleb128_i32_padded5(mut value: i32) -> [u8; 5] {
    let mut out = [0u8; 5];
    for slot in &mut out[..4] {
        *slot = ((value & 0x7F) as u8) | 0x80;
        value >>= 7;
    }
    out[4] = (value & 0x7F) as u8;
    out
}

/// Encodes `value` as a fixed-width 10-byte padded unsigned LEB128 (`u64`).
pub fn encode_uleb128_u64_padded10(mut value: u64) -> [u8; 10] {
    let mut out = [0u8; 10];
    for slot in &mut out[..9] {
        *slot = ((value & 0x7F) as u8) | 0x80;
        value >>= 7;
    }
    out[9] = (value & 0x01) as u8;
    out
}

/// Encodes `value` as a fixed-width 10-byte padded signed LEB128 (`i64`).
pub fn encode_sleb128_i64_padded10(mut value: i64) -> [u8; 10] {
    let mut out = [0u8; 10];
    for slot in &mut out[..9] {
        *slot = ((value & 0x7F) as u8) | 0x80;
        value >>= 7;
    }
    out[9] = (value & 0x7F) as u8;
    out
}

pub(crate) fn write_section(id: u8, payload: &[u8], out: &mut Vec<u8>) {
    out.push(id);
    write_uleb128_u32(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

/// Returns the canonical minimal unsigned LEB128 byte length of `value`.
pub(super) fn uleb128_len(value: u32) -> usize { (u32::BITS - (value | 1).leading_zeros()).div_ceil(7) as usize }

/// Returns the canonical minimal signed LEB128 byte length of `value`.
pub(super) fn sleb128_len(value: i64) -> usize {
    let m = if value < 0 { !value } else { value }; (i64::BITS - m.leading_zeros() + 1).div_ceil(7) as usize
}

/// Streams a section into `out` with a minimal ULEB128 length header; truncates `out` on error.
pub(super) fn write_streamed_section(
    id: u8, predicted_len: u32, out: &mut Vec<u8>,
    emit_payload: impl FnOnce(&mut Vec<u8>, usize) -> Result<(), CliError>,
) -> Result<(), CliError> {
    let (hdr_pos, pred_uleb) = (out.len(), uleb128_len(predicted_len));
    let payload_start = hdr_pos + 1 + pred_uleb;
    out.resize(payload_start, 0);
    if let Err(err) = emit_payload(out, payload_start) { out.truncate(hdr_pos); return Err(err); }
    let payload_len = out.len() - payload_start;
    let Ok(mut v) = u32::try_from(payload_len) else { out.truncate(hdr_pos); return Err(CliError::new("encoded wasm section exceeds u32::MAX bytes")); };
    let actual_uleb = uleb128_len(v);
    if actual_uleb != pred_uleb {
        let new_start = hdr_pos + 1 + actual_uleb;
        if actual_uleb > pred_uleb { out.resize(new_start + payload_len, 0); }
        out.copy_within(payload_start..payload_start + payload_len, new_start);
        out.truncate(new_start + payload_len);
    }
    out[hdr_pos] = id;
    for slot in &mut out[hdr_pos + 1..hdr_pos + 1 + actual_uleb] { *slot = if v >= 0x80 { ((v & 0x7F) as u8) | 0x80 } else { v as u8 }; v >>= 7; }
    debug_assert_eq!(v, 0);
    Ok(())
}

pub(crate) fn write_custom_section(name: &str, data: &[u8], out: &mut Vec<u8>) {
    let mut payload = Vec::with_capacity(5 + name.len() + data.len());
    write_str(name, &mut payload);
    payload.extend_from_slice(data);
    write_section(0, &payload, out);
}

pub(crate) fn write_str(s: &str, out: &mut Vec<u8>) {
    write_uleb128_u32(s.len() as u32, out);
    out.extend_from_slice(s.as_bytes());
}

pub(crate) fn write_uleb128_u32(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

pub(crate) fn write_uleb128_u64(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

pub(crate) fn write_sleb128_i64(mut value: i64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        let done = (value == 0 && (byte & 0x40) == 0) || (value == -1 && (byte & 0x40) != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

pub(crate) fn read_uleb128_u32(bytes: &[u8], mut pos: usize) -> Result<(u32, usize), CliError> {
    let mut result = 0u32;
    let mut shift = 0u32;
    loop {
        let &byte = bytes
            .get(pos)
            .ok_or_else(|| CliError::new("unexpected EOF reading LEB128"))?;
        pos += 1;
        if shift >= 35 || (shift == 28 && (byte & 0xF0) != 0) {
            return Err(CliError::new("LEB128 u32 overflow"));
        }
        result |= ((byte & 0x7F) as u32) << shift;
        if (byte & 0x80) == 0 {
            return Ok((result, pos));
        }
        shift += 7;
    }
}

pub(crate) fn encode_func_type(ty: &FuncType, out: &mut Vec<u8>) -> Result<(), CliError> {
    out.push(0x60);
    write_uleb128_u32(ty.params().len() as u32, out);
    for &p in ty.params() {
        encode_val_type(p, out)?;
    }
    write_uleb128_u32(ty.results().len() as u32, out);
    for &r in ty.results() {
        encode_val_type(r, out)?;
    }
    Ok(())
}

fn encode_val_type(vt: ValType, out: &mut Vec<u8>) -> Result<(), CliError> {
    match vt {
        ValType::I32 => out.push(0x7F),
        ValType::I64 => out.push(0x7E),
        ValType::F32 => out.push(0x7D),
        ValType::F64 => out.push(0x7C),
        ValType::V128 => out.push(0x7B),
        ValType::Ref(rt) => encode_ref_type(rt, out)?,
    }
    Ok(())
}

fn encode_ref_type(rt: RefType, out: &mut Vec<u8>) -> Result<(), CliError> {
    match (rt.is_nullable(), rt.heap_type()) {
        (true, HeapType::Abstract { shared: false, ty: AbstractHeapType::Func }) => out.push(0x70),
        (true, HeapType::Abstract { shared: false, ty: AbstractHeapType::Extern }) => {
            out.push(0x6F)
        }
        _ => {
            return Err(error_fmt(format_args!(
                "unsupported WebAssembly reference type `{rt}` in split module"
            )));
        }
    }
    Ok(())
}

pub(crate) fn encode_table_type(tab: &TableType, out: &mut Vec<u8>) -> Result<(), CliError> {
    encode_ref_type(tab.element_type, out)?;
    let mut flags = 0u8;
    if tab.maximum.is_some() { flags |= 0x01; }
    if tab.shared { flags |= 0x02; }
    if tab.table64 { flags |= 0x04; }
    out.push(flags);
    if tab.table64 {
        write_uleb128_u64(tab.initial, out);
        if let Some(max) = tab.maximum { write_uleb128_u64(max, out); }
    } else {
        write_uleb128_u32(tab.initial as u32, out);
        if let Some(max) = tab.maximum { write_uleb128_u32(max as u32, out); }
    }
    Ok(())
}

pub(crate) fn encode_memory_type(mem: &MemoryType, out: &mut Vec<u8>) {
    let mut flags = 0u8;
    if mem.maximum.is_some() { flags |= 0x01; }
    if mem.shared { flags |= 0x02; }
    if mem.memory64 { flags |= 0x04; }
    if mem.page_size_log2.is_some() { flags |= 0x08; }
    out.push(flags);
    if mem.memory64 {
        write_uleb128_u64(mem.initial, out);
        if let Some(max) = mem.maximum { write_uleb128_u64(max, out); }
    } else {
        write_uleb128_u32(mem.initial as u32, out);
        if let Some(max) = mem.maximum { write_uleb128_u32(max as u32, out); }
    }
    if let Some(p) = mem.page_size_log2 {
        write_uleb128_u32(p, out);
    }
}

pub(crate) fn encode_global_type(g: &GlobalType, out: &mut Vec<u8>) -> Result<(), CliError> {
    encode_val_type(g.content_type, out)?;
    let mut flags = 0u8;
    if g.mutable { flags |= 0x01; }
    if g.shared { flags |= 0x02; }
    out.push(flags);
    Ok(())
}