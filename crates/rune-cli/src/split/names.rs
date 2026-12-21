//! Input `name` custom-section fallback parsing and `--pre-opt` remapped `name` section emission.

use std::collections::{BTreeMap, btree_map};
use std::fmt;

use wasmparser::{ExternalKind, Name, NameSectionReader};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::dense::DenseMap;
use crate::split::graph::Owner;
use crate::split::patch::{write_custom_section, write_uleb128_u32};
use crate::split::plan::ModulePlan;
use crate::split::reloc::{LinkingMetadata, LinkingSymbol, ParsedExport, ParsedModule};

/// Borrowed `(output_index, (prefix, suffix))` entry for zero-clone `name` subsection emission.
type NameEntry<'a> = (u32, (&'a str, &'a str));

/// Compact `u32 -> String` table backed by a bounded dense `Vec<Option<String>>` with a lazy
/// `BTreeMap` overflow for indices at or above `limit`.
///
/// Indices strictly below `limit` are stored in `dense` for `O(1)` lookup with zero `BTreeMap`
/// allocation; indices at or above `limit` (for example synthetic or out-of-range `name` section
/// entries such as `u32::MAX`) fall back to `overflow` without unbounded allocation.
#[derive(Clone, Default)]
pub struct DenseNames {
    dense: Vec<Option<String>>,
    overflow: BTreeMap<u32, String>,
    limit: usize,
    count: usize,
}

impl DenseNames {
    /// Creates an empty table without allocating.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty table storing indices `0..limit` densely and higher indices in overflow.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            dense: Vec::new(),
            overflow: BTreeMap::new(),
            limit: limit.min(u32::MAX as usize),
            count: 0,
        }
    }

    /// Raises the dense-storage bound to at least `limit`, preserving the invariant that
    /// `overflow` only contains keys `>= self.limit`.
    pub fn ensure_limit(&mut self, limit: usize) {
        let new_limit = limit.min(u32::MAX as usize);
        if new_limit <= self.limit {
            return;
        }
        self.limit = new_limit;
        if self.overflow.is_empty() {
            return;
        }
        let split = self.overflow.split_off(&(new_limit as u32));
        for (idx, name) in std::mem::replace(&mut self.overflow, split) {
            *self.dense_slot_mut(idx as usize) = Some(name);
        }
    }

    /// Returns the name mapped to `key`, or `None` if absent.
    pub fn get(&self, key: u32) -> Option<&str> {
        let idx = key as usize;
        if idx < self.limit {
            self.dense.get(idx).and_then(Option::as_deref)
        } else {
            self.overflow.get(&key).map(String::as_str)
        }
    }

    /// Returns `true` if `key` is mapped in the table.
    pub fn contains_key(&self, key: u32) -> bool {
        self.get(key).is_some()
    }

    /// Maps `key` to `value`, returning the previous name if one existed.
    pub fn insert(&mut self, key: u32, value: String) -> Option<String> {
        let idx = key as usize;
        let prev = if idx < self.limit {
            self.dense_slot_mut(idx).replace(value)
        } else {
            self.overflow.insert(key, value)
        };
        if prev.is_none() {
            self.count += 1;
        }
        prev
    }

    /// Inserts `make()` at `key` only when `key` is currently absent.
    pub fn or_insert_with(&mut self, key: u32, make: impl FnOnce() -> String) {
        let idx = key as usize;
        if idx < self.limit {
            let slot = self.dense_slot_mut(idx);
            if slot.is_none() {
                *slot = Some(make());
                self.count += 1;
            }
        } else if let btree_map::Entry::Vacant(entry) = self.overflow.entry(key) {
            entry.insert(make());
            self.count += 1;
        }
    }

    /// Moves entries from `other` whose keys are not yet present in `self`.
    pub fn merge_missing(&mut self, other: Self) {
        if other.is_empty() {
            return;
        }
        for (idx, name) in other.dense.into_iter().enumerate() {
            if let Some(name) = name {
                self.or_insert_with(idx as u32, || name);
            }
        }
        for (key, name) in other.overflow {
            self.or_insert_with(key, || name);
        }
    }

    /// Returns the number of populated entries.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` if the table contains no entries.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Iterates over populated `(key, name)` pairs in strictly ascending key order.
    pub fn iter(&self) -> DenseNamesIter<'_> {
        DenseNamesIter { dense: &self.dense, idx: 0, overflow: self.overflow.iter() }
    }

    fn dense_slot_mut(&mut self, idx: usize) -> &mut Option<String> {
        if idx >= self.dense.len() {
            self.dense.resize(idx + 1, None);
        }
        &mut self.dense[idx]
    }
}

impl PartialEq for DenseNames {
    fn eq(&self, other: &Self) -> bool {
        self.count == other.count && self.iter().eq(other.iter())
    }
}

impl Eq for DenseNames {}

impl fmt::Debug for DenseNames {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// Borrowing iterator over `(key, name)` pairs in a [`DenseNames`] in strictly ascending key order.
#[derive(Debug, Clone)]
pub struct DenseNamesIter<'a> {
    dense: &'a [Option<String>],
    idx: usize,
    overflow: btree_map::Iter<'a, u32, String>,
}

impl<'a> Iterator for DenseNamesIter<'a> {
    type Item = (u32, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(slot) = self.dense.get(self.idx) {
            let key = self.idx as u32;
            self.idx += 1;
            if let Some(name) = slot {
                return Some((key, name.as_str()));
            }
        }
        self.overflow.next().map(|(&key, name)| (key, name.as_str()))
    }
}

/// Prefix applied to split-dispatch trampoline function names in emitted `name` sections so
/// symbol-ownership checks never confuse a main-side trampoline with an owned chunk body.
pub const TRAMPOLINE_NAME_PREFIX: &str = "__rune_split_trampoline_";

/// Prefix applied to main-side forwarding wrapper thunk names in emitted `name` sections.
pub const WRAPPER_NAME_PREFIX: &str = "__rune_split_wrap_";

/// Reads function names from an optional input WASM `name` custom section (subsection `1`).
pub fn parse_func_names(
    reader: NameSectionReader<'_>,
    out: &mut DenseNames,
) -> Result<(), CliError> {
    parse_names(reader, out, &mut DenseNames::new())
}

/// Reads function (subsection `1`) and global (subsection `7`) names from an optional input WASM
/// `name` custom section.
pub fn parse_names(
    reader: NameSectionReader<'_>,
    out_funcs: &mut DenseNames,
    out_globals: &mut DenseNames,
) -> Result<(), CliError> {
    for sub in reader {
        let sub = sub.map_err(|e| error_fmt(format_args!("invalid `name` section: {e}")))?;
        match sub {
            Name::Function(map) => {
                for naming in map {
                    let naming = naming
                        .map_err(|e| error_fmt(format_args!("invalid function name: {e}")))?;
                    out_funcs.or_insert_with(naming.index, || naming.name.to_string());
                }
            }
            Name::Global(map) => {
                for naming in map {
                    let naming =
                        naming.map_err(|e| error_fmt(format_args!("invalid global name: {e}")))?;
                    out_globals.or_insert_with(naming.index, || naming.name.to_string());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn write_name_map_subsection(id: u8, entries: &mut Vec<NameEntry<'_>>, payload: &mut Vec<u8>) {
    if entries.is_empty() {
        return;
    }
    if !entries.is_sorted_by(|a, b| a.0 < b.0) {
        entries.sort_by_key(|&(idx, _)| idx);
        // Match `BTreeMap::insert` overwrite-last semantics for duplicate output indices.
        let mut write = 0usize;
        for read in 0..entries.len() {
            if read + 1 == entries.len() || entries[read].0 != entries[read + 1].0 {
                entries[write] = entries[read];
                write += 1;
            }
        }
        entries.truncate(write);
    }
    let body_cap: usize = 5 + entries.iter().map(|&(_, (p, s))| 10 + p.len() + s.len()).sum::<usize>();
    let mut sub_body = Vec::with_capacity(body_cap);
    write_uleb128_u32(entries.len() as u32, &mut sub_body);
    for &(idx, (prefix, suffix)) in entries.as_slice() {
        write_uleb128_u32(idx, &mut sub_body);
        write_uleb128_u32((prefix.len() + suffix.len()) as u32, &mut sub_body);
        sub_body.extend_from_slice(prefix.as_bytes());
        sub_body.extend_from_slice(suffix.as_bytes());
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
    let func_cap = plan.imported_funcs.len()
        + plan.defined_funcs.len()
        + plan.trampolines.len()
        + plan.export_wrappers.len();
    let mut remapped_funcs: Vec<NameEntry<'_>> = Vec::with_capacity(func_cap);
    for imp in &plan.imported_funcs {
        if let Some(idx) = func_map.get(imp.input_func_idx) {
            let name = module.func_names.get(imp.input_func_idx).unwrap_or(imp.name.as_str());
            remapped_funcs.push((idx, ("", name)));
        }
    }
    for &f in &plan.defined_funcs {
        if let Some(idx) = func_map.get(f)
            && let Some(name) = module.func_names.get(f)
        {
            remapped_funcs.push((idx, ("", name)));
        }
    }
    for &(split_f, _slot) in &plan.trampolines {
        if let Some(idx) = func_map.get(split_f) {
            let base = module.func_names.get(split_f).unwrap_or("split");
            remapped_funcs.push((idx, (TRAMPOLINE_NAME_PREFIX, base)));
        }
    }
    for (wrapper, &out_idx) in plan.export_wrappers.iter().zip(wrapper_func_indices) {
        remapped_funcs.push((out_idx, (WRAPPER_NAME_PREFIX, wrapper.export_name.as_str())));
    }

    let mut remapped_globals: Vec<NameEntry<'_>> = Vec::new();
    if plan.owner == Owner::Main {
        remapped_globals.reserve(plan.imported_globals.len() + plan.defined_globals.len());
        for imp in &plan.imported_globals {
            if let Some(idx) = global_map.get(imp.input_global_idx) {
                let name =
                    module.global_names.get(imp.input_global_idx).unwrap_or(imp.name.as_str());
                remapped_globals.push((idx, ("", name)));
            }
        }
        for &g in &plan.defined_globals {
            if let Some(idx) = global_map.get(g)
                && let Some(name) = module.global_names.get(g)
            {
                remapped_globals.push((idx, ("", name)));
            }
        }
    }

    if remapped_funcs.is_empty() && remapped_globals.is_empty() {
        return;
    }

    let mut payload = Vec::new();
    write_name_map_subsection(0x01, &mut remapped_funcs, &mut payload);
    write_name_map_subsection(0x07, &mut remapped_globals, &mut payload);
    write_custom_section("name", &payload, out);
}

pub(crate) fn collect_symbol_names(
    linking: &LinkingMetadata, exports: &[ParsedExport], func_limit: usize, global_limit: usize,
) -> (DenseNames, DenseNames) {
    let (mut func_names, mut global_names) =
        (DenseNames::with_limit(func_limit), DenseNames::with_limit(global_limit));
    for sym in &linking.symbols {
        match sym {
            LinkingSymbol::Func { index, name: Some(n), .. } => {
                func_names.or_insert_with(*index, || n.clone());
            }
            LinkingSymbol::Global { index, name: Some(n), .. } => {
                global_names.or_insert_with(*index, || n.clone());
            }
            _ => {}
        }
    }
    for exp in exports {
        match exp.kind {
            ExternalKind::Func => func_names.or_insert_with(exp.index, || exp.name.clone()),
            ExternalKind::Global => global_names.or_insert_with(exp.index, || exp.name.clone()),
            _ => {}
        }
    }
    (func_names, global_names)
}
