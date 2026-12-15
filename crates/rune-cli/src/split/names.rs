//! Input `name` custom-section fallback parsing and `--pre-opt` remapped `name` section emission.

use std::collections::BTreeMap;

use wasmparser::{Name, NameSectionReader};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::patch::{write_custom_section, write_str, write_uleb128_u32};
use crate::split::plan::ModulePlan;
use crate::split::reloc::ParsedModule;

/// Prefix applied to split-dispatch trampoline function names in emitted `name` sections so
/// symbol-ownership checks never confuse a main-side trampoline with an owned chunk body.
pub const TRAMPOLINE_NAME_PREFIX: &str = "__rune_split_trampoline_";

/// Reads function names from an optional input WASM `name` custom section (subsection `1`).
pub fn parse_func_names(
    reader: NameSectionReader<'_>,
    out: &mut BTreeMap<u32, String>,
) -> Result<(), CliError> {
    for sub in reader {
        let sub = sub.map_err(|e| error_fmt(format_args!("invalid `name` section: {e}")))?;
        if let Name::Function(map) = sub {
            for naming in map {
                let naming =
                    naming.map_err(|e| error_fmt(format_args!("invalid function name: {e}")))?;
                out.entry(naming.index).or_insert_with(|| naming.name.to_string());
            }
        }
    }
    Ok(())
}

/// Appends a valid WASM `name` custom section (subsection `1`, function names sorted by ascending
/// remapped function index) to `out`.
pub fn emit_name_section(
    module: &ParsedModule,
    plan: &ModulePlan,
    func_map: &BTreeMap<u32, u32>,
    out: &mut Vec<u8>,
) {
    let mut remapped: BTreeMap<u32, String> = BTreeMap::new();
    for imp in &plan.imported_funcs {
        if let Some(&idx) = func_map.get(&imp.input_func_idx) {
            let name = module
                .func_names
                .get(&imp.input_func_idx)
                .cloned()
                .unwrap_or_else(|| imp.name.clone());
            remapped.insert(idx, name);
        }
    }
    for &f in &plan.defined_funcs {
        if let Some(&idx) = func_map.get(&f) {
            if let Some(name) = module.func_names.get(&f) {
                remapped.insert(idx, name.clone());
            }
        }
    }
    for &(split_f, _slot) in &plan.trampolines {
        if let Some(&idx) = func_map.get(&split_f) {
            let base = module
                .func_names
                .get(&split_f)
                .map(String::as_str)
                .unwrap_or("split");
            remapped.insert(idx, format!("{TRAMPOLINE_NAME_PREFIX}{base}"));
        }
    }
    if remapped.is_empty() {
        return;
    }

    let mut sub_body = Vec::new();
    write_uleb128_u32(remapped.len() as u32, &mut sub_body);
    for (idx, name) in &remapped {
        write_uleb128_u32(*idx, &mut sub_body);
        write_str(name, &mut sub_body);
    }

    let mut payload = Vec::with_capacity(6 + sub_body.len());
    payload.push(0x01); // Function names subsection
    write_uleb128_u32(sub_body.len() as u32, &mut payload);
    payload.extend_from_slice(&sub_body);
    write_custom_section("name", &payload, out);
}
