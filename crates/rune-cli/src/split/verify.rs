//! Post-optimization cross-module linkage and active `Table(0)` verification for `--finalize-manifest`.

use std::collections::BTreeMap;

use wasmparser::{
    ElementKind, Encoding, ExternalKind, FuncType, GlobalType, MemoryType, Parser, Payload,
    TableType, TagType, TypeRef,
};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::{
    MAIN_IMPORT_MODULE, MAIN_MODULE_NAME, SHARED_CHUNK_NAME, SHARED_IMPORT_MODULE,
};
use crate::split::reloc::{ParsedElemItem, ParsedGlobal, eval_const_i32, parse_elem_items};

const INDIRECT_TABLE_NAME: &str = "__indirect_function_table";

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExternalType {
    Func(FuncType),
    Table(TableType),
    Memory(MemoryType),
    Global(GlobalType),
    Tag(FuncType),
}

impl ExternalType {
    fn kind_name(&self) -> &'static str {
        match self {
            Self::Func(_) => "function",
            Self::Table(_) => "table",
            Self::Memory(_) => "memory",
            Self::Global(_) => "global",
            Self::Tag(_) => "tag",
        }
    }
}

struct BridgeImport {
    module: String,
    name: String,
    ty: ExternalType,
    table_idx: Option<u32>,
}

struct ExportEntry {
    ty: ExternalType,
    table_idx: Option<u32>,
}

struct ActiveElem {
    table_index: u32,
    offset_const: u32,
    funcs: Vec<ParsedElemItem>,
}

struct ModuleSummary {
    bridge_imports: Vec<BridgeImport>,
    exports: BTreeMap<String, ExportEntry>,
    active_elems: Vec<ActiveElem>,
}

/// Verifies cross-module import/export compatibility, declared `split_points` exports, and
/// non-colliding active `__indirect_function_table` writes across `main`, `shared`, and chunks.
pub(crate) fn verify_split_module_set(
    main_bytes: &[u8],
    shared: Option<&[u8]>,
    chunks: &[(&str, &[u8], &[String])],
) -> Result<(), CliError> {
    let main = parse_module_summary(main_bytes, MAIN_MODULE_NAME)?;
    let shared_summary = match shared {
        Some(bytes) => Some(parse_module_summary(bytes, SHARED_CHUNK_NAME)?),
        None => None,
    };

    if let Some(ref sh) = shared_summary {
        verify_bridge_imports(SHARED_CHUNK_NAME, sh, &main, None)?;
    }
    let mut parsed_chunks = Vec::with_capacity(chunks.len());
    for &(name, bytes, split_points) in chunks {
        let summary = parse_module_summary(bytes, name)?;
        verify_bridge_imports(name, &summary, &main, shared_summary.as_ref())?;
        for sym in split_points {
            match summary.exports.get(sym.as_str()) {
                Some(entry) if matches!(entry.ty, ExternalType::Func(_)) => {}
                Some(entry) => {
                    return Err(error_fmt(format_args!(
                        "chunk `{name}` split-point export `{sym}` has kind {}, expected function",
                        entry.ty.kind_name()
                    )));
                }
                None => {
                    return Err(error_fmt(format_args!(
                        "chunk `{name}` is missing declared split-point function export `{sym}`"
                    )));
                }
            }
        }
        parsed_chunks.push((name, summary));
    }

    verify_active_table_slots(&main, shared_summary.as_ref(), &parsed_chunks)
}

fn verify_bridge_imports(
    importer_label: &str,
    importer: &ModuleSummary,
    main: &ModuleSummary,
    shared: Option<&ModuleSummary>,
) -> Result<(), CliError> {
    for imp in &importer.bridge_imports {
        let (provider_label, provider) = if imp.module == MAIN_IMPORT_MODULE {
            (MAIN_MODULE_NAME, main)
        } else if imp.module == SHARED_IMPORT_MODULE {
            let Some(sh) = shared else {
                return Err(error_fmt(format_args!(
                    "`{importer_label}` imports `{}::{}` but no `{SHARED_CHUNK_NAME}` module is present",
                    imp.module, imp.name
                )));
            };
            (SHARED_CHUNK_NAME, sh)
        } else {
            continue;
        };
        let Some(exported) = provider.exports.get(&imp.name) else {
            return Err(error_fmt(format_args!(
                "`{importer_label}` imports `{}::{}` ({}), which is missing from `{provider_label}` exports",
                imp.module, imp.name, imp.ty.kind_name()
            )));
        };
        verify_type_compatible(importer_label, provider_label, &imp.module, &imp.name, &imp.ty, &exported.ty)?;
    }
    Ok(())
}

fn verify_type_compatible(
    importer: &str,
    provider: &str,
    imp_mod: &str,
    imp_name: &str,
    expected: &ExternalType,
    actual: &ExternalType,
) -> Result<(), CliError> {
    let ok = match (expected, actual) {
        (ExternalType::Func(a), ExternalType::Func(b)) => a == b,
        (ExternalType::Global(a), ExternalType::Global(b)) => a == b,
        (ExternalType::Tag(a), ExternalType::Tag(b)) => a == b,
        (ExternalType::Memory(imp), ExternalType::Memory(exp)) => {
            imp.memory64 == exp.memory64
                && imp.shared == exp.shared
                && imp.page_size_log2 == exp.page_size_log2
                && exp.initial >= imp.initial
                && imp.maximum.is_none_or(|imax| exp.maximum.is_some_and(|emax| emax <= imax))
        }
        (ExternalType::Table(imp), ExternalType::Table(exp)) => {
            imp.element_type == exp.element_type
                && imp.table64 == exp.table64
                && imp.shared == exp.shared
                && exp.initial >= imp.initial
                && imp.maximum.is_none_or(|imax| exp.maximum.is_some_and(|emax| emax <= imax))
        }
        _ => false,
    };
    if !ok {
        return Err(error_fmt(format_args!(
            "`{importer}` import `{imp_mod}::{imp_name}` ({:?}) does not match `{provider}` export ({:?})",
            expected, actual
        )));
    }
    Ok(())
}

fn verify_active_table_slots(
    main: &ModuleSummary,
    shared: Option<&ModuleSummary>,
    chunks: &[(&str, ModuleSummary)],
) -> Result<(), CliError> {
    let main_table = main.exports.get(INDIRECT_TABLE_NAME).and_then(|e| match (&e.ty, e.table_idx) {
        (ExternalType::Table(tt), Some(idx)) => Some((*tt, idx)),
        _ => None,
    });
    let mut live_owners: BTreeMap<u32, &str> = BTreeMap::new();
    let mut chunk_null_writes: BTreeMap<u32, &str> = BTreeMap::new();

    if let Some((main_tt, main_tab_idx)) = main_table {
        for (slot, is_non_null) in
            collect_table_writes(main, &[main_tab_idx], Some(main_tt.initial), MAIN_MODULE_NAME)?
        {
            if is_non_null {
                live_owners.insert(slot, MAIN_MODULE_NAME);
            }
        }
    }

    let initial = main_table.map(|(tt, _)| tt.initial);
    let lazy_modules = shared
        .into_iter()
        .map(|sh| (SHARED_CHUNK_NAME, sh))
        .chain(chunks.iter().map(|(name, summary)| (*name, summary)));
    for (label, summary) in lazy_modules {
        let table_indices = imported_indirect_table_indices(summary);
        if table_indices.is_empty() {
            continue;
        }
        for (slot, is_non_null) in collect_table_writes(summary, &table_indices, initial, label)? {
            if let Some(&prev) = live_owners.get(&slot) {
                return Err(error_fmt(format_args!(
                    "active table slot {slot} in `{label}` collides with `{prev}`"
                )));
            }
            if is_non_null {
                if let Some(&prev) = chunk_null_writes.get(&slot) {
                    return Err(error_fmt(format_args!(
                        "active table slot {slot} in `{label}` collides with null write in `{prev}`"
                    )));
                }
                live_owners.insert(slot, label);
            } else {
                chunk_null_writes.entry(slot).or_insert(label);
            }
        }
    }
    Ok(())
}

fn imported_indirect_table_indices(summary: &ModuleSummary) -> Vec<u32> {
    summary
        .bridge_imports
        .iter()
        .filter_map(|imp| {
            (imp.module == MAIN_IMPORT_MODULE && imp.name == INDIRECT_TABLE_NAME)
                .then_some(imp.table_idx)
                .flatten()
        })
        .collect()
}

fn collect_table_writes(
    summary: &ModuleSummary,
    table_indices: &[u32],
    table_initial: Option<u64>,
    label: &str,
) -> Result<BTreeMap<u32, bool>, CliError> {
    let mut writes = BTreeMap::new();
    for elem in &summary.active_elems {
        if !table_indices.contains(&elem.table_index) {
            continue;
        }
        for (i, item) in elem.funcs.iter().enumerate() {
            let slot = u32::try_from(i)
                .ok()
                .and_then(|n| elem.offset_const.checked_add(n))
                .ok_or_else(|| {
                    error_fmt(format_args!(
                        "active element slot overflow at base {} + {i} in `{label}`",
                        elem.offset_const
                    ))
                })?;
            if let Some(initial) = table_initial && u64::from(slot) >= initial {
                return Err(error_fmt(format_args!(
                    "active table slot {slot} in `{label}` exceeds `{MAIN_MODULE_NAME}` table initial size {initial}"
                )));
            }
            writes.insert(slot, !matches!(item, ParsedElemItem::Null));
        }
    }
    Ok(writes)
}

fn parse_module_summary(bytes: &[u8], label: &str) -> Result<ModuleSummary, CliError> {
    let mut types: Vec<FuncType> = Vec::new();
    let mut func_types: Vec<u32> = Vec::new();
    let mut table_types: Vec<TableType> = Vec::new();
    let mut memory_types: Vec<MemoryType> = Vec::new();
    let mut global_types: Vec<GlobalType> = Vec::new();
    let mut tag_types: Vec<TagType> = Vec::new();
    let mut num_imported_globals = 0u32;
    let mut defined_globals: Vec<ParsedGlobal> = Vec::new();
    let mut bridge_imports = Vec::new();
    let mut exports = BTreeMap::new();
    let mut active_elems = Vec::new();

    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload
            .map_err(|err| error_fmt(format_args!("failed to parse `{label}`: {err}")))?;
        match payload {
            Payload::Version { encoding, .. } if encoding != Encoding::Module => {
                return Err(error_fmt(format_args!("`{label}` is not a core WebAssembly module")));
            }
            Payload::TypeSection(reader) => {
                for ty in reader.into_iter_err_on_gc_types() {
                    types.push(ty.map_err(|e| error_fmt(format_args!("invalid type in `{label}`: {e}")))?);
                }
            }
            Payload::ImportSection(reader) => {
                for imp in reader {
                    let imp = imp.map_err(|e| error_fmt(format_args!("invalid import in `{label}`: {e}")))?;
                    let is_bridge = imp.module == MAIN_IMPORT_MODULE || imp.module == SHARED_IMPORT_MODULE;
                    let (ext_ty, table_idx) = match imp.ty {
                        TypeRef::Func(ty_idx) => {
                            func_types.push(ty_idx);
                            (ExternalType::Func(resolve_type(&types, ty_idx, label)?), None)
                        }
                        TypeRef::Table(tt) => {
                            let idx = table_types.len() as u32;
                            table_types.push(tt);
                            (ExternalType::Table(tt), Some(idx))
                        }
                        TypeRef::Memory(mt) => {
                            memory_types.push(mt);
                            (ExternalType::Memory(mt), None)
                        }
                        TypeRef::Global(gt) => {
                            num_imported_globals += 1;
                            global_types.push(gt);
                            (ExternalType::Global(gt), None)
                        }
                        TypeRef::Tag(tag) => {
                            tag_types.push(tag);
                            (ExternalType::Tag(resolve_type(&types, tag.func_type_idx, label)?), None)
                        }
                    };
                    if is_bridge {
                        bridge_imports.push(BridgeImport {
                            module: imp.module.to_string(),
                            name: imp.name.to_string(),
                            ty: ext_ty,
                            table_idx,
                        });
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                for ty_idx in reader {
                    func_types.push(ty_idx.map_err(|e| error_fmt(format_args!("invalid func in `{label}`: {e}")))?);
                }
            }
            Payload::TableSection(reader) => {
                for table in reader {
                    let table = table.map_err(|e| error_fmt(format_args!("invalid table in `{label}`: {e}")))?;
                    table_types.push(table.ty);
                }
            }
            Payload::MemorySection(reader) => {
                for mem in reader {
                    memory_types.push(mem.map_err(|e| error_fmt(format_args!("invalid memory in `{label}`: {e}")))?);
                }
            }
            Payload::TagSection(reader) => {
                for tag in reader {
                    tag_types.push(tag.map_err(|e| error_fmt(format_args!("invalid tag in `{label}`: {e}")))?);
                }
            }
            Payload::GlobalSection(reader) => {
                for g in reader {
                    let g = g.map_err(|e| error_fmt(format_args!("invalid global in `{label}`: {e}")))?;
                    global_types.push(g.ty);
                    defined_globals.push(ParsedGlobal {
                        ty: g.ty,
                        init_expr_range: g.init_expr.get_binary_reader().range(),
                        init_funcs: Vec::new(),
                    });
                }
            }
            Payload::ExportSection(reader) => {
                for exp in reader {
                    let exp = exp.map_err(|e| error_fmt(format_args!("invalid export in `{label}`: {e}")))?;
                    let (ty, table_idx) = match exp.kind {
                        ExternalKind::Func => {
                            let ty_idx = *func_types.get(exp.index as usize).ok_or_else(|| {
                                error_fmt(format_args!("export `{}` func index {} out of range in `{label}`", exp.name, exp.index))
                            })?;
                            (ExternalType::Func(resolve_type(&types, ty_idx, label)?), None)
                        }
                        ExternalKind::Table => {
                            let tt = *table_types.get(exp.index as usize).ok_or_else(|| {
                                error_fmt(format_args!("export `{}` table index {} out of range in `{label}`", exp.name, exp.index))
                            })?;
                            (ExternalType::Table(tt), Some(exp.index))
                        }
                        ExternalKind::Memory => {
                            let mt = *memory_types.get(exp.index as usize).ok_or_else(|| {
                                error_fmt(format_args!("export `{}` memory index {} out of range in `{label}`", exp.name, exp.index))
                            })?;
                            (ExternalType::Memory(mt), None)
                        }
                        ExternalKind::Global => {
                            let gt = *global_types.get(exp.index as usize).ok_or_else(|| {
                                error_fmt(format_args!("export `{}` global index {} out of range in `{label}`", exp.name, exp.index))
                            })?;
                            (ExternalType::Global(gt), None)
                        }
                        ExternalKind::Tag => {
                            let tag = *tag_types.get(exp.index as usize).ok_or_else(|| {
                                error_fmt(format_args!("export `{}` tag index {} out of range in `{label}`", exp.name, exp.index))
                            })?;
                            (ExternalType::Tag(resolve_type(&types, tag.func_type_idx, label)?), None)
                        }
                    };
                    exports.insert(exp.name.to_string(), ExportEntry { ty, table_idx });
                }
            }
            Payload::ElementSection(reader) => {
                for elem in reader {
                    let elem = elem.map_err(|e| error_fmt(format_args!("invalid elem in `{label}`: {e}")))?;
                    let ElementKind::Active { table_index, offset_expr } = elem.kind else {
                        continue;
                    };
                    let Some(offset_const) = eval_const_i32(
                        bytes,
                        offset_expr.get_binary_reader().range(),
                        num_imported_globals,
                        &defined_globals,
                    )?
                    else {
                        continue;
                    };
                    active_elems.push(ActiveElem {
                        table_index: table_index.unwrap_or(0),
                        offset_const,
                        funcs: parse_elem_items(elem.items)?,
                    });
                }
            }
            Payload::End(_) => break,
            _ => {}
        }
    }

    Ok(ModuleSummary { bridge_imports, exports, active_elems })
}

fn resolve_type(types: &[FuncType], idx: u32, label: &str) -> Result<FuncType, CliError> {
    types
        .get(idx as usize)
        .cloned()
        .ok_or_else(|| error_fmt(format_args!("type index {idx} out of range in `{label}`")))
}
