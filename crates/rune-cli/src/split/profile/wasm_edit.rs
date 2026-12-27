//! Zero-remap WebAssembly binary section editors for `rune split --instrument` and
//! `rune split --profile` placeholder-stub injection.
//!
//! Both passes only append new types, globals, functions, exports, and active element segments
//! (and in `--instrument`, prepend a 4-instruction bitset store to each non-descriptor body), so
//! every existing type, function, global, table, memory, and data index stays unchanged.

use std::fs;
use std::path::Path;

use rune_core::fx::FxHashMap;
use wasmparser::{FuncType, Parser, Payload, TypeRef, ValType};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::BUILD_ID_SECTION;
use crate::split::dense::DenseBitSet;
use crate::split::emit::validate_wasm;
use crate::split::graph::classify_wbindgen_descriptors;
use crate::split::patch::{
    encode_func_type, read_uleb128_u32, write_section, write_sleb128_i64, write_str,
    write_uleb128_u32,
};
use crate::split::profile::{
    LOADER_SLOT_EXPORT, PROFILE_HASH_HI_EXPORT, PROFILE_HASH_LO_EXPORT, PROFILE_LEN_EXPORT,
    PROFILE_WORD_EXPORT, PlaceholderStub, compute_profile_module_hash,
};
use crate::split::reloc::{ParsedModule, parse_wasm_module_owned};

const WASM_HEADER: [u8; 8] = [0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

/// Summary returned by [`instrument_wasm_file`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstrumentSummary {
    pub module_hash: u64,
    pub defined_funcs: u32,
    pub instrumented_funcs: u32,
    pub bitset_words: u32,
}

/// Reads `input`, instruments every non-descriptor defined function to record execution in a
/// mutable `i32` global bitset (no new imports, no linear-memory changes), and writes `output`.
pub fn instrument_wasm_file(input: &Path, output: &Path) -> Result<InstrumentSummary, CliError> {
    let bytes = fs::read(input).map_err(|err| {
        error_fmt(format_args!("failed to read input wasm {}: {err}", input.display()))
    })?;
    let (instrumented, summary) = instrument_wasm_bytes(&bytes)?;
    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            error_fmt(format_args!("failed to create output directory {}: {err}", parent.display()))
        })?;
    }
    fs::write(output, instrumented).map_err(|err| {
        error_fmt(format_args!("failed to write instrumented wasm {}: {err}", output.display()))
    })?;
    Ok(summary)
}

/// Instruments an in-memory pre-`wasm-bindgen` WebAssembly module for startup recording.
///
/// Appends `ceil(num_defined / 32)` mutable `i32` globals, prepends a bit-set sequence to every
/// defined function except compile-time `wasm-bindgen` descriptors, strips `linking`/`reloc.*`
/// and `rune_build_id` custom sections, and exports `__rune_profile_len`, `__rune_profile_word`,
/// `__rune_profile_hash_lo`, and `__rune_profile_hash_hi`.
pub fn instrument_wasm_bytes(bytes: &[u8]) -> Result<(Vec<u8>, InstrumentSummary), CliError> {
    let module_hash = compute_profile_module_hash(bytes);
    let parsed = parse_wasm_module_owned(bytes.to_vec())?;
    for exp in &parsed.exports {
        if matches!(
            exp.name.as_str(),
            PROFILE_LEN_EXPORT
                | PROFILE_WORD_EXPORT
                | PROFILE_HASH_LO_EXPORT
                | PROFILE_HASH_HI_EXPORT
        ) {
            return Err(error_fmt(format_args!(
                "input wasm already exports `{}`; refusing to instrument twice",
                exp.name
            )));
        }
    }

    let wbg = classify_wbindgen_descriptors(&parsed, &DenseBitSet::new())?;
    let num_defined = u32::try_from(parsed.bodies.len())
        .map_err(|_| CliError::new("defined function count exceeds u32"))?;
    let num_words = num_defined.div_ceil(32);
    let base_global = parsed
        .num_imported_globals
        .checked_add(parsed.defined_globals.len() as u32)
        .ok_or_else(|| CliError::new("global index overflow while instrumenting"))?;
    let base_func = parsed.total_funcs();

    let mut type_pool = TypeAppender::new(&parsed.types);
    let ty_void_to_i32 = type_pool.intern(&FuncType::new([], [ValType::I32]))?;
    let ty_i32_to_i32 = type_pool.intern(&FuncType::new([ValType::I32], [ValType::I32]))?;

    let mut added_funcs = Vec::with_capacity(16);
    for ty in [ty_void_to_i32, ty_i32_to_i32, ty_void_to_i32, ty_void_to_i32] {
        write_uleb128_u32(ty, &mut added_funcs);
    }

    let mut added_globals = Vec::with_capacity(num_words as usize * 5);
    for _ in 0..num_words {
        // (global (mut i32) (i32.const 0))
        added_globals.extend_from_slice(&[0x7F, 0x01, 0x41, 0x00, 0x0B]);
    }

    let mut added_exports = Vec::with_capacity(128);
    let helper_exports = [
        (PROFILE_LEN_EXPORT, base_func),
        (PROFILE_WORD_EXPORT, base_func + 1),
        (PROFILE_HASH_LO_EXPORT, base_func + 2),
        (PROFILE_HASH_HI_EXPORT, base_func + 3),
    ];
    for (name, f_idx) in helper_exports {
        write_str(name, &mut added_exports);
        added_exports.push(0x00);
        write_uleb128_u32(f_idx, &mut added_exports);
    }

    let mut helper_bodies = Vec::new();
    let mut body_buf = Vec::new();
    emit_const_i32_body(num_defined as i32, &mut body_buf);
    push_len_prefixed(&body_buf, &mut helper_bodies);
    emit_profile_word_body(num_words, base_global, &mut body_buf);
    push_len_prefixed(&body_buf, &mut helper_bodies);
    emit_const_i32_body((module_hash as u32) as i32, &mut body_buf);
    push_len_prefixed(&body_buf, &mut helper_bodies);
    emit_const_i32_body(((module_hash >> 32) as u32) as i32, &mut body_buf);
    push_len_prefixed(&body_buf, &mut helper_bodies);

    let mut instrumented_funcs = 0u32;
    let edits = SectionEdits {
        added_types: (type_pool.added_count, type_pool.added_bytes),
        added_funcs: (4, added_funcs),
        added_globals: (num_words, added_globals),
        added_exports: (4, added_exports),
        added_elements: (0, Vec::new()),
        code_mode: CodeEdit::Instrument {
            parsed: &parsed,
            skip_descriptors: &wbg,
            base_global,
            helper_count: 4,
            helper_bodies,
            instrumented_count: &mut instrumented_funcs,
        },
        strip_linking: true,
    };

    let out = rewrite_wasm_sections(bytes, edits)?;
    validate_wasm(&out, "instrumented")?;
    Ok((
        out,
        InstrumentSummary {
            module_hash,
            defined_funcs: num_defined,
            instrumented_funcs,
            bitset_words: num_words,
        },
    ))
}

/// Injects `Table(0)` placeholder stubs and the `__rune_split_loader_slot` export into an emitted
/// `main.wasm` binary (before hashing and stamping `rune_build_id`).
pub fn inject_placeholder_stubs(
    main_wasm: &[u8],
    module: &ParsedModule,
    stubs: &[PlaceholderStub],
    loader_slot: u32,
) -> Result<Vec<u8>, CliError> {
    if stubs.is_empty() {
        return Ok(main_wasm.to_vec());
    }
    let meta = scan_module_meta(main_wasm)?;
    if meta.has_loader_export {
        return Err(error_fmt(format_args!(
            "emitted `main` already exports `{LOADER_SLOT_EXPORT}`"
        )));
    }
    let orig_total_funcs = meta
        .num_imported_funcs
        .checked_add(meta.num_defined_funcs)
        .ok_or_else(|| CliError::new("function index overflow injecting placeholder stubs"))?;

    let mut type_pool = TypeAppender::new(&meta.types);
    let ty_loader = type_pool.intern(&FuncType::new([ValType::I32, ValType::I32], []))?;
    let ty_void_to_i32 = type_pool.intern(&FuncType::new([], [ValType::I32]))?;

    let mut added_funcs = Vec::with_capacity(stubs.len() * 2 + 4);
    let mut added_code = Vec::with_capacity(stubs.len() * 24 + 16);
    let mut body_buf = Vec::new();
    let mut slot_entries: Vec<(u32, u32)> = Vec::with_capacity(stubs.len());

    for (i, stub) in stubs.iter().enumerate() {
        let func_ty = module.types.get(stub.input_type_idx as usize).ok_or_else(|| {
            error_fmt(format_args!(
                "placeholder stub type index {} out of range",
                stub.input_type_idx
            ))
        })?;
        let out_ty = type_pool.intern(func_ty)?;
        write_uleb128_u32(out_ty, &mut added_funcs);
        emit_placeholder_stub_body(
            func_ty.params().len() as u32,
            stub.chunk_idx,
            loader_slot,
            ty_loader,
            stub.slot,
            out_ty,
            &mut body_buf,
        );
        push_len_prefixed(&body_buf, &mut added_code);
        let stub_fn_idx = orig_total_funcs
            .checked_add(i as u32)
            .ok_or_else(|| CliError::new("stub function index overflow"))?;
        slot_entries.push((stub.slot, stub_fn_idx));
    }

    let getter_fn_idx = orig_total_funcs
        .checked_add(stubs.len() as u32)
        .ok_or_else(|| CliError::new("loader slot getter function index overflow"))?;
    write_uleb128_u32(ty_void_to_i32, &mut added_funcs);
    emit_const_i32_body(loader_slot as i32, &mut body_buf);
    push_len_prefixed(&body_buf, &mut added_code);

    let mut added_exports = Vec::with_capacity(LOADER_SLOT_EXPORT.len() + 8);
    write_str(LOADER_SLOT_EXPORT, &mut added_exports);
    added_exports.push(0x00);
    write_uleb128_u32(getter_fn_idx, &mut added_exports);

    // Coalesce contiguous `Table(0)` stub slots into compact active element segments.
    slot_entries.sort_unstable_by_key(|&(slot, _)| slot);
    let (elem_runs, added_elements) = encode_active_element_runs(&slot_entries);
    let added_fn_count = (stubs.len() + 1) as u32;

    let edits = SectionEdits {
        added_types: (type_pool.added_count, type_pool.added_bytes),
        added_funcs: (added_fn_count, added_funcs),
        added_globals: (0, Vec::new()),
        added_exports: (1, added_exports),
        added_elements: (elem_runs, added_elements),
        code_mode: CodeEdit::Append { count: added_fn_count, bytes: added_code },
        strip_linking: false,
    };

    let out = rewrite_wasm_sections(main_wasm, edits)?;
    validate_wasm(&out, "main")?;
    Ok(out)
}

struct ModuleMeta {
    types: Vec<FuncType>,
    num_imported_funcs: u32,
    num_defined_funcs: u32,
    has_loader_export: bool,
}

fn scan_module_meta(bytes: &[u8]) -> Result<ModuleMeta, CliError> {
    let mut types = Vec::new();
    let mut num_imported_funcs = 0u32;
    let mut num_defined_funcs = 0u32;
    let mut has_loader_export = false;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(|e| error_fmt(format_args!("failed to scan emitted main wasm: {e}")))? {
            Payload::TypeSection(reader) => {
                for ty in reader.into_iter_err_on_gc_types() {
                    types.push(ty.map_err(|e| error_fmt(format_args!("invalid type in main wasm: {e}")))?);
                }
            }
            Payload::ImportSection(reader) => {
                for imp in reader {
                    let imp = imp.map_err(|e| error_fmt(format_args!("invalid import in main wasm: {e}")))?;
                    if matches!(imp.ty, TypeRef::Func(_)) {
                        num_imported_funcs += 1;
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                num_defined_funcs = reader.count();
            }
            Payload::ExportSection(reader) => {
                for exp in reader {
                    let exp = exp.map_err(|e| error_fmt(format_args!("invalid export in main wasm: {e}")))?;
                    if exp.name == LOADER_SLOT_EXPORT {
                        has_loader_export = true;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(ModuleMeta { types, num_imported_funcs, num_defined_funcs, has_loader_export })
}

struct TypeAppender {
    by_sig: FxHashMap<FuncType, u32>,
    next_idx: u32,
    added_count: u32,
    added_bytes: Vec<u8>,
}

impl TypeAppender {
    fn new(existing: &[FuncType]) -> Self {
        let mut by_sig = FxHashMap::default();
        for (i, ty) in existing.iter().enumerate() {
            by_sig.entry(ty.clone()).or_insert(i as u32);
        }
        Self {
            by_sig,
            next_idx: existing.len() as u32,
            added_count: 0,
            added_bytes: Vec::new(),
        }
    }

    fn intern(&mut self, ty: &FuncType) -> Result<u32, CliError> {
        if let Some(&idx) = self.by_sig.get(ty) {
            return Ok(idx);
        }
        let idx = self.next_idx;
        self.next_idx = self
            .next_idx
            .checked_add(1)
            .ok_or_else(|| CliError::new("wasm type index overflows u32"))?;
        encode_func_type(ty, &mut self.added_bytes)?;
        self.added_count += 1;
        self.by_sig.insert(ty.clone(), idx);
        Ok(idx)
    }
}

fn encode_active_element_runs(entries: &[(u32, u32)]) -> (u32, Vec<u8>) {
    let mut out = Vec::new();
    let mut runs = 0u32;
    let mut i = 0usize;
    while i < entries.len() {
        let start_slot = entries[i].0;
        let mut end = i + 1;
        while end < entries.len() && entries[end].0 == entries[end - 1].0.saturating_add(1) {
            end += 1;
        }
        out.extend_from_slice(&[0x00, 0x41]);
        write_sleb128_i64(i64::from(start_slot as i32), &mut out);
        out.push(0x0B);
        write_uleb128_u32((end - i) as u32, &mut out);
        for &(_, fn_idx) in &entries[i..end] {
            write_uleb128_u32(fn_idx, &mut out);
        }
        runs += 1;
        i = end;
    }
    (runs, out)
}

fn push_len_prefixed(body: &[u8], out: &mut Vec<u8>) {
    write_uleb128_u32(body.len() as u32, out);
    out.extend_from_slice(body);
}

fn emit_const_i32_body(value: i32, buf: &mut Vec<u8>) {
    buf.clear();
    buf.push(0x00); // 0 locals
    buf.push(0x41); // i32.const
    write_sleb128_i64(i64::from(value), buf);
    buf.push(0x0B); // end
}

fn emit_profile_word_body(num_words: u32, base_global: u32, buf: &mut Vec<u8>) {
    buf.clear();
    buf.push(0x00); // 0 locals
    if num_words == 0 {
        buf.extend_from_slice(&[0x41, 0x00, 0x0B]);
        return;
    }
    // if (idx >=u num_words) return 0;
    buf.extend_from_slice(&[0x20, 0x00, 0x41]);
    write_sleb128_i64(i64::from(num_words as i32), buf);
    buf.extend_from_slice(&[0x4F, 0x04, 0x40, 0x41, 0x00, 0x0F, 0x0B]);
    emit_word_lookup(0, num_words, base_global, buf);
    buf.push(0x0B); // end
}

fn emit_word_lookup(lo: u32, hi: u32, base_global: u32, buf: &mut Vec<u8>) {
    if hi - lo == 1 {
        buf.push(0x23); // global.get
        write_uleb128_u32(base_global + lo, buf);
        return;
    }
    let mid = lo + (hi - lo) / 2;
    buf.extend_from_slice(&[0x20, 0x00, 0x41]); // local.get 0; i32.const mid
    write_sleb128_i64(i64::from(mid as i32), buf);
    buf.extend_from_slice(&[0x49, 0x04, 0x7F]); // i32.lt_u; if (result i32)
    emit_word_lookup(lo, mid, base_global, buf);
    buf.push(0x05); // else
    emit_word_lookup(mid, hi, base_global, buf);
    buf.push(0x0B); // end
}

fn emit_placeholder_stub_body(
    param_count: u32,
    chunk_idx: u32,
    loader_slot: u32,
    loader_ty: u32,
    target_slot: u32,
    target_ty: u32,
    buf: &mut Vec<u8>,
) {
    buf.clear();
    buf.push(0x00); // 0 locals
    // Call host synchronous chunk loader: Table(0)[loader_slot](chunk_idx, target_slot)
    buf.push(0x41);
    write_sleb128_i64(i64::from(chunk_idx as i32), buf);
    buf.push(0x41);
    write_sleb128_i64(i64::from(target_slot as i32), buf);
    buf.push(0x41);
    write_sleb128_i64(i64::from(loader_slot as i32), buf);
    buf.push(0x11); // call_indirect
    write_uleb128_u32(loader_ty, buf);
    buf.push(0x00); // table 0
    // Re-dispatch to the now-populated real function at Table(0)[target_slot].
    for p in 0..param_count {
        buf.push(0x20); // local.get
        write_uleb128_u32(p, buf);
    }
    buf.push(0x41);
    write_sleb128_i64(i64::from(target_slot as i32), buf);
    buf.push(0x11); // call_indirect
    write_uleb128_u32(target_ty, buf);
    buf.push(0x00); // table 0
    buf.push(0x0B); // end
}

enum CodeEdit<'a> {
    Append {
        count: u32,
        bytes: Vec<u8>,
    },
    Instrument {
        parsed: &'a ParsedModule,
        skip_descriptors: &'a crate::split::graph::WbindgenDescriptors,
        base_global: u32,
        helper_count: u32,
        helper_bodies: Vec<u8>,
        instrumented_count: &'a mut u32,
    },
}

struct SectionEdits<'a> {
    added_types: (u32, Vec<u8>),
    added_funcs: (u32, Vec<u8>),
    added_globals: (u32, Vec<u8>),
    added_exports: (u32, Vec<u8>),
    added_elements: (u32, Vec<u8>),
    code_mode: CodeEdit<'a>,
    strip_linking: bool,
}

const MANAGED_IDS: [u8; 6] = [1, 3, 6, 7, 9, 10];

fn section_order(id: u8) -> u8 {
    match id {
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 5,
        13 => 6,
        6 => 7,
        7 => 8,
        8 => 9,
        9 => 10,
        12 => 11,
        10 => 12,
        11 => 13,
        _ => 255,
    }
}

fn managed_slot(id: u8) -> Option<usize> {
    MANAGED_IDS.iter().position(|&m| m == id)
}

fn rewrite_wasm_sections(bytes: &[u8], mut edits: SectionEdits<'_>) -> Result<Vec<u8>, CliError> {
    if bytes.len() < 8 || bytes[..8] != WASM_HEADER {
        return Err(CliError::new("invalid WebAssembly header"));
    }
    let mut out = Vec::with_capacity(bytes.len() + 4096);
    out.extend_from_slice(&WASM_HEADER);
    let mut emitted = [false; MANAGED_IDS.len()];
    let mut pos = 8usize;

    while pos < bytes.len() {
        let id = bytes[pos];
        let (sec_len, payload_start) = read_uleb128_u32(bytes, pos + 1)?;
        let payload_end = payload_start
            .checked_add(sec_len as usize)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| CliError::new("truncated WebAssembly section"))?;
        let payload = &bytes[payload_start..payload_end];
        pos = payload_end;

        if id == 0 {
            let (name_len, name_start) = read_uleb128_u32(payload, 0)?;
            let name_end = name_start
                .checked_add(name_len as usize)
                .filter(|&end| end <= payload.len())
                .ok_or_else(|| CliError::new("truncated WebAssembly custom section name"))?;
            let name = &payload[name_start..name_end];
            if edits.strip_linking
                && (name == b"linking"
                    || name.starts_with(b"reloc.")
                    || name == BUILD_ID_SECTION.as_bytes())
            {
                continue;
            }
            if name == b"name" {
                flush_missing_before(255, &mut emitted, &mut edits, &mut out)?;
            }
            write_section(0, payload, &mut out);
            continue;
        }

        let ord = section_order(id);
        flush_missing_before(ord, &mut emitted, &mut edits, &mut out)?;
        if let Some(slot) = managed_slot(id) {
            emit_managed(id, Some(payload), &mut edits, &mut out)?;
            emitted[slot] = true;
        } else {
            write_section(id, payload, &mut out);
        }
    }
    flush_missing_before(255, &mut emitted, &mut edits, &mut out)?;
    Ok(out)
}

fn flush_missing_before(
    before_ord: u8,
    emitted: &mut [bool; MANAGED_IDS.len()],
    edits: &mut SectionEdits<'_>,
    out: &mut Vec<u8>,
) -> Result<(), CliError> {
    for (slot, &id) in MANAGED_IDS.iter().enumerate() {
        if !emitted[slot] && section_order(id) < before_ord {
            emit_managed(id, None, edits, out)?;
            emitted[slot] = true;
        }
    }
    Ok(())
}

fn emit_managed(
    id: u8,
    existing: Option<&[u8]>,
    edits: &mut SectionEdits<'_>,
    out: &mut Vec<u8>,
) -> Result<(), CliError> {
    match id {
        1 => write_extended_vec_section(1, existing, edits.added_types.0, &edits.added_types.1, out),
        3 => write_extended_vec_section(3, existing, edits.added_funcs.0, &edits.added_funcs.1, out),
        6 => write_extended_vec_section(6, existing, edits.added_globals.0, &edits.added_globals.1, out),
        7 => write_extended_vec_section(7, existing, edits.added_exports.0, &edits.added_exports.1, out),
        9 => write_extended_vec_section(9, existing, edits.added_elements.0, &edits.added_elements.1, out),
        10 => match &mut edits.code_mode {
            CodeEdit::Append { count, bytes } => {
                write_extended_vec_section(10, existing, *count, bytes, out)
            }
            CodeEdit::Instrument {
                parsed,
                skip_descriptors,
                base_global,
                helper_count,
                helper_bodies,
                instrumented_count,
            } => write_instrumented_code_section(
                existing,
                parsed,
                skip_descriptors,
                *base_global,
                *helper_count,
                helper_bodies,
                instrumented_count,
                out,
            ),
        },
        _ => Ok(()),
    }
}

fn write_extended_vec_section(
    id: u8,
    existing: Option<&[u8]>,
    added_count: u32,
    added_bytes: &[u8],
    out: &mut Vec<u8>,
) -> Result<(), CliError> {
    if added_count == 0 {
        if let Some(payload) = existing {
            write_section(id, payload, out);
        }
        return Ok(());
    }
    let (orig_count, rest) = match existing {
        Some(payload) => {
            let (count, after) = read_uleb128_u32(payload, 0)?;
            (count, &payload[after..])
        }
        None => (0, &[][..]),
    };
    let total = orig_count.checked_add(added_count).ok_or_else(|| {
        error_fmt(format_args!("wasm section {id} entry count overflows u32"))
    })?;
    let mut buf = Vec::with_capacity(5 + rest.len() + added_bytes.len());
    write_uleb128_u32(total, &mut buf);
    buf.extend_from_slice(rest);
    buf.extend_from_slice(added_bytes);
    write_section(id, &buf, out);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_instrumented_code_section(
    existing: Option<&[u8]>,
    parsed: &ParsedModule,
    skip_descriptors: &crate::split::graph::WbindgenDescriptors,
    base_global: u32,
    helper_count: u32,
    helper_bodies: &[u8],
    instrumented_count: &mut u32,
    out: &mut Vec<u8>,
) -> Result<(), CliError> {
    let (orig_count, payload, mut pos) = match existing {
        Some(p) => {
            let (c, after) = read_uleb128_u32(p, 0)?;
            (c, p, after)
        }
        None => (0, &[][..], 0),
    };
    if orig_count as usize != parsed.bodies.len() {
        return Err(error_fmt(format_args!(
            "code section body count {orig_count} does not match parsed count {}",
            parsed.bodies.len()
        )));
    }
    let total = orig_count
        .checked_add(helper_count)
        .ok_or_else(|| CliError::new("instrumented code section count overflows u32"))?;
    let mut sec = Vec::with_capacity(payload.len() + parsed.bodies.len() * 14 + helper_bodies.len() + 8);
    write_uleb128_u32(total, &mut sec);
    let mut prefix = Vec::with_capacity(16);

    for (d, body) in parsed.bodies.iter().enumerate() {
        let (body_len, body_start) = read_uleb128_u32(payload, pos)?;
        let body_end = body_start
            .checked_add(body_len as usize)
            .filter(|&end| end <= payload.len())
            .ok_or_else(|| CliError::new("truncated function body in code section"))?;
        pos = body_end;
        let raw_body = &payload[body_start..body_end];
        let func_idx = parsed.num_imported_funcs + d as u32;
        if skip_descriptors.is_compile_time_descriptor(func_idx) {
            write_uleb128_u32(body_len, &mut sec);
            sec.extend_from_slice(raw_body);
            continue;
        }
        let locals_len = body.ops_start.saturating_sub(body.body_range.start);
        if locals_len > raw_body.len() {
            return Err(error_fmt(format_args!(
                "invalid locals header length {locals_len} for function {func_idx}"
            )));
        }
        let d_u32 = d as u32;
        let g = base_global + (d_u32 / 32);
        let mask = (1u32 << (d_u32 % 32)) as i32;
        prefix.clear();
        prefix.push(0x23); // global.get g
        write_uleb128_u32(g, &mut prefix);
        prefix.push(0x41); // i32.const mask
        write_sleb128_i64(i64::from(mask), &mut prefix);
        prefix.push(0x72); // i32.or
        prefix.push(0x24); // global.set g
        write_uleb128_u32(g, &mut prefix);

        let new_len = u32::try_from(raw_body.len() + prefix.len())
            .map_err(|_| CliError::new("instrumented function body exceeds u32"))?;
        write_uleb128_u32(new_len, &mut sec);
        sec.extend_from_slice(&raw_body[..locals_len]);
        sec.extend_from_slice(&prefix);
        sec.extend_from_slice(&raw_body[locals_len..]);
        *instrumented_count += 1;
    }

    sec.extend_from_slice(helper_bodies);
    write_section(10, &sec, out);
    Ok(())
}
