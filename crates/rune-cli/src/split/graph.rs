//! Whole-module reachability graph and ownership partitioning (`main`, `shared`, feature chunks).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use wasmparser::{ExternalKind, RefType, RelocationType, SymbolFlags, TableType, TypeRef};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::{SHARED_CHUNK_NAME, SplitPoint};
use crate::split::dense::{DenseBitSet, DenseMap, check_dense_index, checked_dense_value};
use crate::split::names::DenseNames;
use crate::split::plan::{
    ChunkBuildCtx, ModulePlan, PlannedExport, PlannedExportTarget, build_chunk_plan,
    build_main_plan, plan_cross_module_exports,
};
use crate::split::reloc::{
    LinkingSymbol, ParsedDataKind, ParsedElemItem, ParsedElementKind, ParsedFuncBody, ParsedModule,
    is_weak_undef,
};

pub(crate) const WBINDGEN_PLACEHOLDER_MODULE: &str = "__wbindgen_placeholder__";
pub(crate) const WBINDGEN_DESCRIBE_IMPORT: &str = "__wbindgen_describe";
pub(crate) const WBINDGEN_DESCRIBE_GENERIC_IMPORT: &str = "__wbindgen_describe_generic_import";
pub(crate) const WBINDGEN_DESCRIBE_EXPORT_PREFIX: &str = "__wbindgen_describe_";

/// Compile-time `wasm-bindgen` descriptor functions and marker imports that must stay on `main`
/// (and out of `Table(0)` active element segments and split chunks) until `wasm-bindgen` runs.
#[derive(Debug, Default)]
pub(crate) struct WbindgenDescriptors {
    pub marker_imports: DenseBitSet,
    pub generic_import_shims: DenseBitSet,
    pub pure_describe_funcs: DenseBitSet,
    pub runtime_table_referenced_shims: DenseBitSet,
}

impl WbindgenDescriptors {
    pub fn is_compile_time_descriptor(&self, func_idx: u32) -> bool {
        self.generic_import_shims.contains(func_idx)
            || self.pure_describe_funcs.contains(func_idx)
    }
}

/// Ownership partition assigned to each function and data segment.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Owner {
    Main,
    Shared,
    Chunk(String),
}

/// Whole-module split plan produced by reachability analysis.
#[derive(Debug, Clone)]
pub struct SplitPlan {
    pub main: ModulePlan,
    pub shared: Option<ModulePlan>,
    pub chunks: Vec<ModulePlan>,
    pub dispatch_slots: BTreeMap<u32, u32>,
}

struct Reachable {
    funcs: DenseBitSet,
    data: DenseBitSet,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OwnerSlot { Unassigned, Main, Shared, Chunk(u32) }

/// Bounded `DenseMap` over table-0 slots (`< limit`) with lazy `BTreeMap` overflow for sparse keys.
pub(super) struct SlotMap { dense: DenseMap, overflow: BTreeMap<u32, u32>, pub(super) limit: usize }
impl SlotMap {
    pub(super) fn new(limit: usize) -> Self { Self { dense: DenseMap::new(), overflow: BTreeMap::new(), limit: limit.min((isize::MAX as usize / std::mem::size_of::<u32>()).min(1 << 24)) } }
    pub(super) fn is_empty(&self) -> bool { self.dense.is_empty() && self.overflow.is_empty() }
    pub(super) fn insert(&mut self, k: u32, v: u32) { if (k as usize) < self.limit { self.dense.insert(k, v); } else { self.overflow.insert(k, v); } }
    pub(super) fn remove(&mut self, k: u32) { if (k as usize) < self.limit { self.dense.remove(k); } else { self.overflow.remove(&k); } }
    pub(super) fn iter(&self) -> impl Iterator<Item = (u32, u32)> + '_ { self.dense.iter().chain(self.overflow.iter().map(|(&k, &v)| (k, v))) }
}

#[inline]
pub(super) fn func_slot(num_imported_funcs: u32, slots: &[OwnerSlot], func_idx: u32) -> OwnerSlot {
    func_idx
        .checked_sub(num_imported_funcs)
        .and_then(|off| slots.get(off as usize).copied())
        .unwrap_or(OwnerSlot::Unassigned)
}

/// Builds the whole-module reachability graph and partitions functions, data, and table slots.
pub fn build_split_plan(module: &ParsedModule) -> Result<SplitPlan, CliError> {
    let total_funcs = module.total_funcs() as usize;
    let split_entries = module.resolve_split_entries()?;
    let mut split_func_set = DenseBitSet::with_capacity_bits(total_funcs);
    let mut logical_entries: BTreeMap<String, DenseBitSet> = BTreeMap::new();
    for (&func_idx, point) in &split_entries {
        check_dense_index(func_idx, total_funcs, "split-point function")?;
        split_func_set.insert(func_idx);
        logical_entries.entry(point.logical_name.clone()).or_default().insert(func_idx);
    }

    let wbg = classify_wbindgen_descriptors(module, &split_func_set)?;
    let existing_slots = collect_active_table_slots(module)?;
    let main_roots = collect_main_roots(module, &split_func_set, &wbg)?;
    // Follow explicit `TableIndex*` relocations (avoid sweeping all type-matching table slots).
    let empty_set = DenseBitSet::new();
    let main_reach = traverse_reachable(module, &main_roots, &empty_set, &split_func_set, &empty_set)?;

    let mut chunk_reach = BTreeMap::new();
    for (logical, entries) in &logical_entries {
        let mut stop = split_func_set.clone();
        for e in entries {
            stop.remove(e);
        }
        chunk_reach.insert(
            logical.clone(),
            traverse_reachable(module, entries, &empty_set, &stop, &main_reach.funcs)?,
        );
    }

    let chunk_list: Vec<(&str, &Reachable)> =
        chunk_reach.iter().map(|(name, reach)| (name.as_str(), reach)).collect();
    let (func_slots, data_slots) = assign_ownership(
        module,
        &split_entries,
        &split_func_set,
        &wbg,
        &existing_slots,
        &main_reach,
        &chunk_list,
    )?;
    let (dispatch_slots, all_table_slots, table_type) =
        assign_dispatch_slots(module, &split_entries, &existing_slots)?;

    let (mut main_funcs, mut shared_funcs, func_off, mut chunk_funcs) =
        group_by_owner(chunk_list.len(), module.num_imported_funcs, &func_slots);
    sort_funcs_canonical(module, &mut main_funcs);
    sort_funcs_canonical(module, &mut shared_funcs);
    for c in 0..chunk_list.len() { sort_funcs_canonical(module, &mut chunk_funcs[func_off[c]..func_off[c + 1]]); }

    let (mut main_data, mut shared_data, data_off, mut chunk_data) =
        group_by_owner(chunk_list.len(), 0, &data_slots);
    sort_data_canonical(module, &mut main_data);
    sort_data_canonical(module, &mut shared_data);
    for c in 0..chunk_list.len() { sort_data_canonical(module, &mut chunk_data[data_off[c]..data_off[c + 1]]); }

    let export_maps = plan_cross_module_exports(
        module, &split_func_set, &wbg, &func_slots,
        (&shared_funcs, &shared_data),
        (&func_off, &chunk_funcs, &data_off, &chunk_data),
    )?;
    let main = build_main_plan(
        module,
        &main_funcs,
        &main_data,
        export_maps.main_exports,
        export_maps.main_export_wrappers,
        &wbg,
        &existing_slots,
        &all_table_slots,
        &func_slots,
        &dispatch_slots,
        table_type,
    )?;

    let shared_indirect_types = if shared_funcs.is_empty() {
        DenseBitSet::new()
    } else {
        let mut types = DenseBitSet::with_capacity_bits(module.types.len());
        for (_, target_fn) in existing_slots.iter() {
            if func_slot(module.num_imported_funcs, &func_slots, target_fn) == OwnerSlot::Shared
                && let Ok(ty_idx) = module.func_type_index(target_fn)
            {
                check_dense_index(ty_idx, module.types.len(), "function type")?;
                types.insert(ty_idx);
            }
        }
        types
    };
    let empty_shared = DenseNames::new();
    let shared_ctx = ChunkBuildCtx {
        module,
        wbg: &wbg,
        existing_slots: &existing_slots,
        shared_indirect_types: &shared_indirect_types,
        all_table_slots: &all_table_slots,
        func_slots: &func_slots,
        data_slots: &data_slots,
        dispatch_slots: &dispatch_slots,
        main_func_exports: &export_maps.main_func_names,
        main_global_exports: &export_maps.main_global_names,
        shared_func_exports: &empty_shared,
        table_type,
    };
    let shared = (!shared_funcs.is_empty() || !shared_data.is_empty())
        .then(|| {
            build_chunk_plan(
                &shared_ctx,
                SHARED_CHUNK_NAME,
                OwnerSlot::Shared,
                &shared_funcs,
                &shared_data,
                export_maps.shared_exports,
                Vec::new(),
            )
        })
        .transpose()?;

    let chunk_ctx = ChunkBuildCtx {
        shared_func_exports: &export_maps.shared_func_names,
        ..shared_ctx
    };
    let mut chunks = Vec::new();
    for (chunk_idx, (logical, entries)) in logical_entries.iter().enumerate() {
        let mut exports: Vec<PlannedExport> = entries
            .iter()
            .map(|f| PlannedExport {
                name: split_entries[&f].symbol.clone(),
                target: PlannedExportTarget::Func(f),
            })
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut exports, |a, b| a.name < b.name);
        let split_syms: Vec<String> = exports.iter().map(|e| e.name.clone()).collect();
        let funcs = &chunk_funcs[func_off[chunk_idx]..func_off[chunk_idx + 1]];
        let segs = &chunk_data[data_off[chunk_idx]..data_off[chunk_idx + 1]];
        chunks.push(build_chunk_plan(
            &chunk_ctx,
            logical,
            OwnerSlot::Chunk(chunk_idx as u32),
            funcs,
            segs,
            exports,
            split_syms,
        )?);
    }

    Ok(SplitPlan { main, shared, chunks, dispatch_slots: dispatch_slots.iter().collect() })
}

fn for_each_direct_call(module: &ParsedModule, body: &ParsedFuncBody, mut f: impl FnMut(u32)) {
    for &callee in module.edges.direct_calls(&body.direct_calls) {
        f(callee);
    }
    for reloc in &body.relocs {
        if reloc.entry.ty == RelocationType::FunctionIndexLeb
            && reloc.body_offset > 0
            && matches!(module.raw[body.body_range.start + reloc.body_offset - 1], 0x10 | 0x12)
        {
            if let Some(LinkingSymbol::Func { flags, index, .. }) =
                module.linking.symbols.get(reloc.entry.index as usize)
                && !is_weak_undef(*flags)
            {
                f(*index);
            }
        }
    }
}

fn is_table_index_reloc(ty: RelocationType) -> bool {
    matches!(
        ty,
        RelocationType::TableIndexSleb
            | RelocationType::TableIndexI32
            | RelocationType::TableIndexSleb64
            | RelocationType::TableIndexI64
    )
}

fn classify_wbindgen_descriptors(
    module: &ParsedModule,
    split_func_set: &DenseBitSet,
) -> Result<WbindgenDescriptors, CliError> {
    let total_funcs = module.total_funcs() as usize;
    let mut desc = WbindgenDescriptors::default();
    let (mut describe_imports, mut describe_generic_imports) = (DenseBitSet::new(), DenseBitSet::new());

    let mut imp_func_idx = 0u32;
    for imp in &module.imports {
        if !matches!(imp.ty, TypeRef::Func(_)) {
            continue;
        }
        if imp.module == WBINDGEN_PLACEHOLDER_MODULE {
            if imp.name == WBINDGEN_DESCRIBE_IMPORT {
                describe_imports.insert(imp_func_idx);
                desc.marker_imports.insert(imp_func_idx);
            } else if imp.name == WBINDGEN_DESCRIBE_GENERIC_IMPORT {
                describe_generic_imports.insert(imp_func_idx);
                desc.marker_imports.insert(imp_func_idx);
            }
        }
        imp_func_idx += 1;
    }

    if desc.marker_imports.is_empty() {
        return Ok(desc);
    }

    let mut runtime_exports = DenseBitSet::new();
    let mut describe_exports = Vec::new();
    for exp in &module.exports {
        if exp.kind != ExternalKind::Func {
            continue;
        }
        check_dense_index(exp.index, total_funcs, "exported function")?;
        if exp.name.starts_with(WBINDGEN_DESCRIBE_EXPORT_PREFIX) {
            if module.defined_func_offset(exp.index).is_some() {
                describe_exports.push(exp.index);
            }
        } else {
            runtime_exports.insert(exp.index);
        }
    }

    for (def_idx, body) in module.bodies.iter().enumerate() {
        let f = module.num_imported_funcs + def_idx as u32;
        if split_func_set.contains(f) || runtime_exports.contains(f) {
            continue;
        }
        let mut is_generic = false;
        for_each_direct_call(module, body, |callee| {
            if describe_generic_imports.contains(callee) {
                is_generic = true;
            }
        });
        if is_generic {
            desc.generic_import_shims.insert(f);
        }
    }

    // Protect any function reachable from runtime roots without crossing a generic import shim
    // so runtime functions and export aliases of `__wbindgen_describe_*` are never pruned.
    let mut runtime_roots = runtime_exports.clone();
    runtime_roots.union_with(split_func_set);
    if let Some(start) = module.start_func {
        check_dense_index(start, total_funcs, "start function")?;
        runtime_roots.insert(start);
    }
    for init in &module.linking.init_funcs {
        if let Some(LinkingSymbol::Func { index, .. }) =
            module.linking.symbols.get(init.symbol_index as usize)
        {
            check_dense_index(*index, total_funcs, "init function")?;
            runtime_roots.insert(*index);
        }
    }
    for g in &module.defined_globals {
        for &f in &g.init_funcs {
            check_dense_index(f, total_funcs, "global init function")?;
            runtime_roots.insert(f);
        }
    }
    let empty_set = DenseBitSet::new();
    let runtime_reach = traverse_reachable(
        module, &runtime_roots, &empty_set, &desc.generic_import_shims, &desc.marker_imports,
    )?;

    let is_excluded = |f: u32| {
        split_func_set.contains(f)
            || desc.generic_import_shims.contains(f)
            || runtime_exports.contains(f)
            || runtime_reach.funcs.contains(f)
    };

    let mut queue = VecDeque::new();
    for f in describe_exports {
        if !is_excluded(f) && desc.pure_describe_funcs.insert(f) {
            queue.push_back(f);
        }
    }

    let num_defs = module.bodies.len();
    let mut rev_offsets = vec![0u32; num_defs + 1];
    for (def_idx, body) in module.bodies.iter().enumerate() {
        let caller = module.num_imported_funcs + def_idx as u32;
        if is_excluded(caller) { continue; }
        let mut calls_describe = false;
        for_each_direct_call(module, body, |callee| {
            if describe_imports.contains(callee) {
                calls_describe = true;
            } else if let Some(off) = module.defined_func_offset(callee) {
                rev_offsets[off + 1] += 1;
            }
        });
        if calls_describe && desc.pure_describe_funcs.insert(caller) { queue.push_back(caller); }
    }
    for i in 0..num_defs { rev_offsets[i + 1] += rev_offsets[i]; }
    if !queue.is_empty() && rev_offsets[num_defs] > 0 {
        let mut rev_callers = vec![0u32; rev_offsets[num_defs] as usize];
        let mut cursor = rev_offsets[..num_defs].to_vec();
        for (def_idx, body) in module.bodies.iter().enumerate() {
            let caller = module.num_imported_funcs + def_idx as u32;
            if is_excluded(caller) { continue; }
            for_each_direct_call(module, body, |callee| {
                if !describe_imports.contains(callee)
                    && let Some(off) = module.defined_func_offset(callee)
                {
                    rev_callers[cursor[off] as usize] = caller;
                    cursor[off] += 1;
                }
            });
        }
        while let Some(callee) = queue.pop_front() {
            if let Some(off) = module.defined_func_offset(callee) {
                for &caller in &rev_callers[rev_offsets[off] as usize..rev_offsets[off + 1] as usize] {
                    if desc.pure_describe_funcs.insert(caller) { queue.push_back(caller); }
                }
            }
        }
    }

    if !desc.generic_import_shims.is_empty() {
        let mut record_shim_table_ref = |ty: RelocationType, sym_idx: u32| {
            if is_table_index_reloc(ty)
                && let Some(LinkingSymbol::Func { flags, index, .. }) =
                    module.linking.symbols.get(sym_idx as usize)
                && !flags.contains(SymbolFlags::UNDEFINED)
                && desc.generic_import_shims.contains(*index)
            {
                desc.runtime_table_referenced_shims.insert(*index);
            }
        };
        for (def_idx, body) in module.bodies.iter().enumerate() {
            let f = module.num_imported_funcs + def_idx as u32;
            if desc.generic_import_shims.contains(f) || desc.pure_describe_funcs.contains(f) {
                continue;
            }
            for reloc in &body.relocs {
                record_shim_table_ref(reloc.entry.ty, reloc.entry.index);
            }
        }
        for seg in &module.data_segments {
            for reloc in &seg.relocs {
                record_shim_table_ref(reloc.entry.ty, reloc.entry.index);
            }
        }
    }

    Ok(desc)
}

fn collect_active_table_slots(module: &ParsedModule) -> Result<SlotMap, CliError> {
    let total_funcs = module.total_funcs() as usize;
    let elems: usize = module.elements.iter()
        .filter(|e| matches!(e.kind, ParsedElementKind::Active { table_index: 0, offset_const: Some(_) }))
        .map(|e| e.funcs.len()).sum();
    let mut slots = SlotMap::new(elems.saturating_mul(2).saturating_add(module.split_points.len()).saturating_add(4096));
    for elem in &module.elements {
        if let ParsedElementKind::Active { table_index: 0, offset_const: Some(base) } = elem.kind {
            for (i, &item) in elem.funcs.iter().enumerate() {
                let slot = u32::try_from(i).ok().and_then(|n| base.checked_add(n)).filter(|&s| s != u32::MAX)
                    .ok_or_else(|| error_fmt(format_args!("active element segment slot overflow at base {base} + {i}")))?;
                match item {
                    ParsedElemItem::Func(func_idx) => {
                        check_dense_index(func_idx, total_funcs, "element segment function")?;
                        slots.insert(slot, func_idx);
                    }
                    ParsedElemItem::Null => slots.remove(slot),
                    ParsedElemItem::OtherExpr => {
                        return Err(error_fmt(format_args!(
                            "unsupported non-null element expression in active Table(0) segment at slot {slot}"
                        )));
                    }
                }
            }
        }
    }
    Ok(slots)
}

fn collect_main_roots(
    module: &ParsedModule,
    split_funcs: &DenseBitSet,
    wbg: &WbindgenDescriptors,
) -> Result<DenseBitSet, CliError> {
    let total_funcs = module.total_funcs() as usize;
    let mut roots = DenseBitSet::with_capacity_bits(total_funcs);
    roots.union_with(&wbg.generic_import_shims);
    for exp in &module.exports {
        if exp.kind == ExternalKind::Func && !split_funcs.contains(exp.index) {
            check_dense_index(exp.index, total_funcs, "exported function")?;
            roots.insert(exp.index);
        }
    }
    if let Some(start) = module.start_func.filter(|&f| !split_funcs.contains(f)) {
        check_dense_index(start, total_funcs, "start function")?;
        roots.insert(start);
    }
    for init in &module.linking.init_funcs {
        if let Some(LinkingSymbol::Func { index, .. }) =
            module.linking.symbols.get(init.symbol_index as usize)
            && !split_funcs.contains(*index)
        {
            check_dense_index(*index, total_funcs, "init function")?;
            roots.insert(*index);
        }
    }
    for g in &module.defined_globals {
        for &f in &g.init_funcs {
            if !split_funcs.contains(f) {
                check_dense_index(f, total_funcs, "global init function")?;
                roots.insert(f);
            }
        }
    }
    Ok(roots)
}

fn scan_chunk_owner(chunks: &[(&str, &Reachable)], mut has: impl FnMut(&Reachable) -> bool) -> OwnerSlot {
    let mut slot = OwnerSlot::Unassigned;
    for (idx, &(_, reach)) in chunks.iter().enumerate() {
        if has(reach) {
            if slot != OwnerSlot::Unassigned { return OwnerSlot::Shared; }
            slot = OwnerSlot::Chunk(idx as u32);
        }
    }
    slot
}

fn assign_ownership(
    module: &ParsedModule,
    split_entries: &BTreeMap<u32, SplitPoint>,
    split_func_set: &DenseBitSet,
    wbg: &WbindgenDescriptors,
    existing_slots: &SlotMap,
    main_reach: &Reachable,
    chunks: &[(&str, &Reachable)],
) -> Result<(Vec<OwnerSlot>, Vec<OwnerSlot>), CliError> {
    if u32::try_from(chunks.len()).is_err() {
        return Err(error_fmt(format_args!("split chunk count {} exceeds u32", chunks.len())));
    }
    let mut func_slots = vec![OwnerSlot::Unassigned; module.bodies.len()];
    for f in main_reach.funcs.iter() {
        if let Some(off) = module.defined_func_offset(f) {
            func_slots[off] = OwnerSlot::Main;
        }
    }
    for (&f, point) in split_entries {
        if let Some(off) = module.defined_func_offset(f) {
            let chunk_idx = chunks
                .binary_search_by_key(&point.logical_name.as_str(), |&(name, _)| name)
                .map_err(|_| error_fmt(format_args!("missing reachability for chunk `{}`", point.logical_name)))?;
            func_slots[off] = OwnerSlot::Chunk(chunk_idx as u32);
        }
    }
    for def_idx in 0..module.bodies.len() {
        let f = module.num_imported_funcs + def_idx as u32;
        if func_slots[def_idx] != OwnerSlot::Unassigned || wbg.pure_describe_funcs.contains(f) {
            continue;
        }
        func_slots[def_idx] = scan_chunk_owner(chunks, |r| r.funcs.contains(f));
    }

    let mut data_slots = vec![OwnerSlot::Unassigned; module.data_segments.len()];
    for d in main_reach.data.iter() {
        data_slots[d as usize] = OwnerSlot::Main;
    }

    // Keep orphan active table-0 targets AND all data/functions reachable from them in `main`.
    let empty_set = DenseBitSet::new();
    let orphan_table: DenseBitSet = existing_slots
        .iter()
        .map(|(_, f)| f)
        .filter(|&f| {
            !wbg.is_compile_time_descriptor(f)
                && module.defined_func_offset(f).is_some_and(|off| func_slots[off] == OwnerSlot::Unassigned)
        })
        .collect();
    if !orphan_table.is_empty() {
        let extra = traverse_reachable(module, &orphan_table, &empty_set, split_func_set, &empty_set)?;
        promote_reachable_to_main(module, wbg, &extra, &mut func_slots, &mut data_slots);
    }

    let mut orphan_active_data = DenseBitSet::new();
    for (d_usize, seg) in module.data_segments.iter().enumerate() {
        if data_slots[d_usize] != OwnerSlot::Unassigned {
            continue;
        }
        data_slots[d_usize] = match scan_chunk_owner(chunks, |r| r.data.contains(d_usize as u32)) {
            OwnerSlot::Unassigned if matches!(seg.kind, ParsedDataKind::Active { .. }) => {
                orphan_active_data.insert(d_usize as u32);
                OwnerSlot::Main
            }
            slot => slot,
        };
    }
    if !orphan_active_data.is_empty() {
        let extra = traverse_reachable(module, &empty_set, &orphan_active_data, split_func_set, &empty_set)?;
        promote_reachable_to_main(module, wbg, &extra, &mut func_slots, &mut data_slots);
    }
    Ok((func_slots, data_slots))
}

fn promote_reachable_to_main(
    module: &ParsedModule, wbg: &WbindgenDescriptors, extra: &Reachable,
    func_slots: &mut [OwnerSlot], data_slots: &mut [OwnerSlot],
) {
    for f in extra.funcs.iter() {
        if let Some(off) = module.defined_func_offset(f) && !wbg.pure_describe_funcs.contains(f) {
            func_slots[off] = OwnerSlot::Main;
        }
    }
    for d in extra.data.iter() { data_slots[d as usize] = OwnerSlot::Main; }
}

fn assign_dispatch_slots(
    module: &ParsedModule,
    split_entries: &BTreeMap<u32, SplitPoint>,
    existing_slots: &SlotMap,
) -> Result<(DenseMap, Arc<DenseMap>, TableType), CliError> {
    let total_funcs = module.total_funcs() as usize;
    let (mut all_table_slots, mut max_existing) = (DenseMap::with_capacity(total_funcs), 1u32);
    for (slot, func_idx) in existing_slots.iter() {
        check_dense_index(func_idx, total_funcs, "active element function")?;
        let slot = checked_dense_value(slot as usize, "table slot")?;
        if !all_table_slots.contains_key(func_idx) {
            all_table_slots.insert(func_idx, slot);
        }
        max_existing = max_existing.max(slot + 1);
    }
    let existing_table = module.primary_table_type();
    let table_initial = match existing_table {
        Some((_, _, t)) => u32::try_from(t.initial).map_err(|_| {
            error_fmt(format_args!("primary table initial size {} exceeds u32", t.initial))
        })?,
        None => 0,
    };
    let mut next_slot = table_initial.max(max_existing).max(1);

    let mut ordered: Vec<(u32, &SplitPoint)> = split_entries.iter().map(|(&f, p)| (f, p)).collect();
    rune_core::sort::small_sort_unstable_by(&mut ordered, |a, b| {
        (&a.1.logical_name, &a.1.symbol, a.0) < (&b.1.logical_name, &b.1.symbol, b.0)
    });

    let mut dispatch_slots = DenseMap::with_capacity(total_funcs);
    for (func_idx, _) in ordered {
        check_dense_index(func_idx, total_funcs, "split-point function")?;
        let slot = match all_table_slots.get(func_idx) {
            Some(slot) => slot,
            None => {
                let s = next_slot;
                next_slot = next_slot.checked_add(1).ok_or_else(|| {
                    error_fmt(format_args!(
                        "table slot overflow assigning dispatch slot for function {func_idx}"
                    ))
                })?;
                s
            }
        };
        dispatch_slots.insert(func_idx, slot);
        all_table_slots.insert(func_idx, slot);
    }

    let table_type = match existing_table {
        Some((_, _, mut tt)) => {
            tt.initial = tt.initial.max(next_slot as u64);
            if let Some(max) = tt.maximum {
                tt.maximum = Some(max.max(tt.initial));
            }
            tt
        }
        None => TableType {
            element_type: RefType::FUNCREF,
            table64: false,
            initial: next_slot as u64,
            maximum: None,
            shared: false,
        },
    };
    Ok((dispatch_slots, Arc::new(all_table_slots), table_type))
}

fn group_by_owner(num_chunks: usize, base_idx: u32, slots: &[OwnerSlot]) -> (Vec<u32>, Vec<u32>, Vec<usize>, Vec<u32>) {
    let (mut main_n, mut shared_n, mut off) = (0usize, 0usize, vec![0usize; num_chunks + 1]);
    for &slot in slots {
        match slot {
            OwnerSlot::Unassigned => {}
            OwnerSlot::Main => main_n += 1,
            OwnerSlot::Shared => shared_n += 1,
            OwnerSlot::Chunk(c) => off[c as usize + 1] += 1,
        }
    }
    for i in 0..num_chunks { off[i + 1] += off[i]; }
    let (mut main_v, mut shared_v) = (Vec::with_capacity(main_n), Vec::with_capacity(shared_n));
    let (mut items, mut cur) = (vec![0u32; off[num_chunks]], off[..num_chunks].to_vec());
    for (i, &slot) in slots.iter().enumerate() {
        let idx = base_idx + i as u32;
        match slot {
            OwnerSlot::Unassigned => {}
            OwnerSlot::Main => main_v.push(idx),
            OwnerSlot::Shared => shared_v.push(idx),
            OwnerSlot::Chunk(c) => { let c = c as usize; items[cur[c]] = idx; cur[c] += 1; }
        }
    }
    (main_v, shared_v, off, items)
}

fn traverse_reachable(
    module: &ParsedModule,
    func_roots: &DenseBitSet,
    data_roots: &DenseBitSet,
    stop: &DenseBitSet,
    exclude: &DenseBitSet,
) -> Result<Reachable, CliError> {
    let total_funcs = module.total_funcs() as usize;
    let mut reach = Reachable {
        funcs: DenseBitSet::with_capacity_bits(total_funcs),
        data: DenseBitSet::with_capacity_bits(module.data_segments.len()),
    };
    let (mut f_q, mut d_q) = (VecDeque::new(), VecDeque::new());

    for r in func_roots {
        check_dense_index(r, total_funcs, "function")?;
        if !stop.contains(r) && !exclude.contains(r) && reach.funcs.insert(r) { f_q.push_back(r); }
    }
    for d in data_roots {
        check_dense_index(d, module.data_segments.len(), "data segment")?;
        if reach.data.insert(d) { d_q.push_back(d); }
    }
    while !f_q.is_empty() || !d_q.is_empty() {
        while let Some(f) = f_q.pop_front() {
            let Some(off) = module.defined_func_offset(f) else { continue };
            let body = &module.bodies[off];
            for &callee in module.edges.direct_funcs(&body.direct_funcs) {
                check_dense_index(callee, total_funcs, "function reference")?;
                if !stop.contains(callee) && !exclude.contains(callee) && reach.funcs.insert(callee) {
                    f_q.push_back(callee);
                }
            }
            for &d in module.edges.used_data(&body.used_data) {
                check_dense_index(d, module.data_segments.len(), "data segment")?;
                if reach.data.insert(d) { d_q.push_back(d); }
            }
            for reloc in &body.relocs {
                enqueue_reloc(module, reloc.entry.ty, reloc.entry.index, stop, exclude, &mut reach, &mut f_q, &mut d_q)?;
            }
        }
        while let Some(d) = d_q.pop_front() {
            if let Some(seg) = module.data_segments.get(d as usize) {
                for reloc in &seg.relocs {
                    enqueue_reloc(module, reloc.entry.ty, reloc.entry.index, stop, exclude, &mut reach, &mut f_q, &mut d_q)?;
                }
            }
        }
    }
    Ok(reach)
}

fn enqueue_reloc(
    module: &ParsedModule,
    ty: RelocationType,
    index: u32,
    stop: &DenseBitSet,
    exclude: &DenseBitSet,
    reach: &mut Reachable,
    f_q: &mut VecDeque<u32>,
    d_q: &mut VecDeque<u32>,
) -> Result<(), CliError> {
    // `TypeIndexLeb` indexes the WASM type section directly (not the linking symbol table).
    if matches!(
        ty,
        RelocationType::TypeIndexLeb
            | RelocationType::TableNumberLeb
            | RelocationType::SectionOffsetI32
    ) {
        return Ok(());
    }
    match module.linking.symbols.get(index as usize) {
        Some(LinkingSymbol::Func { flags, index: fn_idx, .. }) if !flags.contains(SymbolFlags::UNDEFINED) => {
            check_dense_index(*fn_idx, module.total_funcs() as usize, "relocation function symbol")?;
            if !stop.contains(*fn_idx) && !exclude.contains(*fn_idx) && reach.funcs.insert(*fn_idx) {
                f_q.push_back(*fn_idx);
            }
        }
        Some(LinkingSymbol::Data { symbol: Some(def), .. })
            if (def.index as usize) < module.data_segments.len() && reach.data.insert(def.index) =>
        {
            d_q.push_back(def.index);
        }
        _ => {}
    }
    Ok(())
}

fn sort_funcs_canonical(module: &ParsedModule, funcs: &mut [u32]) {
    rune_core::sort::small_sort_unstable_by(funcs, |a, b| {
        let na = module.func_names.get(*a).unwrap_or("");
        let nb = module.func_names.get(*b).unwrap_or("");
        (na, *a) < (nb, *b)
    });
}

fn sort_data_canonical(module: &ParsedModule, segs: &mut [u32]) {
    rune_core::sort::small_sort_unstable_by(segs, |a, b| {
        let key = |d: u32| match module.data_segments[d as usize].kind {
            ParsedDataKind::Active { memory_index, offset_const, .. } => {
                (0u8, memory_index, offset_const.unwrap_or(u32::MAX))
            }
            ParsedDataKind::Passive => (1u8, 0, 0),
        };
        (key(*a), *a) < (key(*b), *b)
    });
}