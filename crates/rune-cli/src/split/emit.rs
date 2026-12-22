//! Pure-Rust WebAssembly binary section emitter, relocation-preserving body rewriter,
//! `rune_build_id` stamper, and `wasmparser::Validator` verifier.

use std::ops::Range;

use rune_core::fx::FxHashMap;
use wasmparser::{BinaryReader, BlockType, FuncType, Operator, OperatorsReader, RelocationType, Validator};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::BUILD_ID_SECTION;
use crate::split::data::{
    coalesce_data_segments, collect_indexed_data_segments, data_section_payload_len,
    write_data_section, write_element_section,
};
use crate::split::dense::{DenseBitSet, DenseMap, check_dense_index, checked_dense_value};
use crate::split::graph::Owner;
use crate::split::patch::{
    BodyEmitScratch, DeferredFuncOffsetPatch, PatchMaps, apply_deferred_func_offsets,
    encode_func_type, encode_global_type, encode_memory_type, encode_table_type,
    find_func_index_reloc_symbol, has_overlapping_range, patch_code_relocs_into, read_uleb128_u32,
    remap_deferred_in_op, uleb128_len, write_custom_section, write_section, write_sleb128_i64,
    write_str, write_streamed_section, write_uleb128_u32,
};
use crate::split::plan::{ModulePlan, PlannedElemTarget, PlannedExportTarget};
use crate::split::reloc::{LinkingSymbol, ParsedModule};

const WASM_HEADER: [u8; 8] = [0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

/// Index remapping tables for emitting one split output module.
struct IndexMaps<'a> {
    // Only queried for deduplication; `types` preserves deterministic insertion order.
    type_by_sig: FxHashMap<&'a FuncType, u32>,
    types: Vec<&'a FuncType>,
    type_map: DenseMap,
    func_map: DenseMap,
    global_map: DenseMap,
    data_map: DenseMap,
}

impl<'a> IndexMaps<'a> {
    fn new(module: &ParsedModule) -> Self {
        let total_globals = module.num_imported_globals as usize + module.defined_globals.len();
        Self {
            type_by_sig: FxHashMap::default(),
            types: Vec::new(),
            type_map: DenseMap::with_capacity(module.types.len()),
            func_map: DenseMap::with_capacity(module.total_funcs() as usize),
            global_map: DenseMap::with_capacity(total_globals),
            data_map: DenseMap::with_capacity(module.data_segments.len()),
        }
    }

    fn intern_type(&mut self, module: &'a ParsedModule, input_ty_idx: u32) -> Result<u32, CliError> {
        if let Some(out_idx) = self.type_map.get(input_ty_idx) {
            return Ok(out_idx);
        }
        let ty = module.types.get(input_ty_idx as usize).ok_or_else(|| {
            error_fmt(format_args!(
                "type index {input_ty_idx} out of range (module has {} types)",
                module.types.len()
            ))
        })?;
        let out_idx = if let Some(&existing) = self.type_by_sig.get(ty) {
            existing
        } else {
            let idx = checked_dense_value(self.types.len(), "type index")?;
            self.type_by_sig.insert(ty, idx);
            self.types.push(ty);
            idx
        };
        self.type_map.insert(input_ty_idx, out_idx);
        Ok(out_idx)
    }
}

/// Emits a valid, content-determined WebAssembly binary for one [`ModulePlan`] and validates it.
pub fn emit_module(module: &ParsedModule, plan: &ModulePlan) -> Result<Vec<u8>, CliError> {
    emit_module_with_names(module, plan, false)
}

/// Emits one [`ModulePlan`], optionally including a remapped `name` custom section (subsection `1`).
pub fn emit_module_with_names(module: &ParsedModule, plan: &ModulePlan, include_names: bool) -> Result<Vec<u8>, CliError> {
    let total_funcs = module.total_funcs() as usize;
    let total_globals = module.num_imported_globals as usize + module.defined_globals.len();
    let mut maps = IndexMaps::new(module);

    let mut next_func_idx = 0u32;
    let mut import_func_types = Vec::with_capacity(plan.imported_funcs.len());
    for imp in &plan.imported_funcs {
        let out_ty = maps.intern_type(module, imp.input_type_idx)?;
        check_dense_index(imp.input_func_idx, total_funcs, "imported function")?;
        let out_fn = checked_dense_value(next_func_idx as usize, "function index")?;
        maps.func_map.insert(imp.input_func_idx, out_fn);
        import_func_types.push(out_ty);
        next_func_idx += 1;
    }

    let mut def_func_types = Vec::with_capacity(
        plan.defined_funcs.len() + plan.trampolines.len() + plan.export_wrappers.len(),
    );
    for &f in &plan.defined_funcs {
        let in_ty = module.func_type_index(f)?;
        let out_ty = maps.intern_type(module, in_ty)?;
        let out_fn = checked_dense_value(next_func_idx as usize, "function index")?;
        maps.func_map.insert(f, out_fn);
        def_func_types.push(out_ty);
        next_func_idx += 1;
    }
    let mut trampoline_types = Vec::with_capacity(plan.trampolines.len());
    for &(split_f, _slot) in &plan.trampolines {
        let in_ty = module.func_type_index(split_f)?;
        let out_ty = maps.intern_type(module, in_ty)?;
        let out_fn = checked_dense_value(next_func_idx as usize, "function index")?;
        maps.func_map.insert(split_f, out_fn);
        def_func_types.push(out_ty);
        trampoline_types.push(out_ty);
        next_func_idx += 1;
    }
    for &(dup, canon) in &module.icf_redirects {
        if let Some(out_fn) = maps.func_map.get(canon) { maps.func_map.insert(dup, out_fn); }
    }
    let mut wrapper_func_indices = Vec::with_capacity(plan.export_wrappers.len());
    let mut wrapper_types = Vec::with_capacity(plan.export_wrappers.len());
    for wrapper in &plan.export_wrappers {
        let in_ty = module.func_type_index(wrapper.target_input_func)?;
        let out_ty = maps.intern_type(module, in_ty)?;
        let out_fn = checked_dense_value(next_func_idx as usize, "function index")?;
        def_func_types.push(out_ty);
        wrapper_types.push(out_ty);
        wrapper_func_indices.push(out_fn);
        next_func_idx += 1;
    }

    let mut next_global_idx = 0u32;
    for imp in &plan.imported_globals {
        check_dense_index(imp.input_global_idx, total_globals, "imported global")?;
        let out_g = checked_dense_value(next_global_idx as usize, "global index")?;
        maps.global_map.insert(imp.input_global_idx, out_g);
        next_global_idx += 1;
    }
    for &g in &plan.defined_globals {
        check_dense_index(g, total_globals, "defined global")?;
        let out_g = checked_dense_value(next_global_idx as usize, "global index")?;
        maps.global_map.insert(g, out_g);
        next_global_idx += 1;
    }

    let indexed_data = collect_indexed_data_segments(module, &plan.defined_funcs)?;
    let data_groups = coalesce_data_segments(module, plan, &indexed_data);
    for (out_idx, group) in data_groups.iter().enumerate() {
        let out_data = checked_dense_value(out_idx, "data segment index")?;
        for &in_data_idx in data_groups.members(group) {
            check_dense_index(in_data_idx, module.data_segments.len(), "data segment")?;
            maps.data_map.insert(in_data_idx, out_data);
        }
    }

    let (mut needs_data_count, mut code_payload_est) = (false, 0usize);
    for &f in &plan.defined_funcs {
        if let Some(off) = module.defined_func_offset(f) {
            let body = &module.bodies[off];
            needs_data_count |= body.uses_bulk_data;
            let raw_len = body.body_range.len();
            code_payload_est = code_payload_est.saturating_add(uleb128_len(raw_len as u32)).saturating_add(raw_len);
            for &ty_idx in module.edges.used_types(&body.used_types) {
                maps.intern_type(module, ty_idx)?;
            }
            for reloc in &body.relocs {
                if matches!(reloc.entry.ty, RelocationType::TypeIndexLeb) {
                    maps.intern_type(module, reloc.entry.index)?;
                }
            }
        }
    }

    let patch_maps = PatchMaps {
        module_name: &plan.name,
        type_map: &maps.type_map,
        func_map: &maps.func_map,
        global_map: &maps.global_map,
        table_slots: &plan.all_table_slots,
    };

    let code_pred_u32 = if def_func_types.is_empty() { 0 } else {
        let tr_est = trampoline_types.iter().chain(&wrapper_types)
            .map(|&t| 14usize.saturating_add(maps.types[t as usize].params().len().saturating_mul(2)))
            .fold(uleb128_len(def_func_types.len() as u32), usize::saturating_add);
        code_payload_est = code_payload_est.saturating_add(tr_est);
        u32::try_from(code_payload_est).unwrap_or(u32::MAX)
    };
    let data_payload_len = data_section_payload_len(module, &data_groups);
    let sec_len = |n: usize| if n == 0 { 0 } else { 1usize.saturating_add(uleb128_len(u32::try_from(n).unwrap_or(u32::MAX))).saturating_add(n) };
    let custom_est = module.preserved_customs.iter()
        .filter(|c| c.name == "target_features" || plan.owner == Owner::Main)
        .fold(0usize, |acc, c| acc.saturating_add(11).saturating_add(c.name.len()).saturating_add(c.data.len()));
    let total_imports = plan.imported_funcs.len() + plan.imported_globals.len()
        + usize::from(plan.import_memory.is_some()) + usize::from(plan.import_table.is_some());
    let meta_est = (WASM_HEADER.len() + 1024)
        .saturating_add(maps.types.len().saturating_mul(16).saturating_add(total_imports.saturating_mul(48)))
        .saturating_add(def_func_types.len().saturating_mul(uleb128_len(maps.types.len() as u32)))
        .saturating_add(plan.defined_globals.len().saturating_mul(12).saturating_add(plan.exports.len().saturating_mul(32)))
        .saturating_add(plan.active_elements.len().saturating_add(plan.null_elements.len()).saturating_mul(4));
    let mut out = Vec::with_capacity(meta_est.saturating_add(sec_len(code_payload_est)).saturating_add(sec_len(data_payload_len)).saturating_add(custom_est));
    out.extend_from_slice(&WASM_HEADER);
    let mut sec = Vec::new();

    // Section 1: Type
    if !maps.types.is_empty() {
        write_uleb128_u32(maps.types.len() as u32, &mut sec);
        for &ty in &maps.types {
            encode_func_type(ty, &mut sec)?;
        }
        write_section(1, &sec, &mut out);
    }

    // Section 2: Import
    if total_imports > 0 {
        sec.clear();
        write_uleb128_u32(total_imports as u32, &mut sec);
        for (imp, &out_ty) in plan.imported_funcs.iter().zip(&import_func_types) {
            write_str(&imp.module, &mut sec);
            write_str(&imp.name, &mut sec);
            sec.push(0x00);
            write_uleb128_u32(out_ty, &mut sec);
        }
        if let Some((m, n, tab)) = &plan.import_table {
            write_str(m, &mut sec);
            write_str(n, &mut sec);
            sec.push(0x01);
            encode_table_type(tab, &mut sec)?;
        }
        if let Some((m, n, mem)) = &plan.import_memory {
            write_str(m, &mut sec);
            write_str(n, &mut sec);
            sec.push(0x02);
            encode_memory_type(mem, &mut sec);
        }
        for imp in &plan.imported_globals {
            write_str(&imp.module, &mut sec);
            write_str(&imp.name, &mut sec);
            sec.push(0x03);
            encode_global_type(&imp.ty, &mut sec)?;
        }
        write_section(2, &sec, &mut out);
    }

    // Section 3: Function
    if !def_func_types.is_empty() {
        sec.clear();
        write_uleb128_u32(def_func_types.len() as u32, &mut sec);
        for &ty_idx in &def_func_types {
            write_uleb128_u32(ty_idx, &mut sec);
        }
        write_section(3, &sec, &mut out);
    }

    // Section 4: Table
    if let Some(tab) = &plan.define_table {
        sec.clear();
        write_uleb128_u32(1, &mut sec);
        if let Some(init) = &tab.init_expr {
            sec.push(0x40);
            sec.push(0x00);
            encode_table_type(&tab.ty, &mut sec)?;
            sec.extend_from_slice(init);
        } else {
            encode_table_type(&tab.ty, &mut sec)?;
        }
        write_section(4, &sec, &mut out);
    }

    // Section 5: Memory
    if let Some(mem) = &plan.define_memory {
        sec.clear();
        write_uleb128_u32(1, &mut sec);
        encode_memory_type(mem, &mut sec);
        write_section(5, &sec, &mut out);
    }

    // Section 6: Global
    if !plan.defined_globals.is_empty() {
        sec.clear();
        write_uleb128_u32(plan.defined_globals.len() as u32, &mut sec);
        for &g_idx in &plan.defined_globals {
            let def_idx = (g_idx - module.num_imported_globals) as usize;
            let g = &module.defined_globals[def_idx];
            encode_global_type(&g.ty, &mut sec)?;
            rewrite_unrelocated_ops(&module.raw, g.init_expr_range.clone(), &maps, &mut sec)?;
        }
        write_section(6, &sec, &mut out);
    }

    // Section 7: Export
    if !plan.exports.is_empty() {
        sec.clear();
        write_uleb128_u32(plan.exports.len() as u32, &mut sec);
        for exp in &plan.exports {
            write_str(&exp.name, &mut sec);
            match exp.target {
                PlannedExportTarget::Func(f) => {
                    let mapped = lookup_index(&maps.func_map, f, "exported function", &plan.name)?;
                    sec.push(0x00);
                    write_uleb128_u32(mapped, &mut sec);
                }
                PlannedExportTarget::Wrapper(w_idx) => {
                    sec.push(0x00);
                    write_uleb128_u32(wrapper_func_indices[w_idx], &mut sec);
                }
                PlannedExportTarget::Table(t) => {
                    sec.push(0x01);
                    write_uleb128_u32(t, &mut sec);
                }
                PlannedExportTarget::Memory(m) => {
                    sec.push(0x02);
                    write_uleb128_u32(m, &mut sec);
                }
                PlannedExportTarget::Global(g) => {
                    let mapped = lookup_index(&maps.global_map, g, "exported global", &plan.name)?;
                    sec.push(0x03);
                    write_uleb128_u32(mapped, &mut sec);
                }
                PlannedExportTarget::Tag(t) => {
                    sec.push(0x04);
                    write_uleb128_u32(t, &mut sec);
                }
            }
        }
        write_section(7, &sec, &mut out);
    }

    // Section 8: Start
    if let Some(start) = plan.start_func {
        let mapped = lookup_index(&maps.func_map, start, "start function", &plan.name)?;
        sec.clear();
        write_uleb128_u32(mapped, &mut sec);
        write_section(8, &sec, &mut out);
    }

    // Section 9: Element (active Table(0) runs + declarative segment for surviving `ref.func`)
    let mut active_out = DenseBitSet::with_capacity_bits(next_func_idx as usize);
    let mut mapped_active = Vec::with_capacity(plan.active_elements.len());
    for &(slot, target) in &plan.active_elements {
        let mapped = match target {
            PlannedElemTarget::Func(f) => {
                lookup_index(&maps.func_map, f, "element function", &plan.name)?
            }
            PlannedElemTarget::Wrapper(w_idx) => wrapper_func_indices[w_idx],
        };
        active_out.insert(mapped);
        mapped_active.push((slot, mapped));
    }
    let declared = collect_declared_ref_funcs(module, plan, &maps.func_map, &active_out)?;
    write_element_section(&mapped_active, &declared, &plan.null_elements, &mut sec, &mut out);

    // Section 12: DataCount
    if needs_data_count {
        sec.clear();
        write_uleb128_u32(data_groups.len() as u32, &mut sec);
        write_section(12, &sec, &mut out);
    }

    drop(sec);
    // Section 10: Code (streamed directly into `out`; `reloc.CODE` width-preserving + un-relocated)
    let mut func_code_offsets = DenseMap::with_capacity(module.total_funcs() as usize);
    if !def_func_types.is_empty() {
        write_streamed_section(10, code_pred_u32, &mut out, |code, payload_start| {
            write_uleb128_u32(def_func_types.len() as u32, code);
            let mut deferred_code_patches: Vec<(usize, DeferredFuncOffsetPatch)> = Vec::new();
            let mut scratch = BodyEmitScratch::default();
            for &f in &plan.defined_funcs {
                let off = module.defined_func_offset(f).ok_or_else(|| {
                    error_fmt(format_args!("missing body for defined function {f}"))
                })?;
                let body = &module.bodies[off];
                let raw_body = &module.raw[body.body_range.clone()];
                // `emit_remapped_or_raw_op` only rewrites calls/ref.func, call_indirect/block func
                // types, global.get/set, and memory.init/data.drop; skip decoding when none exist.
                let identity = body.direct_funcs.is_empty()
                    && body.used_types.is_empty()
                    && body.used_globals.is_empty()
                    && !body.uses_bulk_data;
                let (body_bytes, has_deferred) = if body.relocs.is_empty() && identity {
                    (raw_body, false)
                } else {
                    patch_code_relocs_into(module, raw_body, &body.relocs, &patch_maps, &mut scratch)?;
                    if identity && scratch.deferred.is_empty() {
                        (scratch.patched_body.as_slice(), false)
                    } else {
                        scratch.final_body.clear();
                        scratch.final_body.reserve(scratch.patched_body.len());
                        let locals_len = body.ops_start - body.body_range.start;
                        scratch.final_body.extend_from_slice(&scratch.patched_body[..locals_len]);
                        rewrite_body_ops(
                            &module.raw,
                            body.body_range.start,
                            body.ops_start..body.body_range.end,
                            &maps,
                            &mut scratch,
                        )?;
                        (scratch.final_body.as_slice(), true)
                    }
                };
                write_uleb128_u32(body_bytes.len() as u32, code);
                let body_sec_base = code.len() - payload_start;
                func_code_offsets.insert(f, checked_dense_value(body_sec_base, "function code offset")?);
                if has_deferred {
                    for &d in &scratch.remapped_deferred {
                        deferred_code_patches.push((body_sec_base, d));
                    }
                }
                code.extend_from_slice(body_bytes);
            }
            for (&(split_f, slot), &out_ty) in plan.trampolines.iter().zip(&trampoline_types) {
                let func_ty = maps.types[out_ty as usize];
                emit_trampoline_body(func_ty.params().len() as u32, slot, out_ty, &mut scratch.final_body);
                write_uleb128_u32(scratch.final_body.len() as u32, code);
                func_code_offsets.insert(split_f, checked_dense_value(code.len() - payload_start, "trampoline code offset")?);
                code.extend_from_slice(&scratch.final_body);
            }
            for (wrapper, &out_ty) in plan.export_wrappers.iter().zip(&wrapper_types) {
                let target = lookup_index(&maps.func_map, wrapper.target_input_func, "wrapper target", &plan.name)?;
                let params = maps.types[out_ty as usize].params().len() as u32;
                emit_forwarding_wrapper_body(params, target, &mut scratch.final_body);
                write_uleb128_u32(scratch.final_body.len() as u32, code);
                code.extend_from_slice(&scratch.final_body);
            }
            apply_deferred_func_offsets(&mut code[payload_start..], &deferred_code_patches, &func_code_offsets, &plan.name)
        })?;
    }

    // Section 11: Data (with exact `reloc.DATA` patching + contiguous active-segment coalescing)
    write_data_section(module, &data_groups, &patch_maps, &func_code_offsets, &mut out)?;

    for custom in &module.preserved_customs {
        if custom.name == "target_features" || plan.owner == Owner::Main {
            write_custom_section(&custom.name, &custom.data, &mut out);
        }
    }
    if include_names {
        crate::split::names::emit_name_section(
            module, plan, &maps.func_map, &wrapper_func_indices, &maps.global_map, &mut out,
        );
    }

    validate_wasm(&out, &plan.name)?;
    Ok(out)
}

/// Validates WebAssembly bytes with `wasmparser::Validator`.
pub fn validate_wasm(bytes: &[u8], label: &str) -> Result<(), CliError> {
    Validator::new()
        .validate_all(bytes)
        .map_err(|err| error_fmt(format_args!("emitted wasm `{label}` failed validation: {err}")))?;
    Ok(())
}

/// Removes any existing `rune_build_id` custom section, returning canonical module bytes.
pub fn strip_build_id_section(bytes: &[u8]) -> Result<Vec<u8>, CliError> {
    if bytes.len() < 8 || bytes[..8] != WASM_HEADER { return Err(CliError::new("invalid wasm header while stripping build id")); }
    let mut out = bytes.to_vec();
    strip_build_id_section_in_place(&mut out)?;
    Ok(out)
}

/// Removes any existing `rune_build_id` custom section in place; untouched on error.
pub(super) fn strip_build_id_section_in_place(bytes: &mut Vec<u8>) -> Result<(), CliError> {
    if bytes.len() < 8 || bytes[..8] != WASM_HEADER { return Err(CliError::new("invalid wasm header while stripping build id")); }
    let (mut first, mut extra, mut pos) = (None, Vec::new(), 8usize);
    while pos < bytes.len() {
        let (sec_start, sec_id) = (pos, bytes[pos]);
        let (sec_len, next_pos) = read_uleb128_u32(bytes, pos + 1)?;
        let payload_end = next_pos.checked_add(sec_len as usize).filter(|&end| end <= bytes.len())
            .ok_or_else(|| CliError::new("truncated wasm section while stripping build id"))?;
        if sec_id == 0 {
            let (name_len, name_start) = read_uleb128_u32(bytes, next_pos)?;
            let name_end = name_start.checked_add(name_len as usize).filter(|&end| end <= payload_end)
                .ok_or_else(|| CliError::new("truncated custom section name"))?;
            if &bytes[name_start..name_end] == BUILD_ID_SECTION.as_bytes() {
                if first.is_none() { first = Some((sec_start, payload_end)); } else { extra.push((sec_start, payload_end)); }
            }
        }
        pos = payload_end;
    }
    let Some((mut write, mut read)) = first else { return Ok(()); };
    for (start, end) in extra {
        if read < start { bytes.copy_within(read..start, write); write += start - read; }
        read = end;
    }
    if read < bytes.len() { bytes.copy_within(read.., write); write += bytes.len() - read; }
    bytes.truncate(write);
    Ok(())
}

/// Stamps (or replaces) the `rune_build_id` custom section into `main.wasm` and validates it.
pub fn stamp_build_id(bytes: &[u8], build_id: &str, label: &str) -> Result<Vec<u8>, CliError> {
    let mut out = strip_build_id_section(bytes)?;
    write_custom_section(BUILD_ID_SECTION, build_id.as_bytes(), &mut out);
    validate_wasm(&out, label)?;
    Ok(out)
}

/// Appends `rune_build_id` in place to an already-validated module with no build-ID section.
///
/// Produces bytes identical to [`stamp_build_id`] without copying `canon` or re-validating;
/// callers must guarantee `canon` passed [`validate_wasm`] and has no `rune_build_id` section.
pub(super) fn append_build_id_validated_in_place(canon: &mut Vec<u8>, build_id: &str) {
    let payload_len =
        uleb128_len(BUILD_ID_SECTION.len() as u32) + BUILD_ID_SECTION.len() + build_id.len();
    canon.reserve_exact(1 + uleb128_len(payload_len as u32) + payload_len);
    write_custom_section(BUILD_ID_SECTION, build_id.as_bytes(), canon);
}

/// Reads the `rune_build_id` custom section from a WebAssembly binary, if present.
pub fn read_build_id(bytes: &[u8]) -> Result<Option<String>, CliError> {
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        let payload = payload
            .map_err(|err| error_fmt(format_args!("failed to parse wasm for build id: {err}")))?;
        if let wasmparser::Payload::CustomSection(c) = payload {
            if c.name() == BUILD_ID_SECTION {
                let s = std::str::from_utf8(c.data()).map_err(|err| {
                    error_fmt(format_args!("invalid UTF-8 in `{BUILD_ID_SECTION}`: {err}"))
                })?;
                return Ok(Some(s.to_string()));
            }
        }
    }
    Ok(None)
}

fn emit_forwarding_wrapper_body(param_count: u32, target_func_idx: u32, buf: &mut Vec<u8>) {
    buf.clear();
    buf.push(0x00);
    for p in 0..param_count {
        buf.push(0x20);
        write_uleb128_u32(p, buf);
    }
    buf.push(0x10);
    write_uleb128_u32(target_func_idx, buf);
    buf.push(0x0B);
}

fn emit_trampoline_body(param_count: u32, table_slot: u32, type_idx: u32, buf: &mut Vec<u8>) {
    buf.clear();
    buf.push(0x00);
    for p in 0..param_count {
        buf.push(0x20);
        write_uleb128_u32(p, buf);
    }
    buf.push(0x41);
    write_sleb128_i64(table_slot as i64, buf);
    buf.push(0x11);
    write_uleb128_u32(type_idx, buf);
    write_uleb128_u32(0, buf);
    buf.push(0x0B);
}

fn rewrite_body_ops(
    raw: &[u8],
    body_start_in_file: usize,
    ops_range: Range<usize>,
    maps: &IndexMaps<'_>,
    scratch: &mut BodyEmitScratch,
) -> Result<(), CliError> {
    let patched_body = scratch.patched_body.as_slice();
    let patched_ranges = scratch.patched_ranges.as_slice();
    let deferred = scratch.deferred.as_slice();
    let out = &mut scratch.final_body;
    let remapped_deferred = &mut scratch.remapped_deferred;

    let locals_len = ops_range.start - body_start_in_file;
    for d in deferred {
        if d.offset < locals_len {
            return Err(error_fmt(format_args!(
                "deferred FunctionOffset relocation at body offset {} falls inside locals header (length {locals_len})",
                d.offset
            )));
        }
    }
    let deferred_sorted = deferred.is_sorted_by_key(|d| d.offset);
    remapped_deferred.clear();
    remapped_deferred.reserve(deferred.len());

    let reader = BinaryReader::new(&raw[ops_range.clone()], ops_range.start);
    let mut ops = OperatorsReader::new(reader).into_iter_with_offsets().peekable();
    let (mut def_cur, mut range_cur) = (0usize, 0usize);

    while let Some(item) = ops.next() {
        let (op, start) =
            item.map_err(|err| error_fmt(format_args!("failed to decode operators: {err}")))?;
        let end = match ops.peek() {
            Some(Ok((_, next))) => *next,
            Some(Err(err)) => {
                return Err(error_fmt(format_args!("failed to decode operators: {err}")));
            }
            None => ops_range.end,
        };
        let rel_start = start - body_start_in_file;
        let rel_end = end - body_start_in_file;
        let out_pos = out.len();

        if !deferred.is_empty() {
            remap_deferred_in_op(
                deferred,
                deferred_sorted,
                &mut def_cur,
                rel_start..rel_end,
                out_pos,
                remapped_deferred,
            )?;
        }

        // If any `reloc.CODE` patched inside this instruction, preserve the exact patched width!
        if has_overlapping_range(patched_ranges, &mut range_cur, rel_start, rel_end) {
            out.extend_from_slice(&patched_body[rel_start..rel_end]);
        } else {
            emit_remapped_or_raw_op(&op, &patched_body[rel_start..rel_end], maps, out)?;
        }
    }
    if remapped_deferred.len() != deferred.len() {
        return Err(error_fmt(format_args!(
            "deferred FunctionOffset relocation does not lie within a single instruction (remapped {} of {})",
            remapped_deferred.len(),
            deferred.len()
        )));
    }
    Ok(())
}

fn rewrite_unrelocated_ops(
    raw: &[u8],
    range: Range<usize>,
    maps: &IndexMaps<'_>,
    out: &mut Vec<u8>,
) -> Result<(), CliError> {
    let reader = BinaryReader::new(&raw[range.clone()], range.start);
    let mut ops = OperatorsReader::new(reader).into_iter_with_offsets().peekable();
    while let Some(item) = ops.next() {
        let (op, start) =
            item.map_err(|err| error_fmt(format_args!("failed to decode const expr: {err}")))?;
        let end = match ops.peek() {
            Some(Ok((_, next))) => *next,
            Some(Err(err)) => {
                return Err(error_fmt(format_args!("failed to decode const expr: {err}")));
            }
            None => range.end,
        };
        emit_remapped_or_raw_op(&op, &raw[start..end], maps, out)?;
    }
    Ok(())
}

fn emit_remapped_or_raw_op(
    op: &Operator<'_>,
    raw_op: &[u8],
    maps: &IndexMaps<'_>,
    out: &mut Vec<u8>,
) -> Result<(), CliError> {
    match op {
        Operator::Call { function_index } => {
            let mapped = lookup_index(&maps.func_map, *function_index, "call", "code")?;
            out.push(0x10);
            write_uleb128_u32(mapped, out);
        }
        Operator::ReturnCall { function_index } => {
            let mapped = lookup_index(&maps.func_map, *function_index, "return_call", "code")?;
            out.push(0x12);
            write_uleb128_u32(mapped, out);
        }
        Operator::RefFunc { function_index } => {
            let mapped = lookup_index(&maps.func_map, *function_index, "ref.func", "code")?;
            out.push(0xD2);
            write_uleb128_u32(mapped, out);
        }
        Operator::CallIndirect { type_index, table_index } => {
            let mapped = lookup_index(&maps.type_map, *type_index, "call_indirect", "code")?;
            out.push(0x11);
            write_uleb128_u32(mapped, out);
            write_uleb128_u32(*table_index, out);
        }
        Operator::ReturnCallIndirect { type_index, table_index } => {
            let mapped =
                lookup_index(&maps.type_map, *type_index, "return_call_indirect", "code")?;
            out.push(0x13);
            write_uleb128_u32(mapped, out);
            write_uleb128_u32(*table_index, out);
        }
        Operator::Block { blockty: BlockType::FuncType(ty_idx) } => {
            let mapped = lookup_index(&maps.type_map, *ty_idx, "block type", "code")?;
            out.push(0x02);
            write_sleb128_i64(mapped as i64, out);
        }
        Operator::Loop { blockty: BlockType::FuncType(ty_idx) } => {
            let mapped = lookup_index(&maps.type_map, *ty_idx, "loop type", "code")?;
            out.push(0x03);
            write_sleb128_i64(mapped as i64, out);
        }
        Operator::If { blockty: BlockType::FuncType(ty_idx) } => {
            let mapped = lookup_index(&maps.type_map, *ty_idx, "if type", "code")?;
            out.push(0x04);
            write_sleb128_i64(mapped as i64, out);
        }
        Operator::GlobalGet { global_index } => {
            let mapped = lookup_index(&maps.global_map, *global_index, "global.get", "code")?;
            out.push(0x23);
            write_uleb128_u32(mapped, out);
        }
        Operator::GlobalSet { global_index } => {
            let mapped = lookup_index(&maps.global_map, *global_index, "global.set", "code")?;
            out.push(0x24);
            write_uleb128_u32(mapped, out);
        }
        Operator::MemoryInit { data_index, mem } => {
            let mapped = lookup_index(&maps.data_map, *data_index, "memory.init", "code")?;
            out.push(0xFC);
            write_uleb128_u32(8, out);
            write_uleb128_u32(mapped, out);
            write_uleb128_u32(*mem, out);
        }
        Operator::DataDrop { data_index } => {
            let mapped = lookup_index(&maps.data_map, *data_index, "data.drop", "code")?;
            out.push(0xFC);
            write_uleb128_u32(9, out);
            write_uleb128_u32(mapped, out);
        }
        _ => out.extend_from_slice(raw_op),
    }
    Ok(())
}

fn lookup_index(
    map: &DenseMap,
    old_idx: u32,
    kind: &str,
    module_name: &str,
) -> Result<u32, CliError> {
    map.get(old_idx).ok_or_else(|| {
        error_fmt(format_args!(
            "missing remapped {kind} index {old_idx} while emitting `{module_name}`"
        ))
    })
}


fn collect_declared_ref_funcs(
    module: &ParsedModule,
    plan: &ModulePlan,
    func_map: &DenseMap,
    active_out: &DenseBitSet,
) -> Result<DenseBitSet, CliError> {
    let mut declared = DenseBitSet::new();
    for &f in &plan.defined_funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        if body.ref_funcs.is_empty() {
            continue;
        }
        let reader = BinaryReader::new(&module.raw[body.ops_start..body.body_range.end], body.ops_start);
        let mut ops = OperatorsReader::new(reader).into_iter_with_offsets().peekable();
        let relocs_sorted = body.relocs.is_sorted_by_key(|r| r.body_offset);
        let mut reloc_cur = 0usize;
        while let Some(item) = ops.next() {
            let (op, start) =
                item.map_err(|e| error_fmt(format_args!("failed to decode operators: {e}")))?;
            let Operator::RefFunc { function_index } = op else { continue };
            let end = match ops.peek() {
                Some(Ok((_, next))) => *next,
                Some(Err(e)) => {
                    return Err(error_fmt(format_args!("failed to decode operators: {e}")));
                }
                None => body.body_range.end,
            };
            let (rel_start, rel_end) = (start - body.body_range.start, end - body.body_range.start);
            let target_in = find_func_index_reloc_symbol(
                &body.relocs,
                relocs_sorted,
                &mut reloc_cur,
                rel_start..rel_end,
            )
            .and_then(|sym_idx| match module.linking.symbols.get(sym_idx as usize) {
                Some(LinkingSymbol::Func { index, .. }) => Some(*index),
                _ => None,
            })
            .unwrap_or(function_index);
            let out_idx = lookup_index(func_map, target_in, "ref.func", &plan.name)?;
            if !active_out.contains(out_idx) {
                declared.insert(out_idx);
            }
        }
    }
    Ok(declared)
}
