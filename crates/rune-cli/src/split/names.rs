//! Input `name` custom-section fallback parsing and `--pre-opt` remapped `name` section emission.

use std::collections::BTreeMap;

use wasmparser::{Name, NameSectionReader};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::dense::DenseMap;
use crate::split::graph::Owner;
use crate::split::patch::{write_custom_section, write_str, write_uleb128_u32};
use crate::split::plan::ModulePlan;
use crate::split::reloc::ParsedModule;

/// Prefix applied to split-dispatch trampoline function names in emitted `name` sections so
/// symbol-ownership checks never confuse a main-side trampoline with an owned chunk body.
pub const TRAMPOLINE_NAME_PREFIX: &str = "__rune_split_trampoline_";

/// Prefix applied to main-side forwarding wrapper thunk names in emitted `name` sections.
pub const WRAPPER_NAME_PREFIX: &str = "__rune_split_wrap_";

/// Reads function names from an optional input WASM `name` custom section (subsection `1`).
pub fn parse_func_names(
    reader: NameSectionReader<'_>,
    out: &mut BTreeMap<u32, String>,
) -> Result<(), CliError> {
    parse_names(reader, out, &mut BTreeMap::new())
}

/// Reads function (subsection `1`) and global (subsection `7`) names from an optional input WASM
/// `name` custom section.
pub fn parse_names(
    reader: NameSectionReader<'_>,
    out_funcs: &mut BTreeMap<u32, String>,
    out_globals: &mut BTreeMap<u32, String>,
) -> Result<(), CliError> {
    for sub in reader {
        let sub = sub.map_err(|e| error_fmt(format_args!("invalid `name` section: {e}")))?;
        match sub {
            Name::Function(map) => {
                for naming in map {
                    let naming = naming
                        .map_err(|e| error_fmt(format_args!("invalid function name: {e}")))?;
                    out_funcs.entry(naming.index).or_insert_with(|| naming.name.to_string());
                }
            }
            Name::Global(map) => {
                for naming in map {
                    let naming =
                        naming.map_err(|e| error_fmt(format_args!("invalid global name: {e}")))?;
                    out_globals.entry(naming.index).or_insert_with(|| naming.name.to_string());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn write_name_map_subsection(id: u8, entries: &BTreeMap<u32, String>, payload: &mut Vec<u8>) {
    if entries.is_empty() {
        return;
    }
    let mut sub_body = Vec::new();
    write_uleb128_u32(entries.len() as u32, &mut sub_body);
    for (idx, name) in entries {
        write_uleb128_u32(*idx, &mut sub_body);
        write_str(name, &mut sub_body);
    }
    payload.push(id);
    write_uleb128_u32(sub_body.len() as u32, payload);
    payload.extend_from_slice(&sub_body);
}

/// Appends a valid WASM `name` custom section (subsection `1` for functions, plus subsection `7`
/// for globals on `main`, each sorted by ascending remapped index) to `out`.
pub fn emit_name_section(
    module: &ParsedModule,
    plan: &ModulePlan,
    func_map: &DenseMap,
    wrapper_func_indices: &[u32],
    global_map: &DenseMap,
    out: &mut Vec<u8>,
) {
    let mut remapped_funcs: BTreeMap<u32, String> = BTreeMap::new();
    for imp in &plan.imported_funcs {
        if let Some(idx) = func_map.get(imp.input_func_idx) {
            let name = module
                .func_names
                .get(&imp.input_func_idx)
                .cloned()
                .unwrap_or_else(|| imp.name.clone());
            remapped_funcs.insert(idx, name);
        }
    }
    for &f in &plan.defined_funcs {
        if let Some(idx) = func_map.get(f) {
            if let Some(name) = module.func_names.get(&f) {
                remapped_funcs.insert(idx, name.clone());
            }
        }
    }
    for &(split_f, _slot) in &plan.trampolines {
        if let Some(idx) = func_map.get(split_f) {
            let base = module.func_names.get(&split_f).map(String::as_str).unwrap_or("split");
            remapped_funcs.insert(idx, format!("{TRAMPOLINE_NAME_PREFIX}{base}"));
        }
    }
    for (wrapper, &out_idx) in plan.export_wrappers.iter().zip(wrapper_func_indices) {
        remapped_funcs.insert(out_idx, format!("{WRAPPER_NAME_PREFIX}{}", wrapper.export_name));
    }

    let mut remapped_globals: BTreeMap<u32, String> = BTreeMap::new();
    if plan.owner == Owner::Main {
        for imp in &plan.imported_globals {
            if let Some(idx) = global_map.get(imp.input_global_idx) {
                let name = module
                    .global_names
                    .get(&imp.input_global_idx)
                    .cloned()
                    .unwrap_or_else(|| imp.name.clone());
                remapped_globals.insert(idx, name);
            }
        }
        for &g in &plan.defined_globals {
            if let Some(idx) = global_map.get(g) {
                if let Some(name) = module.global_names.get(&g) {
                    remapped_globals.insert(idx, name.clone());
                }
            }
        }
    }

    if remapped_funcs.is_empty() && remapped_globals.is_empty() {
        return;
    }

    let mut payload = Vec::new();
    write_name_map_subsection(0x01, &remapped_funcs, &mut payload);
    write_name_map_subsection(0x07, &remapped_globals, &mut payload);
    write_custom_section("name", &payload, out);
}
