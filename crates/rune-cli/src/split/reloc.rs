//! Whole-module WebAssembly parser and LLVM `--emit-relocs` linking/relocation reader.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use wasmparser::{
    BinaryReader, BlockType, ConstExpr, DataKind, DefinedDataSymbol, ElementItems, ElementKind,
    Encoding, Export, ExternalKind, FuncType, FunctionBody, GlobalType, InitFunc, KnownCustom,
    Linking, MemoryType, Operator, OperatorsReader, Parser, Payload, RelocationEntry, SymbolFlags,
    SymbolInfo, TableInit, TableType, TypeRef, ValType,
};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::{
    BUILD_ID_SECTION, SPLIT_POINTS_SECTION, SplitPoint, parse_split_point_sections,
};
pub use crate::split::dense::FuncEdgeArena;
use crate::split::names::{DenseNames, collect_symbol_names};

/// An imported item from the input module.
#[derive(Debug, Clone)]
pub struct ParsedImport {
    pub module: String,
    pub name: String,
    pub ty: TypeRef,
}

/// A defined table in the input module.
#[derive(Debug, Clone)]
pub struct ParsedTable {
    pub ty: TableType,
    pub init_expr: Option<Vec<u8>>,
}

/// A defined global in the input module.
#[derive(Debug, Clone)]
pub struct ParsedGlobal {
    pub ty: GlobalType,
    pub init_expr_range: Range<usize>,
    pub init_funcs: Vec<u32>,
}

/// An exported item from the input module.
#[derive(Debug, Clone)]
pub struct ParsedExport {
    pub name: String,
    pub kind: ExternalKind,
    pub index: u32,
}

/// A single entry in a [`ParsedElement`] segment, preserving per-slot positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsedElemItem { Func(u32), Null, Other }

/// An element segment in the input module.
#[derive(Debug, Clone)]
pub struct ParsedElement {
    pub kind: ParsedElementKind,
    pub funcs: Vec<ParsedElemItem>,
}

/// Kind of element segment.
#[derive(Debug, Clone)]
pub enum ParsedElementKind {
    Passive,
    Declared,
    Active { table_index: u32, offset_const: Option<u32> },
}

/// A `reloc.CODE` entry bound to a specific byte offset inside a function body.
#[derive(Debug, Clone, Copy)]
pub struct BodyReloc {
    pub entry: RelocationEntry,
    /// Exact byte offset within the function body (`body_range.start..body_range.end`).
    pub body_offset: usize,
}

/// A `reloc.DATA` entry bound to a specific byte offset inside a data segment's payload.
#[derive(Debug, Clone, Copy)]
pub struct DataReloc {
    pub entry: RelocationEntry,
    /// Exact byte offset within `ParsedData::data`.
    pub data_offset: usize,
}

/// A defined function body captured with exact input byte offsets and bound relocations.
#[derive(Debug, Clone)]
pub struct ParsedFuncBody {
    pub body_range: Range<usize>,
    pub ops_start: usize,
    pub direct_funcs: Range<u32>,
    pub direct_calls: Range<u32>,
    pub ref_funcs: Range<u32>,
    pub used_globals: Range<u32>,
    pub used_data: Range<u32>,
    pub used_tables: Range<u32>,
    pub used_types: Range<u32>,
    pub indirect_call_types: Range<u32>,
    pub uses_memory: bool,
    pub uses_bulk_data: bool,
    pub relocs: Vec<BodyReloc>,
}

/// A data segment in the input module with bound `reloc.DATA` entries.
#[derive(Debug, Clone)]
pub struct ParsedData {
    pub kind: ParsedDataKind,
    pub data: Vec<u8>,
    pub range: Range<usize>,
    pub data_start_in_file: usize,
    pub relocs: Vec<DataReloc>,
}

/// Kind of data segment.
#[derive(Debug, Clone)]
pub enum ParsedDataKind {
    Passive,
    Active {
        memory_index: u32,
        offset_expr: Vec<u8>,
        offset_const: Option<u32>,
    },
}

/// A parsed symbol from the `linking` custom section's symbol table.
#[derive(Debug, Clone)]
pub enum LinkingSymbol {
    Func { flags: SymbolFlags, index: u32, name: Option<String> },
    Data { flags: SymbolFlags, name: String, symbol: Option<DefinedDataSymbol> },
    Global { flags: SymbolFlags, index: u32, name: Option<String> },
    Table { flags: SymbolFlags, index: u32, name: Option<String> },
    Other,
}

/// Preserved non-linking custom section (for example `target_features`).
#[derive(Debug, Clone)]
pub struct PreservedCustomSection {
    pub name: String,
    pub data: Vec<u8>,
}

/// Linking metadata extracted from `linking` and `reloc.*` custom sections.
#[derive(Debug, Default, Clone)]
pub struct LinkingMetadata {
    pub present: bool,
    pub symbols: Vec<LinkingSymbol>,
    pub init_funcs: Vec<InitFunc>,
    pub has_code_reloc_section: bool,
    pub has_data_reloc_section: bool,
}

/// Complete parsed representation of an input WASM module ready for reachability & splitting.
#[derive(Debug, Clone)]
pub struct ParsedModule {
    pub raw: Vec<u8>,
    pub types: Vec<FuncType>,
    pub imports: Vec<ParsedImport>,
    pub num_imported_funcs: u32,
    pub num_imported_globals: u32,
    pub imported_funcs: Vec<(u32, u32)>,
    pub imported_globals: Vec<(u32, GlobalType)>,
    pub defined_func_types: Vec<u32>,
    pub defined_tables: Vec<ParsedTable>,
    pub defined_memories: Vec<MemoryType>,
    pub defined_globals: Vec<ParsedGlobal>,
    pub exports: Vec<ParsedExport>,
    pub start_func: Option<u32>,
    pub elements: Vec<ParsedElement>,
    pub bodies: Vec<ParsedFuncBody>,
    pub edges: FuncEdgeArena,
    pub data_segments: Vec<ParsedData>,
    pub split_points: Vec<SplitPoint>,
    pub has_split_points_section: bool,
    pub linking: LinkingMetadata,
    pub preserved_customs: Vec<PreservedCustomSection>,
    pub func_names: DenseNames,
    pub global_names: DenseNames,
    pub icf_redirects: Vec<(u32, u32)>,
}

impl ParsedModule {
    pub fn total_funcs(&self) -> u32 {
        self.num_imported_funcs + self.defined_func_types.len() as u32
    }

    pub fn func_type_index(&self, func_idx: u32) -> Result<u32, CliError> {
        if let Some((_, ty_idx)) = self.imported_func(func_idx) {
            return Ok(ty_idx);
        }
        if let Some(def_idx) = func_idx.checked_sub(self.num_imported_funcs) {
            if let Some(&ty_idx) = self.defined_func_types.get(def_idx as usize) {
                return Ok(ty_idx);
            }
        }
        Err(error_fmt(format_args!(
            "function index {func_idx} out of range (total functions: {})",
            self.total_funcs()
        )))
    }

    pub fn imported_func(&self, func_idx: u32) -> Option<(&ParsedImport, u32)> {
        let (import_idx, ty) = self.imported_funcs.get(func_idx as usize).copied()?;
        self.imports.get(import_idx as usize).map(|imp| (imp, ty))
    }

    pub fn imported_global(&self, global_idx: u32) -> Option<(&ParsedImport, GlobalType)> {
        let (import_idx, g) = self.imported_globals.get(global_idx as usize).copied()?;
        self.imports.get(import_idx as usize).map(|imp| (imp, g))
    }

    pub fn defined_func_offset(&self, func_idx: u32) -> Option<usize> {
        func_idx
            .checked_sub(self.num_imported_funcs)
            .map(|d| d as usize)
            .filter(|&d| d < self.bodies.len())
    }

    pub fn primary_memory_type(&self) -> Option<(bool, Option<&ParsedImport>, MemoryType)> {
        for imp in &self.imports {
            if let TypeRef::Memory(mem) = imp.ty {
                return Some((true, Some(imp), mem));
            }
        }
        self.defined_memories.first().copied().map(|m| (false, None, m))
    }

    pub fn primary_table_type(&self) -> Option<(bool, Option<&ParsedImport>, TableType)> {
        for imp in &self.imports {
            if let TypeRef::Table(tab) = imp.ty {
                return Some((true, Some(imp), tab));
            }
        }
        self.defined_tables.first().map(|t| (false, None, t.ty))
    }

    pub fn global_type(&self, global_idx: u32) -> Option<GlobalType> {
        if let Some((_, ty)) = self.imported_global(global_idx) {
            return Some(ty);
        }
        let def_idx = global_idx.checked_sub(self.num_imported_globals)? as usize;
        self.defined_globals.get(def_idx).map(|g| g.ty)
    }

    /// Resolves every `.rune_split_points` symbol to its defined function index.
    pub fn resolve_split_entries(&self) -> Result<BTreeMap<u32, SplitPoint>, CliError> {
        if !self.has_split_points_section {
            return Err(CliError::new(format!(
                "input wasm is missing the `{SPLIT_POINTS_SECTION}` custom section; compile split entry points before running `rune split`"
            )));
        }
        if !self.linking.present || !self.linking.has_code_reloc_section {
            return Err(CliError::new(
                "input wasm is missing LLVM `--emit-relocs` metadata (`linking` and `reloc.CODE` custom sections); link with `-Clink-arg=--emit-relocs`",
            ));
        }

        let mut sym_to_func: HashMap<&str, Option<(u32, SymbolFlags)>> =
            self.split_points.iter().map(|p| (p.symbol.as_str(), None)).collect();
        let mut remaining = sym_to_func.len();
        for sym in &self.linking.symbols {
            if remaining == 0 { break; }
            if let LinkingSymbol::Func { flags, index, name: Some(name) } = sym
                && let Some(slot) = sym_to_func.get_mut(name.as_str())
                && slot.is_none()
            {
                *slot = Some((*index, *flags));
                remaining -= 1;
            }
        }

        let mut resolved = BTreeMap::new();
        for point in &self.split_points {
            let Some((func_idx, flags)) = sym_to_func.get(point.symbol.as_str()).copied().flatten() else {
                return Err(error_fmt(format_args!(
                    "split-point symbol `{}` (chunk `{}`) was not found in the `linking` function symbol table",
                    point.symbol, point.logical_name
                )));
            };
            if flags.contains(SymbolFlags::UNDEFINED) || func_idx < self.num_imported_funcs {
                return Err(error_fmt(format_args!(
                    "split-point symbol `{}` (chunk `{}`) refers to an imported/undefined function (index {func_idx})",
                    point.symbol, point.logical_name
                )));
            }
            if self.defined_func_offset(func_idx).is_none() {
                return Err(error_fmt(format_args!(
                    "split-point symbol `{}` maps to out-of-range function index {func_idx}",
                    point.symbol
                )));
            }
            if let Some(existing) = resolved.insert(func_idx, point.clone()) {
                return Err(error_fmt(format_args!(
                    "split-point symbols `{}` and `{}` alias the same function index {func_idx}",
                    existing.symbol, point.symbol
                )));
            }
        }
        Ok(resolved)
    }
}

/// Parses an input WebAssembly binary including LLVM `--emit-relocs` sections.
pub fn parse_wasm_module(bytes: &[u8]) -> Result<ParsedModule, CliError> {
    parse_wasm_module_owned(bytes.to_vec())
}

/// Parses an owned WebAssembly binary without copying `bytes` into [`ParsedModule::raw`].
pub(super) fn parse_wasm_module_owned(bytes: Vec<u8>) -> Result<ParsedModule, CliError> {
    let (mut types, mut imports, mut exports) = (Vec::new(), Vec::new(), Vec::new());
    let (mut num_imported_funcs, mut num_imported_globals, mut start_func) = (0u32, 0u32, None);
    let (mut imported_funcs, mut imported_globals) = (Vec::new(), Vec::new());
    let (mut defined_func_types, mut defined_tables, mut defined_memories, mut defined_globals) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut elements, mut bodies, mut data_segments) = (Vec::new(), Vec::new(), Vec::new());
    let (mut split_point_sections, mut preserved_customs): (Vec<Vec<u8>>, Vec<_>) = (Vec::new(), Vec::new());
    let (mut edges, mut linking) = (FuncEdgeArena::default(), LinkingMetadata::default());
    let (mut name_sec_funcs, mut name_sec_globals) = (DenseNames::new(), DenseNames::new());

    let mut section_ordinal = 0u32;
    let (mut code_ord, mut data_ord) = (None, None);
    let (mut code_start, mut data_start) = (None, None);
    let mut pending_relocs: Vec<(String, u32, Vec<RelocationEntry>)> = Vec::new();

    for payload in Parser::new(0).parse_all(&bytes) {
        let payload = payload
            .map_err(|err| error_fmt(format_args!("failed to parse input wasm module: {err}")))?;
        match payload {
            Payload::Version { encoding, .. } if encoding != Encoding::Module => {
                return Err(CliError::new("expected a core WebAssembly module, not a WebAssembly component"));
            }
            Payload::TypeSection(reader) => {
                section_ordinal += 1;
                for ty in reader.into_iter_err_on_gc_types() {
                    types.push(ty.map_err(|e| error_fmt(format_args!("invalid type: {e}")))?);
                }
            }
            Payload::ImportSection(reader) => {
                section_ordinal += 1;
                for imp in reader {
                    let imp = imp.map_err(|e| error_fmt(format_args!("invalid import: {e}")))?;
                    let import_idx = imports.len() as u32;
                    match imp.ty {
                        TypeRef::Func(ty) => { num_imported_funcs += 1; imported_funcs.push((import_idx, ty)); }
                        TypeRef::Global(g) => { num_imported_globals += 1; imported_globals.push((import_idx, g)); }
                        _ => {}
                    }
                    imports.push(ParsedImport {
                        module: imp.module.to_string(),
                        name: imp.name.to_string(),
                        ty: imp.ty,
                    });
                }
            }
            Payload::FunctionSection(reader) => {
                section_ordinal += 1;
                for ty_idx in reader {
                    defined_func_types.push(ty_idx.map_err(|e| error_fmt(format_args!("invalid func: {e}")))?);
                }
            }
            Payload::TableSection(reader) => {
                section_ordinal += 1;
                for table in reader {
                    let table = table.map_err(|e| error_fmt(format_args!("invalid table: {e}")))?;
                    let init_expr = match table.init {
                        TableInit::RefNull => None,
                        TableInit::Expr(e) => Some(bytes[e.get_binary_reader().range()].to_vec()),
                    };
                    defined_tables.push(ParsedTable { ty: table.ty, init_expr });
                }
            }
            Payload::MemorySection(reader) => {
                section_ordinal += 1;
                for mem in reader {
                    defined_memories.push(mem.map_err(|e| error_fmt(format_args!("invalid memory: {e}")))?);
                }
            }
            Payload::TagSection(_) | Payload::DataCountSection { .. } => section_ordinal += 1,
            Payload::GlobalSection(reader) => {
                section_ordinal += 1;
                for global in reader {
                    let global = global.map_err(|e| error_fmt(format_args!("invalid global: {e}")))?;
                    let init_expr_range = global.init_expr.get_binary_reader().range();
                    let init_funcs = scan_const_expr_funcs(&global.init_expr)?;
                    defined_globals.push(ParsedGlobal { ty: global.ty, init_expr_range, init_funcs });
                }
            }
            Payload::ExportSection(reader) => {
                section_ordinal += 1;
                for exp in reader {
                    let Export { name, kind, index } =
                        exp.map_err(|e| error_fmt(format_args!("invalid export: {e}")))?;
                    exports.push(ParsedExport { name: name.to_string(), kind, index });
                }
            }
            Payload::StartSection { func, .. } => {
                section_ordinal += 1;
                start_func = Some(func);
            }
            Payload::ElementSection(reader) => {
                section_ordinal += 1;
                for elem in reader {
                    let elem = elem.map_err(|e| error_fmt(format_args!("invalid elem: {e}")))?;
                    let kind = match elem.kind {
                        ElementKind::Passive => ParsedElementKind::Passive,
                        ElementKind::Declared => ParsedElementKind::Declared,
                        ElementKind::Active { table_index, offset_expr } => {
                            ParsedElementKind::Active {
                                table_index: table_index.unwrap_or(0),
                                offset_const: eval_const_i32(
                                    &bytes, offset_expr.get_binary_reader().range(),
                                    num_imported_globals, &defined_globals,
                                )?,
                            }
                        }
                    };
                    let mut funcs = Vec::new();
                    match elem.items {
                        ElementItems::Functions(r) => for f in r {
                            funcs.push(ParsedElemItem::Func(f.map_err(|e| error_fmt(format_args!("invalid elem: {e}")))?));
                        },
                        ElementItems::Expressions(_, r) => for expr in r {
                            let expr = expr.map_err(|e| error_fmt(format_args!("invalid elem: {e}")))?;
                            funcs.push(eval_const_func_expr(&bytes, expr.get_binary_reader().range(), num_imported_globals, &defined_globals, 0)?);
                        },
                    }
                    elements.push(ParsedElement { kind, funcs });
                }
            }
            Payload::CodeSectionStart { range, .. } => {
                code_ord = Some(section_ordinal);
                section_ordinal += 1;
                code_start = Some(range.start);
            }
            Payload::CodeSectionEntry(body) => bodies.push(parse_func_body(&body, &mut edges)?),
            Payload::DataSection(reader) => {
                data_ord = Some(section_ordinal);
                section_ordinal += 1;
                data_start = Some(reader.range().start);
                for seg in reader {
                    let seg = seg.map_err(|e| error_fmt(format_args!("invalid data: {e}")))?;
                    let kind = match seg.kind {
                        DataKind::Passive => ParsedDataKind::Passive,
                        DataKind::Active { memory_index, offset_expr } => {
                            let range = offset_expr.get_binary_reader().range();
                            ParsedDataKind::Active {
                                memory_index,
                                offset_expr: bytes[range.clone()].to_vec(),
                                offset_const: eval_const_i32(
                                    &bytes, range, num_imported_globals, &defined_globals,
                                )?,
                            }
                        }
                    };
                    let data_start_in_file = seg.range.end.saturating_sub(seg.data.len());
                    data_segments.push(ParsedData {
                        kind,
                        data: seg.data.to_vec(),
                        range: seg.range,
                        data_start_in_file,
                        relocs: Vec::new(),
                    });
                }
            }
            Payload::CustomSection(custom) => {
                section_ordinal += 1;
                let name = custom.name();
                if name == SPLIT_POINTS_SECTION {
                    split_point_sections.push(custom.data().to_vec());
                } else if name != BUILD_ID_SECTION {
                    match custom.as_known() {
                        KnownCustom::Linking(reader) => parse_linking(reader, &mut linking)?,
                        KnownCustom::Name(reader) => {
                            name_sec_funcs.ensure_limit(num_imported_funcs as usize + defined_func_types.len());
                            name_sec_globals.ensure_limit(num_imported_globals as usize + defined_globals.len());
                            crate::split::names::parse_names(reader, &mut name_sec_funcs, &mut name_sec_globals)?;
                        }
                        KnownCustom::Reloc(reader) => {
                            let target = reader.section_index();
                            let mut entries = Vec::new();
                            for entry in reader.entries() {
                                entries.push(entry.map_err(|e| {
                                    error_fmt(format_args!("invalid `{name}` reloc: {e}"))
                                })?);
                            }
                            pending_relocs.push((name.to_string(), target, entries));
                        }
                        _ if name == "target_features"
                            || name == "__wasm_bindgen_unstable"
                            || name.starts_with("__wasm_bindgen_") =>
                        {
                            preserved_customs.push(PreservedCustomSection {
                                name: name.to_string(),
                                data: custom.data().to_vec(),
                            });
                        }
                        _ => {}
                    }
                }
            }
            Payload::End(_) => break,
            _ => {}
        }
    }

    let has_split_points_section = !split_point_sections.is_empty();
    let split_points = if has_split_points_section {
        let slices: Vec<&[u8]> = split_point_sections.iter().map(Vec::as_slice).collect();
        parse_split_point_sections(&slices)?
    } else {
        Vec::new()
    };

    attach_relocs(
        &pending_relocs,
        code_ord,
        data_ord,
        code_start,
        data_start,
        &mut linking,
        &mut bodies,
        &mut data_segments,
    )?;
    let (mut func_names, mut global_names) = collect_symbol_names(
        &linking, &exports,
        num_imported_funcs as usize + defined_func_types.len(),
        num_imported_globals as usize + defined_globals.len(),
    );
    func_names.merge_missing(name_sec_funcs);
    global_names.merge_missing(name_sec_globals);

    Ok(ParsedModule {
        raw: bytes, types, imports, num_imported_funcs, num_imported_globals,
        imported_funcs, imported_globals,
        defined_func_types, defined_tables, defined_memories, defined_globals, exports, start_func,
        elements, bodies, edges, data_segments, split_points, has_split_points_section, linking,
        preserved_customs, func_names, global_names, icf_redirects: Vec::new(),
    })
}

fn parse_linking(
    reader: wasmparser::LinkingSectionReader<'_>,
    linking: &mut LinkingMetadata,
) -> Result<(), CliError> {
    linking.present = true;
    for sub in reader {
        match sub.map_err(|e| error_fmt(format_args!("invalid `linking` section: {e}")))? {
            Linking::SymbolTable(syms) => {
                for sym in syms {
                    let sym = sym.map_err(|e| error_fmt(format_args!("invalid symbol: {e}")))?;
                    linking.symbols.push(match sym {
                        SymbolInfo::Func { flags, index, name } => {
                            LinkingSymbol::Func { flags, index, name: name.map(str::to_string) }
                        }
                        SymbolInfo::Data { flags, name, symbol } => {
                            LinkingSymbol::Data { flags, name: name.to_string(), symbol }
                        }
                        SymbolInfo::Global { flags, index, name } => {
                            LinkingSymbol::Global { flags, index, name: name.map(str::to_string) }
                        }
                        SymbolInfo::Table { flags, index, name } => {
                            LinkingSymbol::Table { flags, index, name: name.map(str::to_string) }
                        }
                        _ => LinkingSymbol::Other,
                    });
                }
            }
            Linking::InitFuncs(inits) => {
                for init in inits {
                    linking.init_funcs.push(
                        init.map_err(|e| error_fmt(format_args!("invalid init func: {e}")))?,
                    );
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn attach_reloc_entries<T>(
    sec: &str, target: &str, entries: &[RelocationEntry], start: Option<usize>, items: &mut [T],
    bounds: impl Fn(&T) -> Range<usize>, push: impl Fn(&mut T, RelocationEntry, usize),
) -> Result<(), CliError> {
    let Some(base) = start else {
        return entries.first().map_or(Ok(()), |e| Err(unmapped_reloc(sec, e, target)));
    };
    // `items` are parsed sequentially from one Wasm section, so `bounds` are sorted and disjoint.
    let mut cur = 0usize;
    for &entry in entries {
        let file_off = base.checked_add(entry.offset as usize).ok_or_else(|| {
            error_fmt(format_args!("`{sec}` {:?} offset {} overflows section start {base}", entry.ty, entry.offset))
        })?;
        while cur < items.len() && bounds(&items[cur]).end <= file_off { cur += 1; }
        if cur >= items.len() || file_off < bounds(&items[cur]).start {
            cur = items.partition_point(|it| bounds(it).end <= file_off);
        }
        let item = items.get_mut(cur).filter(|it| bounds(it).contains(&file_off))
            .ok_or_else(|| unmapped_reloc(sec, &entry, target))?;
        let range = bounds(item);
        let (rel_off, extent) = (file_off - range.start, entry.ty.extent());
        if rel_off.checked_add(extent).is_none_or(|e| e > range.len()) {
            return Err(error_fmt(format_args!(
                "`{sec}` {:?} at offset {} (width {extent}) exceeds {target} length {}",
                entry.ty, entry.offset, range.len()
            )));
        }
        push(item, entry, rel_off);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn attach_relocs(
    pending: &[(String, u32, Vec<RelocationEntry>)],
    code_ord: Option<u32>,
    data_ord: Option<u32>,
    code_start: Option<usize>,
    data_start: Option<usize>,
    linking: &mut LinkingMetadata,
    bodies: &mut [ParsedFuncBody],
    data_segments: &mut [ParsedData],
) -> Result<(), CliError> {
    for (name, target_sec, entries) in pending {
        if name == "reloc.CODE" || code_ord == Some(*target_sec) {
            linking.has_code_reloc_section = true;
            attach_reloc_entries("reloc.CODE", "function body", entries, code_start, bodies,
                |b| b.body_range.clone(), |b, entry, body_offset| b.relocs.push(BodyReloc { entry, body_offset }))?;
        } else if name == "reloc.DATA" || data_ord == Some(*target_sec) {
            linking.has_data_reloc_section = true;
            attach_reloc_entries("reloc.DATA", "data segment payload", entries, data_start, data_segments,
                |s| s.data_start_in_file..s.data_start_in_file + s.data.len(),
                |s, entry, data_offset| s.relocs.push(DataReloc { entry, data_offset }))?;
        }
    }
    Ok(())
}

fn unmapped_reloc(section: &str, entry: &RelocationEntry, target: &str) -> CliError {
    let (ty, off) = (entry.ty, entry.offset);
    error_fmt(format_args!("`{section}` {ty:?} at offset {off} falls outside any {target}"))
}

fn eval_const_func_expr(
    bytes: &[u8], range: Range<usize>, num_imported_globals: u32, defined_globals: &[ParsedGlobal], depth: u8,
) -> Result<ParsedElemItem, CliError> {
    if depth > 4 { return Ok(ParsedElemItem::Other); }
    let mut result: Option<ParsedElemItem> = None;
    for op in OperatorsReader::new(BinaryReader::new(&bytes[range.clone()], range.start)) {
        let val = match op.map_err(|e| error_fmt(format_args!("invalid elem expr: {e}")))? {
            Operator::RefFunc { function_index } => ParsedElemItem::Func(function_index),
            Operator::RefNull { .. } => ParsedElemItem::Null,
            Operator::GlobalGet { global_index } => {
                let Some(g) = global_index.checked_sub(num_imported_globals).and_then(|i| defined_globals.get(i as usize)) else { return Ok(ParsedElemItem::Other); };
                if g.ty.mutable { return Ok(ParsedElemItem::Other); }
                eval_const_func_expr(bytes, g.init_expr_range.clone(), num_imported_globals, defined_globals, depth + 1)?
            }
            Operator::End => break,
            _ => return Ok(ParsedElemItem::Other),
        };
        if result.replace(val).is_some() { return Ok(ParsedElemItem::Other); }
    }
    Ok(result.unwrap_or(ParsedElemItem::Other))
}

fn scan_const_expr_funcs(expr: &ConstExpr<'_>) -> Result<Vec<u32>, CliError> {
    let mut funcs = Vec::new();
    for op in expr.get_operators_reader() {
        if let Operator::RefFunc { function_index } =
            op.map_err(|e| error_fmt(format_args!("invalid const expr: {e}")))?
        {
            funcs.push(function_index);
        }
    }
    Ok(funcs)
}

fn eval_const_i32(
    bytes: &[u8], range: Range<usize>, num_imported_globals: u32, defined_globals: &[ParsedGlobal],
) -> Result<Option<u32>, CliError> {
    Ok(eval_const_i32_depth(bytes, range, num_imported_globals, defined_globals, 0)?
        .and_then(|v| u32::try_from(v).ok()))
}

fn eval_const_i32_depth(
    bytes: &[u8], range: Range<usize>, num_imported_globals: u32, defined_globals: &[ParsedGlobal], depth: u8,
) -> Result<Option<i32>, CliError> {
    if depth > 4 { return Ok(None); }
    let mut stack = Vec::with_capacity(4);
    for op in OperatorsReader::new(BinaryReader::new(&bytes[range.clone()], range.start)) {
        match op.map_err(|e| error_fmt(format_args!("invalid offset expr: {e}")))? {
            Operator::I32Const { value } => stack.push(value),
            Operator::GlobalGet { global_index } => {
                let Some(g) = global_index.checked_sub(num_imported_globals).and_then(|i| defined_globals.get(i as usize)) else { return Ok(None); };
                if g.ty.mutable || g.ty.content_type != ValType::I32 { return Ok(None); }
                let Some(v) = eval_const_i32_depth(bytes, g.init_expr_range.clone(), num_imported_globals, defined_globals, depth + 1)? else { return Ok(None); };
                stack.push(v);
            }
            op @ (Operator::I32Add | Operator::I32Sub | Operator::I32Mul) => {
                let (Some(rhs), Some(lhs)) = (stack.pop(), stack.pop()) else { return Ok(None); };
                stack.push(match op {
                    Operator::I32Add => lhs.wrapping_add(rhs),
                    Operator::I32Sub => lhs.wrapping_sub(rhs),
                    Operator::I32Mul => lhs.wrapping_mul(rhs),
                    _ => unreachable!(),
                });
            }
            Operator::End => break,
            _ => return Ok(None),
        }
    }
    Ok((stack.len() == 1).then(|| stack[0]))
}

fn parse_func_body(body: &FunctionBody<'_>, edges: &mut FuncEdgeArena) -> Result<ParsedFuncBody, CliError> {
    let body_range = body.range();
    let ops_start = body
        .get_binary_reader_for_operators()
        .map_err(|e| error_fmt(format_args!("invalid function locals: {e}")))?
        .original_position();

    let edge_starts = edges.lens();
    let (mut uses_memory, mut uses_bulk_data) = (false, false);

    let ops = body
        .get_operators_reader()
        .map_err(|e| error_fmt(format_args!("invalid function body: {e}")))?;
    for op in ops {
        let op = op.map_err(|e| error_fmt(format_args!("invalid wasm operator: {e}")))?;
        match op {
            Operator::Call { function_index } | Operator::ReturnCall { function_index } => {
                edges.direct_funcs.push(function_index);
                edges.direct_calls.push(function_index);
            }
            Operator::RefFunc { function_index } => {
                edges.direct_funcs.push(function_index);
                edges.ref_funcs.push(function_index);
            }
            Operator::CallIndirect { type_index, table_index }
            | Operator::ReturnCallIndirect { type_index, table_index } => {
                edges.used_types.push(type_index);
                edges.indirect_call_types.push(type_index);
                edges.used_tables.push(table_index);
            }
            Operator::Block { blockty } | Operator::Loop { blockty } | Operator::If { blockty } => {
                if let BlockType::FuncType(ty_idx) = blockty {
                    edges.used_types.push(ty_idx);
                }
            }
            Operator::GlobalGet { global_index } | Operator::GlobalSet { global_index } => {
                edges.used_globals.push(global_index);
            }
            Operator::MemoryInit { data_index, .. } => {
                edges.used_data.push(data_index);
                uses_memory = true;
                uses_bulk_data = true;
            }
            Operator::DataDrop { data_index } => {
                edges.used_data.push(data_index);
                uses_bulk_data = true;
            }
            Operator::TableGet { table }
            | Operator::TableSet { table }
            | Operator::TableGrow { table }
            | Operator::TableSize { table }
            | Operator::TableFill { table }
            | Operator::TableInit { table, .. } => edges.used_tables.push(table),
            Operator::TableCopy { dst_table, src_table } => {
                edges.used_tables.extend([dst_table, src_table]);
            }
            Operator::I32Load { .. } | Operator::I64Load { .. } | Operator::F32Load { .. }
            | Operator::F64Load { .. } | Operator::I32Load8S { .. } | Operator::I32Load8U { .. }
            | Operator::I32Load16S { .. } | Operator::I32Load16U { .. } | Operator::I64Load8S { .. }
            | Operator::I64Load8U { .. } | Operator::I64Load16S { .. } | Operator::I64Load16U { .. }
            | Operator::I64Load32S { .. } | Operator::I64Load32U { .. } | Operator::I32Store { .. }
            | Operator::I64Store { .. } | Operator::F32Store { .. } | Operator::F64Store { .. }
            | Operator::I32Store8 { .. } | Operator::I32Store16 { .. } | Operator::I64Store8 { .. }
            | Operator::I64Store16 { .. } | Operator::I64Store32 { .. }
            | Operator::MemorySize { .. } | Operator::MemoryGrow { .. }
            | Operator::MemoryCopy { .. } | Operator::MemoryFill { .. }
            | Operator::V128Load { .. } | Operator::V128Store { .. } => uses_memory = true,
            _ => {}
        }
    }

    let [direct_funcs, direct_calls, ref_funcs, used_globals, used_data, used_tables, used_types, indirect_call_types] =
        edges.spans_since(edge_starts);
    Ok(ParsedFuncBody {
        body_range, ops_start, direct_funcs, direct_calls, ref_funcs, used_globals, used_data,
        used_tables, used_types, indirect_call_types, uses_memory, uses_bulk_data,
        relocs: Vec::new(),
    })
}