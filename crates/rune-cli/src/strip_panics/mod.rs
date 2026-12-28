#![forbid(unsafe_code)]

//! Stable-toolchain WebAssembly panic and source-path stripper (`rune strip-panics`).
//!
//! Rewrites guaranteed-diverging (`-> !`) Rust `core`/`alloc`/`std` panic-entry function bodies to
//! trap immediately (calling `__rune_panic_notify` first when present with signature `() -> ()` so
//! Rune's web teardown and `runepanic` event still fire), optionally stubs
//! `<T as core::fmt::Debug>::fmt` to return `Ok(())` (`i32.const 0`), collapses newly unreachable
//! defined function bodies to `unreachable` without remapping indices, and zeroes embedded `.rs`
//! `core::panic::Location` and source-path strings in the `data` section (trimming/splitting zero
//! runs on disjoint active `i32.const` segments when safe).

mod data;
mod symbols;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use wasmparser::{
    ConstExpr, DataKind, ElementItems, ExternalKind, FuncType, FunctionBody, KnownCustom, Operator,
    Parser, Payload, TableInit, TypeRef, ValType,
};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::BUILD_ID_SECTION;
use crate::split::emit::validate_wasm;
use crate::split::names::{DenseNames, parse_func_names};
use crate::split::patch::{read_uleb128_u32, write_section, write_uleb128_u32};

use data::{
    DataSeg, SegKind, active_segments_disjoint, compact_zero_runs, encode_data_section,
    scrub_data_segments,
};
use symbols::{classify_panic_entry, demangle_symbol, is_debug_fmt_impl};

const WASM_HEADER: [u8; 8] = [0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
const TRAP_BODY: [u8; 3] = [0x00, 0x00, 0x0B]; // 0 locals, unreachable, end
const DEBUG_OK_BODY: [u8; 4] = [0x00, 0x41, 0x00, 0x0B]; // 0 locals, i32.const 0, end

/// Exported (or named) `() -> ()` hook symbol emitted by Rune's web shell under
/// `--cfg rune_strip_panics` to run teardown and dispatch a generic `runepanic` event before trap.
pub const PANIC_NOTIFY_SYMBOL: &str = "__rune_panic_notify";

/// Help text for `rune strip-panics`.
pub const STRIP_PANICS_HELP: &str = "Strip panic-formatting code and embedded `.rs` source paths from a WebAssembly module.

Run on a named release `.wasm` (before `wasm-bindgen --remove-name-section` or `wasm-opt` strips
the `name` custom section). Works on stable Rust without `-Z build-std`.

Usage:
  rune strip-panics <input.wasm> -o <out.wasm> [options]

Options:
  -o, --out <file>      Output `.wasm` path (may match <input.wasm>)
  --no-hook             Trap directly with `unreachable` instead of calling `__rune_panic_notify`
  --keep-paths          Leave embedded `.rs` source-path strings in the `data` section untouched
  --strip-debug-fmt     Also replace `<T as core::fmt::Debug>::fmt` bodies with `Ok(())` (empty)
  --no-dce              Skip collapsing newly unreachable defined function bodies to `unreachable`
  --allow-unnamed       Succeed (scrubbing data paths only) when the input has no `name` section
  --json                Print the rewrite summary as JSON
  -h, --help            Show this help message
";

/// Parsed CLI options for `rune strip-panics`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripPanicsArgs {
    pub input: PathBuf,
    pub output: PathBuf,
    pub options: StripPanicsOptions,
    pub json: bool,
}

/// Options controlling [`strip_panics_bytes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StripPanicsOptions {
    pub use_hook: bool,
    pub scrub_paths: bool,
    pub strip_debug_fmt: bool,
    pub dce: bool,
    pub allow_unnamed: bool,
}

impl Default for StripPanicsOptions {
    fn default() -> Self {
        Self {
            use_hook: true,
            scrub_paths: true,
            strip_debug_fmt: false,
            dce: true,
            allow_unnamed: false,
        }
    }
}

/// Summary of changes applied by [`strip_panics_bytes`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StripPanicsSummary {
    pub input_bytes: usize,
    pub output_bytes: usize,
    pub hook_wired: bool,
    pub panic_funcs_rewritten: u32,
    pub debug_fmt_funcs_rewritten: u32,
    pub dce_funcs_collapsed: u32,
    pub code_bytes_saved: usize,
    pub locations_scrubbed: u32,
    pub paths_scrubbed: u32,
    pub path_bytes_zeroed: usize,
    pub data_bytes_saved: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RewriteKind {
    Keep,
    NotifyAndTrap,
    TrapOnly,
    DebugOk,
}

/// CLI entry point for `rune strip-panics`.
pub fn run(args: &StripPanicsArgs) -> Result<(), CliError> {
    let summary = strip_panics_file(&args.input, &args.output, args.options)?;
    if args.json {
        println!(
            "{{\"input_bytes\":{},\"output_bytes\":{},\"hook_wired\":{},\"panic_funcs_rewritten\":{},\"debug_fmt_funcs_rewritten\":{},\"dce_funcs_collapsed\":{},\"code_bytes_saved\":{},\"locations_scrubbed\":{},\"paths_scrubbed\":{},\"path_bytes_zeroed\":{},\"data_bytes_saved\":{}}}",
            summary.input_bytes,
            summary.output_bytes,
            summary.hook_wired,
            summary.panic_funcs_rewritten,
            summary.debug_fmt_funcs_rewritten,
            summary.dce_funcs_collapsed,
            summary.code_bytes_saved,
            summary.locations_scrubbed,
            summary.paths_scrubbed,
            summary.path_bytes_zeroed,
            summary.data_bytes_saved,
        );
    } else {
        println!(
            "strip-panics {} -> {} ({} -> {} B, panics={}, debug_fmt={}, dce={}, code_saved={} B, paths={} ({} B zeroed), data_saved={} B, hook={})",
            args.input.display(),
            args.output.display(),
            summary.input_bytes,
            summary.output_bytes,
            summary.panic_funcs_rewritten,
            summary.debug_fmt_funcs_rewritten,
            summary.dce_funcs_collapsed,
            summary.code_bytes_saved,
            summary.paths_scrubbed,
            summary.path_bytes_zeroed,
            summary.data_bytes_saved,
            if summary.hook_wired { PANIC_NOTIFY_SYMBOL } else { "none" },
        );
    }
    Ok(())
}

/// Reads `input`, strips panic bodies and embedded `.rs` source paths, validates, and writes `output`.
pub fn strip_panics_file(
    input: &Path,
    output: &Path,
    options: StripPanicsOptions,
) -> Result<StripPanicsSummary, CliError> {
    let bytes = fs::read(input).map_err(|err| {
        error_fmt(format_args!("failed to read input wasm {}: {err}", input.display()))
    })?;
    let (rewritten, summary) = strip_panics_bytes(&bytes, options)?;
    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            error_fmt(format_args!("failed to create output directory {}: {err}", parent.display()))
        })?;
    }
    fs::write(output, rewritten).map_err(|err| {
        error_fmt(format_args!("failed to write output wasm {}: {err}", output.display()))
    })?;
    Ok(summary)
}

struct ScannedModule<'a> {
    types: Vec<Option<FuncType>>,
    imported_func_types: Vec<u32>,
    defined_func_types: Vec<u32>,
    has_imported_memory: bool,
    has_memory64: bool,
    roots: Vec<u32>,
    exported_hook: Option<u32>,
    bodies: Vec<FunctionBody<'a>>,
    body_ranges: Vec<Range<usize>>,
    data_segs: Vec<DataSeg>,
    func_names: DenseNames,
    has_name_section: bool,
}

impl ScannedModule<'_> {
    fn func_type(&self, func_idx: u32) -> Option<&FuncType> {
        let idx = func_idx as usize;
        let ty_idx = if idx < self.imported_func_types.len() {
            *self.imported_func_types.get(idx)?
        } else {
            *self.defined_func_types.get(idx - self.imported_func_types.len())?
        };
        self.types.get(ty_idx as usize)?.as_ref()
    }
}

/// Rewrites an in-memory WebAssembly module to strip panic-entry formatting and `.rs` source paths.
pub fn strip_panics_bytes(
    bytes: &[u8],
    options: StripPanicsOptions,
) -> Result<(Vec<u8>, StripPanicsSummary), CliError> {
    if bytes.len() < 8 || bytes[..8] != WASM_HEADER {
        return Err(CliError::new("invalid WebAssembly binary header"));
    }
    let mut module = scan_module(bytes)?;
    if !module.has_name_section && !module.bodies.is_empty() && !options.allow_unnamed {
        return Err(CliError::new(
            "input wasm has no `name` custom section; run `rune strip-panics` before stripping names (or pass --allow-unnamed to scrub data paths only)",
        ));
    }

    let num_imported = module.imported_func_types.len() as u32;
    let num_defined = module.bodies.len();
    let hook_func = if options.use_hook { find_panic_notifier(&module) } else { None };

    let mut rewrites = vec![RewriteKind::Keep; num_defined];
    let mut summary = StripPanicsSummary { input_bytes: bytes.len(), ..Default::default() };
    let mut hook_used = false;

    for (def_idx, slot) in rewrites.iter_mut().enumerate() {
        let func_idx = num_imported + def_idx as u32;
        if Some(func_idx) == hook_func {
            continue;
        }
        let Some(raw_name) = module.func_names.get(func_idx) else {
            continue;
        };
        let demangled = demangle_symbol(raw_name);
        if let Some(kind) = classify_panic_entry(&demangled) {
            if kind == RewriteKind::NotifyAndTrap && hook_func.is_some() {
                *slot = RewriteKind::NotifyAndTrap;
                hook_used = true;
            } else {
                *slot = RewriteKind::TrapOnly;
            }
            summary.panic_funcs_rewritten += 1;
        } else if options.strip_debug_fmt
            && is_debug_fmt_impl(&demangled)
            && module.func_type(func_idx).is_some_and(is_debug_fmt_sig)
        {
            *slot = RewriteKind::DebugOk;
            summary.debug_fmt_funcs_rewritten += 1;
        }
    }
    summary.hook_wired = hook_used;

    let (reachable, mut uses_bulk_data_ops) =
        compute_reachability(&module, &rewrites, if hook_used { hook_func } else { None })?;
    if options.dce {
        for (def_idx, slot) in rewrites.iter_mut().enumerate() {
            if !reachable[def_idx] && *slot == RewriteKind::Keep {
                *slot = RewriteKind::TrapOnly;
                summary.dce_funcs_collapsed += 1;
            }
        }
    } else if !uses_bulk_data_ops {
        uses_bulk_data_ops = any_unreached_bulk_data_op(&module, &rewrites, &reachable)?;
    }

    let mut notify_body = Vec::with_capacity(8);
    if let Some(hook_idx) = hook_func.filter(|_| hook_used) {
        notify_body.push(0x00); // 0 locals
        notify_body.push(0x10); // call
        write_uleb128_u32(hook_idx, &mut notify_body);
        notify_body.push(0x00); // unreachable
        notify_body.push(0x0B); // end
    }

    let mut new_code_payload = Vec::new();
    let mut old_code_body_bytes = 0usize;
    let mut new_code_body_bytes = 0usize;
    write_uleb128_u32(num_defined as u32, &mut new_code_payload);
    for (def_idx, &kind) in rewrites.iter().enumerate() {
        let orig = &bytes[module.body_ranges[def_idx].clone()];
        old_code_body_bytes += orig.len();
        let body: &[u8] = match kind {
            RewriteKind::Keep => orig,
            RewriteKind::NotifyAndTrap => &notify_body,
            RewriteKind::TrapOnly => &TRAP_BODY,
            RewriteKind::DebugOk => &DEBUG_OK_BODY,
        };
        new_code_body_bytes += body.len();
        write_uleb128_u32(body.len() as u32, &mut new_code_payload);
        new_code_payload.extend_from_slice(body);
    }
    summary.code_bytes_saved = old_code_body_bytes.saturating_sub(new_code_body_bytes);

    let mut data_changed = false;
    let mut emitted_data_segs = Vec::new();
    if options.scrub_paths && !module.data_segs.is_empty() {
        let (locs, paths, zeroed) = scrub_data_segments(&mut module.data_segs);
        summary.locations_scrubbed = locs;
        summary.paths_scrubbed = paths;
        summary.path_bytes_zeroed = zeroed;
        if zeroed > 0 {
            data_changed = true;
            let can_compact = !module.has_imported_memory
                && !module.has_memory64
                && !uses_bulk_data_ops
                && active_segments_disjoint(&module.data_segs);
            emitted_data_segs = if can_compact {
                compact_zero_runs(&module.data_segs)
            } else {
                module.data_segs
            };
        }
    }

    let new_data_payload = data_changed.then(|| encode_data_section(&emitted_data_segs));
    let new_data_count = data_changed.then_some(emitted_data_segs.len() as u32);
    let (out, old_data_sec_len, new_data_sec_len) =
        rebuild_module(bytes, &new_code_payload, new_data_payload.as_deref(), new_data_count)?;
    summary.data_bytes_saved = old_data_sec_len.saturating_sub(new_data_sec_len);
    summary.output_bytes = out.len();

    validate_wasm(&out, "strip-panics")?;
    Ok((out, summary))
}

fn scan_module(bytes: &[u8]) -> Result<ScannedModule<'_>, CliError> {
    let mut m = ScannedModule {
        types: Vec::new(),
        imported_func_types: Vec::new(),
        defined_func_types: Vec::new(),
        has_imported_memory: false,
        has_memory64: false,
        roots: Vec::new(),
        exported_hook: None,
        bodies: Vec::new(),
        body_ranges: Vec::new(),
        data_segs: Vec::new(),
        func_names: DenseNames::new(),
        has_name_section: false,
    };
    let map_err = |e: wasmparser::BinaryReaderError| {
        error_fmt(format_args!("failed to parse input wasm: {e}"))
    };
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(map_err)? {
            Payload::TypeSection(reader) => {
                for rec in reader {
                    let rec = rec.map_err(map_err)?;
                    for sub in rec.into_types() {
                        match sub.composite_type.inner {
                            wasmparser::CompositeInnerType::Func(ft) => m.types.push(Some(ft)),
                            _ => m.types.push(None),
                        }
                    }
                }
            }
            Payload::ImportSection(reader) => {
                for imp in reader {
                    let imp = imp.map_err(map_err)?;
                    match imp.ty {
                        TypeRef::Func(ty) => m.imported_func_types.push(ty),
                        TypeRef::Memory(mem) => {
                            m.has_imported_memory = true;
                            m.has_memory64 |= mem.memory64;
                        }
                        _ => {}
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                for ty in reader {
                    m.defined_func_types.push(ty.map_err(map_err)?);
                }
            }
            Payload::TableSection(reader) => {
                for tbl in reader {
                    if let TableInit::Expr(expr) = tbl.map_err(map_err)?.init {
                        collect_const_expr_funcs(&expr, &mut m.roots)?;
                    }
                }
            }
            Payload::MemorySection(reader) => {
                for mem in reader {
                    m.has_memory64 |= mem.map_err(map_err)?.memory64;
                }
            }
            Payload::GlobalSection(reader) => {
                for g in reader {
                    collect_const_expr_funcs(&g.map_err(map_err)?.init_expr, &mut m.roots)?;
                }
            }
            Payload::ExportSection(reader) => {
                for exp in reader {
                    let exp = exp.map_err(map_err)?;
                    if exp.kind == ExternalKind::Func {
                        m.roots.push(exp.index);
                        if exp.name == PANIC_NOTIFY_SYMBOL {
                            m.exported_hook = Some(exp.index);
                        }
                    }
                }
            }
            Payload::StartSection { func, .. } => m.roots.push(func),
            Payload::ElementSection(reader) => {
                for elem in reader {
                    match elem.map_err(map_err)?.items {
                        ElementItems::Functions(funcs) => {
                            for f in funcs {
                                m.roots.push(f.map_err(map_err)?);
                            }
                        }
                        ElementItems::Expressions(_, exprs) => {
                            for expr in exprs {
                                collect_const_expr_funcs(&expr.map_err(map_err)?, &mut m.roots)?;
                            }
                        }
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                m.body_ranges.push(body.range());
                m.bodies.push(body);
            }
            Payload::DataSection(reader) => {
                for seg in reader {
                    let seg = seg.map_err(map_err)?;
                    let kind = match seg.kind {
                        DataKind::Passive => SegKind::Passive,
                        DataKind::Active { memory_index, offset_expr } => {
                            let r = offset_expr.get_binary_reader();
                            let start = r.original_position();
                            let end = start + r.bytes_remaining();
                            SegKind::Active {
                                memory_index,
                                offset_expr_raw: bytes[start..end].to_vec(),
                                offset_i32: eval_simple_i32_const(&offset_expr),
                            }
                        }
                    };
                    m.data_segs.push(DataSeg { kind, data: seg.data.to_vec() });
                }
            }
            Payload::CustomSection(reader) => {
                if let KnownCustom::Name(name_reader) = reader.as_known() {
                    m.has_name_section = true;
                    m.func_names
                        .ensure_limit(m.imported_func_types.len() + m.defined_func_types.len());
                    parse_func_names(name_reader, &mut m.func_names)?;
                }
            }
            _ => {}
        }
    }
    Ok(m)
}

fn collect_const_expr_funcs(expr: &ConstExpr<'_>, out: &mut Vec<u32>) -> Result<(), CliError> {
    for op in expr.get_operators_reader() {
        let op = op.map_err(|e| error_fmt(format_args!("invalid const expr: {e}")))?;
        if let Operator::RefFunc { function_index } = op {
            out.push(function_index);
        }
    }
    Ok(())
}

fn eval_simple_i32_const(expr: &ConstExpr<'_>) -> Option<u32> {
    let mut ops = expr.get_operators_reader().into_iter();
    let first = ops.next()?.ok()?;
    let second = ops.next()?.ok()?;
    if ops.next().is_some() {
        return None;
    }
    match (first, second) {
        (Operator::I32Const { value }, Operator::End) => Some(value as u32),
        _ => None,
    }
}

fn is_void_to_void(ty: &FuncType) -> bool {
    ty.params().is_empty() && ty.results().is_empty()
}

fn is_debug_fmt_sig(ty: &FuncType) -> bool {
    ty.params() == [ValType::I32, ValType::I32] && ty.results() == [ValType::I32]
}

fn find_panic_notifier(module: &ScannedModule<'_>) -> Option<u32> {
    if let Some(idx) = module.exported_hook
        && module.func_type(idx).is_some_and(is_void_to_void)
    {
        return Some(idx);
    }
    for (idx, name) in module.func_names.iter() {
        if name == PANIC_NOTIFY_SYMBOL && module.func_type(idx).is_some_and(is_void_to_void) {
            return Some(idx);
        }
    }
    None
}

fn compute_reachability(
    module: &ScannedModule<'_>,
    rewrites: &[RewriteKind],
    hook_func: Option<u32>,
) -> Result<(Vec<bool>, bool), CliError> {
    let num_imported = module.imported_func_types.len() as u32;
    let mut reachable = vec![false; module.bodies.len()];
    let mut queue = VecDeque::new();
    let mut uses_bulk_data_ops = false;

    let enqueue = |func_idx: u32, reachable: &mut [bool], queue: &mut VecDeque<usize>| {
        if let Some(def) = func_idx.checked_sub(num_imported) {
            let d = def as usize;
            if d < reachable.len() && !reachable[d] {
                reachable[d] = true;
                queue.push_back(d);
            }
        }
    };

    for &root in &module.roots {
        enqueue(root, &mut reachable, &mut queue);
    }
    if let Some(h) = hook_func {
        enqueue(h, &mut reachable, &mut queue);
    }

    while let Some(def_idx) = queue.pop_front() {
        if rewrites[def_idx] != RewriteKind::Keep {
            continue;
        }
        let ops = module.bodies[def_idx]
            .get_operators_reader()
            .map_err(|e| error_fmt(format_args!("failed to read function body {def_idx}: {e}")))?;
        for op in ops {
            let op = op.map_err(|e| {
                error_fmt(format_args!("invalid operator in function body {def_idx}: {e}"))
            })?;
            match op {
                Operator::Call { function_index }
                | Operator::ReturnCall { function_index }
                | Operator::RefFunc { function_index } => {
                    enqueue(function_index, &mut reachable, &mut queue);
                }
                Operator::MemoryInit { .. } | Operator::DataDrop { .. } => {
                    uses_bulk_data_ops = true;
                }
                _ => {}
            }
        }
    }
    Ok((reachable, uses_bulk_data_ops))
}

fn any_unreached_bulk_data_op(
    module: &ScannedModule<'_>,
    rewrites: &[RewriteKind],
    reachable: &[bool],
) -> Result<bool, CliError> {
    for (def_idx, body) in module.bodies.iter().enumerate() {
        if reachable[def_idx] || rewrites[def_idx] != RewriteKind::Keep {
            continue;
        }
        let ops = body
            .get_operators_reader()
            .map_err(|e| error_fmt(format_args!("failed to read function body {def_idx}: {e}")))?;
        for op in ops {
            let op = op.map_err(|e| {
                error_fmt(format_args!("invalid operator in function body {def_idx}: {e}"))
            })?;
            if matches!(op, Operator::MemoryInit { .. } | Operator::DataDrop { .. }) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn rebuild_module(
    bytes: &[u8],
    new_code_payload: &[u8],
    new_data_payload: Option<&[u8]>,
    new_data_count: Option<u32>,
) -> Result<(Vec<u8>, usize, usize), CliError> {
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&WASM_HEADER);
    let mut pos = 8usize;
    let mut old_data_len = 0usize;
    let mut new_data_len = 0usize;
    while pos < bytes.len() {
        let sec_start = pos;
        let sec_id = bytes[pos];
        let (sec_len, payload_start) = read_uleb128_u32(bytes, pos + 1)?;
        let payload_end = payload_start
            .checked_add(sec_len as usize)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| CliError::new("truncated wasm section while rewriting"))?;
        match sec_id {
            0 => {
                let (name_len, name_start) = read_uleb128_u32(bytes, payload_start)?;
                let name_end = name_start
                    .checked_add(name_len as usize)
                    .filter(|&end| end <= payload_end)
                    .ok_or_else(|| CliError::new("truncated custom section name"))?;
                let cname = &bytes[name_start..name_end];
                let drop = cname == b"linking"
                    || cname.starts_with(b"reloc.")
                    || cname == BUILD_ID_SECTION.as_bytes();
                if !drop {
                    out.extend_from_slice(&bytes[sec_start..payload_end]);
                }
            }
            10 => write_section(10, new_code_payload, &mut out),
            11 => {
                old_data_len += payload_end - sec_start;
                if let Some(payload) = new_data_payload {
                    let before = out.len();
                    write_section(11, payload, &mut out);
                    new_data_len += out.len() - before;
                } else {
                    out.extend_from_slice(&bytes[sec_start..payload_end]);
                    new_data_len += payload_end - sec_start;
                }
            }
            12 => {
                if let Some(count) = new_data_count {
                    let mut buf = Vec::with_capacity(5);
                    write_uleb128_u32(count, &mut buf);
                    write_section(12, &buf, &mut out);
                } else {
                    out.extend_from_slice(&bytes[sec_start..payload_end]);
                }
            }
            _ => out.extend_from_slice(&bytes[sec_start..payload_end]),
        }
        pos = payload_end;
    }
    Ok((out, old_data_len, new_data_len))
}
