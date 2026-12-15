//! Pure-Rust WebAssembly binary section & LEB128 emitter, rewriter, build-id stamper, and validator.

use std::collections::BTreeMap;

use wasmparser::{
    AbstractHeapType, BinaryReader, BlockType, FuncType, GlobalType, HeapType, MemoryType,
    Operator, OperatorsReader, RefType, TableType, ValType, Validator,
};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::BUILD_ID_SECTION;
use crate::split::graph::{ModulePlan, PlannedExportTarget};
use crate::split::reloc::{ParsedDataKind, ParsedModule};

const WASM_HEADER: [u8; 8] = [0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

/// Index remapping tables for emitting one split output module.
struct IndexMaps {
    /// Canonical encoded FuncType bytes -> output type index.
    type_by_bytes: BTreeMap<Vec<u8>, u32>,
    /// Ordered output FuncTypes.
    types: Vec<FuncType>,
    /// Input type index -> output type index.
    type_map: BTreeMap<u32, u32>,
    /// Input function index -> output function index (imports, defined funcs, or trampolines).
    func_map: BTreeMap<u32, u32>,
    /// Input global index -> output global index.
    global_map: BTreeMap<u32, u32>,
    /// Input data segment index -> output data segment index.
    data_map: BTreeMap<u32, u32>,
}

impl IndexMaps {
    fn new() -> Self {
        Self {
            type_by_bytes: BTreeMap::new(),
            types: Vec::new(),
            type_map: BTreeMap::new(),
            func_map: BTreeMap::new(),
            global_map: BTreeMap::new(),
            data_map: BTreeMap::new(),
        }
    }

    fn intern_type(&mut self, module: &ParsedModule, input_ty_idx: u32) -> Result<u32, CliError> {
        if let Some(&out_idx) = self.type_map.get(&input_ty_idx) {
            return Ok(out_idx);
        }
        let ty = module.types.get(input_ty_idx as usize).ok_or_else(|| {
            error_fmt(format_args!(
                "type index {input_ty_idx} out of range (module has {} types)",
                module.types.len()
            ))
        })?;
        let mut encoded = Vec::new();
        encode_func_type(ty, &mut encoded)?;
        let out_idx = if let Some(&existing) = self.type_by_bytes.get(&encoded) {
            existing
        } else {
            let idx = self.types.len() as u32;
            self.type_by_bytes.insert(encoded, idx);
            self.types.push(ty.clone());
            idx
        };
        self.type_map.insert(input_ty_idx, out_idx);
        Ok(out_idx)
    }
}

/// Emits a valid, canonical (unstamped) WebAssembly binary for one [`ModulePlan`] and validates it.
pub fn emit_module(module: &ParsedModule, plan: &ModulePlan) -> Result<Vec<u8>, CliError> {
    let mut maps = IndexMaps::new();

    // 1. Register function indices: imports first, then defined functions, then trampolines.
    let mut next_func_idx = 0u32;
    let mut import_func_types = Vec::with_capacity(plan.imported_funcs.len());
    for imp in &plan.imported_funcs {
        let out_ty = maps.intern_type(module, imp.input_type_idx)?;
        maps.func_map.insert(imp.input_func_idx, next_func_idx);
        import_func_types.push(out_ty);
        next_func_idx += 1;
    }

    let mut def_func_types = Vec::with_capacity(plan.defined_funcs.len() + plan.trampolines.len());
    for &f in &plan.defined_funcs {
        let in_ty = module.func_type_index(f)?;
        let out_ty = maps.intern_type(module, in_ty)?;
        maps.func_map.insert(f, next_func_idx);
        def_func_types.push(out_ty);
        next_func_idx += 1;
    }
    let mut trampoline_types = Vec::with_capacity(plan.trampolines.len());
    for &(split_f, _slot) in &plan.trampolines {
        let in_ty = module.func_type_index(split_f)?;
        let out_ty = maps.intern_type(module, in_ty)?;
        maps.func_map.insert(split_f, next_func_idx);
        def_func_types.push(out_ty);
        trampoline_types.push(out_ty);
        next_func_idx += 1;
    }

    // 2. Register globals (imported then defined).
    let mut next_global_idx = 0u32;
    for imp in &plan.imported_globals {
        maps.global_map.insert(imp.input_global_idx, next_global_idx);
        next_global_idx += 1;
    }
    for &g in &plan.defined_globals {
        maps.global_map.insert(g, next_global_idx);
        next_global_idx += 1;
    }

    // 3. Register data segments.
    for (out_idx, &in_data_idx) in plan.data_segments.iter().enumerate() {
        maps.data_map.insert(in_data_idx, out_idx as u32);
    }

    // 4. Intern every type referenced inside function bodies (`call_indirect`, block types).
    let mut needs_data_count = false;
    for &f in &plan.defined_funcs {
        if let Some(off) = module.defined_func_offset(f) {
            let body = &module.bodies[off];
            if body.uses_bulk_data {
                needs_data_count = true;
            }
            for &ty_idx in &body.used_types {
                maps.intern_type(module, ty_idx)?;
            }
        }
    }

    // 5. Encode sections in strict WebAssembly binary order.
    let mut out = Vec::from(WASM_HEADER);

    // Section 1: Type
    if !maps.types.is_empty() {
        let mut sec = Vec::new();
        write_uleb128_u32(maps.types.len() as u32, &mut sec);
        for ty in &maps.types {
            encode_func_type(ty, &mut sec)?;
        }
        write_section(1, &sec, &mut out);
    }

    // Section 2: Import
    let total_imports = plan.imported_funcs.len()
        + plan.imported_globals.len()
        + usize::from(plan.import_memory.is_some())
        + usize::from(plan.import_table.is_some());
    if total_imports > 0 {
        let mut sec = Vec::new();
        write_uleb128_u32(total_imports as u32, &mut sec);
        for (imp, &out_ty) in plan.imported_funcs.iter().zip(&import_func_types) {
            write_str(&imp.module, &mut sec);
            write_str(&imp.name, &mut sec);
            sec.push(0x00); // func
            write_uleb128_u32(out_ty, &mut sec);
        }
        if let Some((m, n, tab)) = &plan.import_table {
            write_str(m, &mut sec);
            write_str(n, &mut sec);
            sec.push(0x01); // table
            encode_table_type(tab, &mut sec)?;
        }
        if let Some((m, n, mem)) = &plan.import_memory {
            write_str(m, &mut sec);
            write_str(n, &mut sec);
            sec.push(0x02); // memory
            encode_memory_type(mem, &mut sec);
        }
        for imp in &plan.imported_globals {
            write_str(&imp.module, &mut sec);
            write_str(&imp.name, &mut sec);
            sec.push(0x03); // global
            encode_global_type(&imp.ty, &mut sec)?;
        }
        write_section(2, &sec, &mut out);
    }

    // Section 3: Function
    if !def_func_types.is_empty() {
        let mut sec = Vec::new();
        write_uleb128_u32(def_func_types.len() as u32, &mut sec);
        for &ty_idx in &def_func_types {
            write_uleb128_u32(ty_idx, &mut sec);
        }
        write_section(3, &sec, &mut out);
    }

    // Section 4: Table
    if let Some(tab) = &plan.define_table {
        let mut sec = Vec::new();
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
        let mut sec = Vec::new();
        write_uleb128_u32(1, &mut sec);
        encode_memory_type(mem, &mut sec);
        write_section(5, &sec, &mut out);
    }

    // Section 6: Global
    if !plan.defined_globals.is_empty() {
        let mut sec = Vec::new();
        write_uleb128_u32(plan.defined_globals.len() as u32, &mut sec);
        for &g_idx in &plan.defined_globals {
            let def_idx = (g_idx - module.num_imported_globals) as usize;
            let g = &module.defined_globals[def_idx];
            encode_global_type(&g.ty, &mut sec)?;
            rewrite_operators(&module.raw, g.init_expr_range.clone(), &maps, &mut sec)?;
        }
        write_section(6, &sec, &mut out);
    }

    // Section 7: Export
    if !plan.exports.is_empty() {
        let mut sec = Vec::new();
        write_uleb128_u32(plan.exports.len() as u32, &mut sec);
        for exp in &plan.exports {
            write_str(&exp.name, &mut sec);
            match exp.target {
                PlannedExportTarget::Func(f) => {
                    let mapped = lookup_index(&maps.func_map, f, "exported function", &plan.name)?;
                    sec.push(0x00);
                    write_uleb128_u32(mapped, &mut sec);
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
        let mut sec = Vec::new();
        write_uleb128_u32(mapped, &mut sec);
        write_section(8, &sec, &mut out);
    }

    // Section 9: Element (coalesce contiguous slots into active table-0 segments)
    if !plan.active_elements.is_empty() {
        let runs = coalesce_element_runs(&plan.active_elements);
        let mut sec = Vec::new();
        write_uleb128_u32(runs.len() as u32, &mut sec);
        for (start_slot, funcs) in runs {
            sec.push(0x00); // active, table 0, func indices
            sec.push(0x41); // i32.const
            write_sleb128_i64(start_slot as i64, &mut sec);
            sec.push(0x0B); // end
            write_uleb128_u32(funcs.len() as u32, &mut sec);
            for f in funcs {
                let mapped = lookup_index(&maps.func_map, f, "element function", &plan.name)?;
                write_uleb128_u32(mapped, &mut sec);
            }
        }
        write_section(9, &sec, &mut out);
    }

    // Section 12: DataCount (must precede Code when bulk memory ops reference data indices)
    if needs_data_count {
        let mut sec = Vec::new();
        write_uleb128_u32(plan.data_segments.len() as u32, &mut sec);
        write_section(12, &sec, &mut out);
    }

    // Section 10: Code
    if !def_func_types.is_empty() {
        let mut sec = Vec::new();
        write_uleb128_u32(def_func_types.len() as u32, &mut sec);
        for &f in &plan.defined_funcs {
            let off = module.defined_func_offset(f).ok_or_else(|| {
                error_fmt(format_args!("missing body for defined function {f}"))
            })?;
            let body = &module.bodies[off];
            let mut body_buf = Vec::new();
            body_buf.extend_from_slice(&module.raw[body.body_range.start..body.ops_start]);
            rewrite_operators(&module.raw, body.ops_start..body.body_range.end, &maps, &mut body_buf)?;
            write_uleb128_u32(body_buf.len() as u32, &mut sec);
            sec.extend_from_slice(&body_buf);
        }
        for (&(_split_f, slot), &out_ty) in plan.trampolines.iter().zip(&trampoline_types) {
            let func_ty = &maps.types[out_ty as usize];
            let body_buf = emit_trampoline_body(func_ty.params().len() as u32, slot, out_ty);
            write_uleb128_u32(body_buf.len() as u32, &mut sec);
            sec.extend_from_slice(&body_buf);
        }
        write_section(10, &sec, &mut out);
    }

    // Section 11: Data
    if !plan.data_segments.is_empty() {
        let mut sec = Vec::new();
        write_uleb128_u32(plan.data_segments.len() as u32, &mut sec);
        for &d_idx in &plan.data_segments {
            let seg = &module.data_segments[d_idx as usize];
            match &seg.kind {
                ParsedDataKind::Passive => {
                    sec.push(0x01);
                }
                ParsedDataKind::Active { memory_index: 0, offset_expr, .. } => {
                    sec.push(0x00);
                    sec.extend_from_slice(offset_expr);
                }
                ParsedDataKind::Active { memory_index, offset_expr, .. } => {
                    sec.push(0x02);
                    write_uleb128_u32(*memory_index, &mut sec);
                    sec.extend_from_slice(offset_expr);
                }
            }
            write_uleb128_u32(seg.data.len() as u32, &mut sec);
            sec.extend_from_slice(&seg.data);
        }
        write_section(11, &sec, &mut out);
    }

    // Preserved custom sections (e.g. `target_features`).
    for custom in &module.preserved_customs {
        write_custom_section(&custom.name, &custom.data, &mut out);
    }

    validate_wasm(&out, &plan.name)?;
    Ok(out)
}

/// Validates WebAssembly bytes with `wasmparser::Validator`.
pub fn validate_wasm(bytes: &[u8], label: &str) -> Result<(), CliError> {
    Validator::new().validate_all(bytes).map_err(|err| {
        error_fmt(format_args!(
            "emitted wasm `{label}` failed validation: {err}"
        ))
    })?;
    Ok(())
}

/// Removes any existing `rune_build_id` custom section, returning canonical module bytes.
pub fn strip_build_id_section(bytes: &[u8]) -> Result<Vec<u8>, CliError> {
    if bytes.len() < 8 || bytes[..8] != WASM_HEADER {
        return Err(CliError::new("invalid wasm header while stripping build id"));
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..8]);
    let mut pos = 8usize;
    while pos < bytes.len() {
        let sec_start = pos;
        let sec_id = bytes[pos];
        pos += 1;
        let (sec_len, next_pos) = read_uleb128_u32(bytes, pos)?;
        let payload_end = next_pos
            .checked_add(sec_len as usize)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| CliError::new("truncated wasm section while stripping build id"))?;
        let skip = if sec_id == 0 {
            let (name_len, name_start) = read_uleb128_u32(bytes, next_pos)?;
            let name_end = name_start
                .checked_add(name_len as usize)
                .filter(|&end| end <= payload_end)
                .ok_or_else(|| CliError::new("truncated custom section name"))?;
            &bytes[name_start..name_end] == BUILD_ID_SECTION.as_bytes()
        } else {
            false
        };
        if !skip {
            out.extend_from_slice(&bytes[sec_start..payload_end]);
        }
        pos = payload_end;
    }
    Ok(out)
}

/// Stamps (or replaces) the `rune_build_id` custom section and validates the resulting binary.
pub fn stamp_build_id(bytes: &[u8], build_id: &str, label: &str) -> Result<Vec<u8>, CliError> {
    let mut out = strip_build_id_section(bytes)?;
    write_custom_section(BUILD_ID_SECTION, build_id.as_bytes(), &mut out);
    validate_wasm(&out, label)?;
    Ok(out)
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

fn emit_trampoline_body(param_count: u32, table_slot: u32, type_idx: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.push(0x00); // 0 local declarations
    for p in 0..param_count {
        buf.push(0x20); // local.get
        write_uleb128_u32(p, &mut buf);
    }
    buf.push(0x41); // i32.const
    write_sleb128_i64(table_slot as i64, &mut buf);
    buf.push(0x11); // call_indirect
    write_uleb128_u32(type_idx, &mut buf);
    write_uleb128_u32(0, &mut buf); // table 0 (__indirect_function_table)
    buf.push(0x0B); // end
    buf
}

fn rewrite_operators(
    raw: &[u8],
    range: std::ops::Range<usize>,
    maps: &IndexMaps,
    out: &mut Vec<u8>,
) -> Result<(), CliError> {
    let reader = BinaryReader::new(&raw[range.clone()], range.start);
    let ops: Vec<(Operator<'_>, usize)> = OperatorsReader::new(reader)
        .into_iter_with_offsets()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| error_fmt(format_args!("failed to decode operators: {err}")))?;

    for idx in 0..ops.len() {
        let (op, start) = &ops[idx];
        let end = ops.get(idx + 1).map(|(_, next)| *next).unwrap_or(range.end);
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
            _ => out.extend_from_slice(&raw[*start..end]),
        }
    }
    Ok(())
}

fn coalesce_element_runs(entries: &[(u32, u32)]) -> Vec<(u32, Vec<u32>)> {
    let mut runs: Vec<(u32, Vec<u32>)> = Vec::new();
    for &(slot, func_idx) in entries {
        if let Some((start, funcs)) = runs.last_mut() {
            if *start + funcs.len() as u32 == slot {
                funcs.push(func_idx);
                continue;
            }
        }
        runs.push((slot, vec![func_idx]));
    }
    runs
}

fn lookup_index(
    map: &BTreeMap<u32, u32>,
    old_idx: u32,
    kind: &str,
    module_name: &str,
) -> Result<u32, CliError> {
    map.get(&old_idx).copied().ok_or_else(|| {
        error_fmt(format_args!(
            "missing remapped {kind} index {old_idx} while emitting `{module_name}`"
        ))
    })
}

fn encode_func_type(ty: &FuncType, out: &mut Vec<u8>) -> Result<(), CliError> {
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

fn encode_table_type(tab: &TableType, out: &mut Vec<u8>) -> Result<(), CliError> {
    encode_ref_type(tab.element_type, out)?;
    let mut flags = 0u8;
    if tab.maximum.is_some() {
        flags |= 0x01;
    }
    if tab.shared {
        flags |= 0x02;
    }
    if tab.table64 {
        flags |= 0x04;
    }
    out.push(flags);
    if tab.table64 {
        write_uleb128_u64(tab.initial, out);
        if let Some(max) = tab.maximum {
            write_uleb128_u64(max, out);
        }
    } else {
        write_uleb128_u32(tab.initial as u32, out);
        if let Some(max) = tab.maximum {
            write_uleb128_u32(max as u32, out);
        }
    }
    Ok(())
}

fn encode_memory_type(mem: &MemoryType, out: &mut Vec<u8>) {
    let mut flags = 0u8;
    if mem.maximum.is_some() {
        flags |= 0x01;
    }
    if mem.shared {
        flags |= 0x02;
    }
    if mem.memory64 {
        flags |= 0x04;
    }
    if mem.page_size_log2.is_some() {
        flags |= 0x08;
    }
    out.push(flags);
    if mem.memory64 {
        write_uleb128_u64(mem.initial, out);
        if let Some(max) = mem.maximum {
            write_uleb128_u64(max, out);
        }
    } else {
        write_uleb128_u32(mem.initial as u32, out);
        if let Some(max) = mem.maximum {
            write_uleb128_u32(max as u32, out);
        }
    }
    if let Some(p) = mem.page_size_log2 {
        write_uleb128_u32(p, out);
    }
}

fn encode_global_type(g: &GlobalType, out: &mut Vec<u8>) -> Result<(), CliError> {
    encode_val_type(g.content_type, out)?;
    let mut flags = 0u8;
    if g.mutable {
        flags |= 0x01;
    }
    if g.shared {
        flags |= 0x02;
    }
    out.push(flags);
    Ok(())
}

pub(crate) fn write_section(id: u8, payload: &[u8], out: &mut Vec<u8>) {
    out.push(id);
    write_uleb128_u32(payload.len() as u32, out);
    out.extend_from_slice(payload);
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

fn read_uleb128_u32(bytes: &[u8], mut pos: usize) -> Result<(u32, usize), CliError> {
    let mut result = 0u32;
    let mut shift = 0u32;
    loop {
        let &byte = bytes
            .get(pos)
            .ok_or_else(|| CliError::new("unexpected EOF reading LEB128"))?;
        pos += 1;
        if shift >= 35 {
            return Err(CliError::new("LEB128 u32 overflow"));
        }
        result |= ((byte & 0x7F) as u32) << shift;
        if (byte & 0x80) == 0 {
            return Ok((result, pos));
        }
        shift += 7;
    }
}