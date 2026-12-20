//! Whole-module reachability graph and ownership partitioning (`main`, `shared`, feature chunks).

use std::collections::{BTreeMap, VecDeque};

use wasmparser::{ExternalKind, RefType, RelocationType, TableType, TypeRef};

use crate::CliError;
use crate::split::abi::{SHARED_CHUNK_NAME, SplitPoint};
use crate::split::dense::{DenseBitSet, DenseMap};
use crate::split::plan::{
    ChunkBuildCtx, ModulePlan, PlannedExport, PlannedExportTarget, build_chunk_plan,
    build_main_plan, plan_cross_module_exports,
};
use crate::split::reloc::{
    LinkingSymbol, ParsedDataKind, ParsedElementKind, ParsedFuncBody, ParsedModule,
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

/// Builds the whole-module reachability graph and partitions functions, data, and table slots.
pub fn build_split_plan(module: &ParsedModule) -> Result<SplitPlan, CliError> {
    let split_entries = module.resolve_split_entries()?;
    let split_func_set: DenseBitSet = split_entries.keys().copied().collect();

    let mut logical_entries: BTreeMap<String, DenseBitSet> = BTreeMap::new();
    for (&func_idx, point) in &split_entries {
        logical_entries.entry(point.logical_name.clone()).or_default().insert(func_idx);
    }

    let wbg = classify_wbindgen_descriptors(module, &split_func_set);
    let existing_slots = collect_active_table_slots(module);
    let main_roots = collect_main_roots(module, &split_func_set, &wbg);
    // Follow explicit `TableIndex*` relocations (avoid sweeping all type-matching table slots).
    let empty_set = DenseBitSet::new();
    let main_reach = traverse_reachable(module, &main_roots, &split_func_set, &empty_set);

    let mut chunk_reach = BTreeMap::new();
    for (logical, entries) in &logical_entries {
        let mut stop = split_func_set.clone();
        for e in entries {
            stop.remove(e);
        }
        chunk_reach.insert(
            logical.clone(),
            traverse_reachable(module, entries, &stop, &main_reach.funcs),
        );
    }

    let (func_owner, data_owner) = assign_ownership(
        module,
        &split_entries,
        &split_func_set,
        &wbg,
        &existing_slots,
        &main_reach,
        &chunk_reach,
    );
    let (dispatch_slots, all_table_slots, table_type) =
        assign_dispatch_slots(module, &split_entries, &existing_slots);

    let (mut main_funcs, mut shared_funcs, mut chunk_funcs) =
        group_by_owner(&logical_entries, &func_owner);
    sort_funcs_canonical(module, &mut main_funcs);
    sort_funcs_canonical(module, &mut shared_funcs);
    chunk_funcs.values_mut().for_each(|v| sort_funcs_canonical(module, v));

    let (mut main_data, mut shared_data, mut chunk_data) =
        group_by_owner(&logical_entries, &data_owner);
    sort_data_canonical(module, &mut main_data);
    sort_data_canonical(module, &mut shared_data);
    chunk_data.values_mut().for_each(|v| sort_data_canonical(module, v));

    let export_maps = plan_cross_module_exports(
        module,
        &split_func_set,
        &wbg,
        &func_owner,
        &shared_funcs,
        &chunk_funcs,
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
        &func_owner,
        &dispatch_slots,
        table_type,
    )?;

    let empty_shared = BTreeMap::new();
    let shared_ctx = ChunkBuildCtx {
        module,
        wbg: &wbg,
        existing_slots: &existing_slots,
        all_table_slots: &all_table_slots,
        func_owner: &func_owner,
        data_owner: &data_owner,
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
                Owner::Shared,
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
    for (logical, entries) in &logical_entries {
        let mut exports: Vec<PlannedExport> = entries
            .iter()
            .map(|f| PlannedExport {
                name: split_entries[&f].symbol.clone(),
                target: PlannedExportTarget::Func(f),
            })
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut exports, |a, b| a.name < b.name);
        let split_syms: Vec<String> = exports.iter().map(|e| e.name.clone()).collect();
        let funcs = chunk_funcs.get(logical).map(Vec::as_slice).unwrap_or(&[]);
        let segs = chunk_data.get(logical).map(Vec::as_slice).unwrap_or(&[]);
        chunks.push(build_chunk_plan(
            &chunk_ctx,
            logical,
            Owner::Chunk(logical.clone()),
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
            if let Some(LinkingSymbol::Func { index, .. }) =
                module.linking.symbols.get(reloc.entry.index as usize)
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
) -> WbindgenDescriptors {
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
        return desc;
    }

    let mut runtime_exports = DenseBitSet::new();
    let mut describe_exports = Vec::new();
    for exp in &module.exports {
        if exp.kind != ExternalKind::Func {
            continue;
        }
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
        runtime_roots.insert(start);
    }
    for init in &module.linking.init_funcs {
        if let Some(LinkingSymbol::Func { index, .. }) =
            module.linking.symbols.get(init.symbol_index as usize)
        {
            runtime_roots.insert(*index);
        }
    }
    for g in &module.defined_globals {
        runtime_roots.extend(&g.init_funcs);
    }
    let runtime_reach =
        traverse_reachable(module, &runtime_roots, &desc.generic_import_shims, &desc.marker_imports);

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

    let mut rev_callers: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (def_idx, body) in module.bodies.iter().enumerate() {
        let caller = module.num_imported_funcs + def_idx as u32;
        if is_excluded(caller) {
            continue;
        }
        let mut calls_describe = false;
        for_each_direct_call(module, body, |callee| {
            if describe_imports.contains(callee) {
                calls_describe = true;
            } else if callee >= module.num_imported_funcs {
                rev_callers.entry(callee).or_default().push(caller);
            }
        });
        if calls_describe && desc.pure_describe_funcs.insert(caller) {
            queue.push_back(caller);
        }
    }

    while let Some(callee) = queue.pop_front() {
        if let Some(callers) = rev_callers.get(&callee) {
            for &caller in callers {
                if desc.pure_describe_funcs.insert(caller) {
                    queue.push_back(caller);
                }
            }
        }
    }

    if !desc.generic_import_shims.is_empty() {
        let mut record_shim_table_ref = |ty: RelocationType, sym_idx: u32| {
            if is_table_index_reloc(ty) {
                if let Some(LinkingSymbol::Func { index, .. }) =
                    module.linking.symbols.get(sym_idx as usize)
                {
                    if desc.generic_import_shims.contains(*index) {
                        desc.runtime_table_referenced_shims.insert(*index);
                    }
                }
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

    desc
}

fn collect_active_table_slots(module: &ParsedModule) -> BTreeMap<u32, u32> {
    let mut slots = BTreeMap::new();
    for elem in &module.elements {
        if let ParsedElementKind::Active { table_index: 0, offset_const: Some(base) } = elem.kind {
            for (i, &func_idx) in elem.funcs.iter().enumerate() {
                slots.insert(base + i as u32, func_idx);
            }
        }
    }
    slots
}

fn collect_main_roots(
    module: &ParsedModule,
    split_funcs: &DenseBitSet,
    wbg: &WbindgenDescriptors,
) -> DenseBitSet {
    let mut roots = DenseBitSet::with_capacity_bits(module.total_funcs() as usize);
    roots.union_with(&wbg.generic_import_shims);
    for exp in &module.exports {
        if exp.kind == ExternalKind::Func && !split_funcs.contains(exp.index) {
            roots.insert(exp.index);
        }
    }
    if let Some(start) = module.start_func.filter(|&f| !split_funcs.contains(f)) {
        roots.insert(start);
    }
    for init in &module.linking.init_funcs {
        if let Some(LinkingSymbol::Func { index, .. }) =
            module.linking.symbols.get(init.symbol_index as usize)
        {
            if !split_funcs.contains(*index) {
                roots.insert(*index);
            }
        }
    }
    for g in &module.defined_globals {
        roots.extend(g.init_funcs.iter().copied().filter(|&f| !split_funcs.contains(f)));
    }
    roots
}

fn assign_ownership(
    module: &ParsedModule,
    split_entries: &BTreeMap<u32, SplitPoint>,
    split_func_set: &DenseBitSet,
    wbg: &WbindgenDescriptors,
    existing_slots: &BTreeMap<u32, u32>,
    main_reach: &Reachable,
    chunk_reach: &BTreeMap<String, Reachable>,
) -> (BTreeMap<u32, Owner>, BTreeMap<u32, Owner>) {
    let mut func_owner: BTreeMap<u32, Owner> = main_reach
        .funcs
        .iter()
        .filter(|&f| module.defined_func_offset(f).is_some())
        .map(|f| (f, Owner::Main))
        .collect();
    for (&f, point) in split_entries {
        func_owner.insert(f, Owner::Chunk(point.logical_name.clone()));
    }
    for def_idx in 0..module.bodies.len() {
        let f = module.num_imported_funcs + def_idx as u32;
        if func_owner.contains_key(&f) || wbg.pure_describe_funcs.contains(f) {
            continue;
        }
        let users: Vec<&str> = chunk_reach
            .iter()
            .filter_map(|(name, r)| r.funcs.contains(f).then_some(name.as_str()))
            .collect();
        match users.as_slice() {
            [] => {}
            [only] => {
                func_owner.insert(f, Owner::Chunk((*only).to_string()));
            }
            _ => {
                func_owner.insert(f, Owner::Shared);
            }
        }
    }

    let mut data_owner: BTreeMap<u32, Owner> =
        main_reach.data.iter().map(|d| (d, Owner::Main)).collect();

    // Keep orphan active table-0 targets AND all data/functions reachable from them in `main`.
    let orphan_table: DenseBitSet = existing_slots
        .values()
        .copied()
        .filter(|f| {
            !func_owner.contains_key(f)
                && !wbg.is_compile_time_descriptor(*f)
                && module.defined_func_offset(*f).is_some()
        })
        .collect();
    if !orphan_table.is_empty() {
        let extra = traverse_reachable(module, &orphan_table, split_func_set, &DenseBitSet::new());
        for f in extra.funcs {
            if module.defined_func_offset(f).is_some() && !wbg.pure_describe_funcs.contains(f) {
                func_owner.insert(f, Owner::Main);
            }
        }
        for d in extra.data {
            data_owner.insert(d, Owner::Main);
        }
    }

    for d in 0..module.data_segments.len() as u32 {
        if data_owner.contains_key(&d) {
            continue;
        }
        let users: Vec<&str> = chunk_reach
            .iter()
            .filter_map(|(name, r)| r.data.contains(d).then_some(name.as_str()))
            .collect();
        match users.as_slice() {
            [] if matches!(module.data_segments[d as usize].kind, ParsedDataKind::Active { .. }) => {
                data_owner.insert(d, Owner::Main);
            }
            [] => {}
            [only] => {
                data_owner.insert(d, Owner::Chunk((*only).to_string()));
            }
            _ => {
                data_owner.insert(d, Owner::Shared);
            }
        }
    }
    (func_owner, data_owner)
}

fn assign_dispatch_slots(
    module: &ParsedModule,
    split_entries: &BTreeMap<u32, SplitPoint>,
    existing_slots: &BTreeMap<u32, u32>,
) -> (DenseMap, DenseMap, TableType) {
    let mut all_table_slots = DenseMap::with_capacity(module.total_funcs() as usize);
    for (&slot, &func_idx) in existing_slots {
        if !all_table_slots.contains_key(func_idx) {
            all_table_slots.insert(func_idx, slot);
        }
    }
    let existing_table = module.primary_table_type();
    let max_existing = existing_slots.keys().next_back().map(|s| s + 1).unwrap_or(1);
    let mut next_slot = existing_table
        .map(|(_, _, t)| (t.initial as u32).max(max_existing))
        .unwrap_or(max_existing)
        .max(1);

    let mut ordered: Vec<(u32, &SplitPoint)> = split_entries.iter().map(|(&f, p)| (f, p)).collect();
    rune_core::sort::small_sort_unstable_by(&mut ordered, |a, b| {
        (&a.1.logical_name, &a.1.symbol, a.0) < (&b.1.logical_name, &b.1.symbol, b.0)
    });

    let mut dispatch_slots = DenseMap::with_capacity(module.total_funcs() as usize);
    for (func_idx, _) in ordered {
        let slot = all_table_slots.get(func_idx).unwrap_or_else(|| {
            let s = next_slot;
            next_slot += 1;
            s
        });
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
    (dispatch_slots, all_table_slots, table_type)
}

fn group_by_owner(
    logical_entries: &BTreeMap<String, DenseBitSet>,
    owners: &BTreeMap<u32, Owner>,
) -> (Vec<u32>, Vec<u32>, BTreeMap<String, Vec<u32>>) {
    let (mut main_v, mut shared_v) = (Vec::new(), Vec::new());
    let mut chunk_v: BTreeMap<String, Vec<u32>> =
        logical_entries.keys().map(|k| (k.clone(), Vec::new())).collect();
    for (&idx, owner) in owners {
        match owner {
            Owner::Main => main_v.push(idx),
            Owner::Shared => shared_v.push(idx),
            Owner::Chunk(name) => chunk_v.entry(name.clone()).or_default().push(idx),
        }
    }
    (main_v, shared_v, chunk_v)
}

fn traverse_reachable(
    module: &ParsedModule,
    roots: &DenseBitSet,
    stop: &DenseBitSet,
    exclude: &DenseBitSet,
) -> Reachable {
    let mut reach = Reachable {
        funcs: DenseBitSet::with_capacity_bits(module.total_funcs() as usize),
        data: DenseBitSet::with_capacity_bits(module.data_segments.len()),
    };
    let (mut f_q, mut d_q) = (VecDeque::new(), VecDeque::new());

    for r in roots {
        if !stop.contains(r) && !exclude.contains(r) && reach.funcs.insert(r) {
            f_q.push_back(r);
        }
    }
    while !f_q.is_empty() || !d_q.is_empty() {
        while let Some(f) = f_q.pop_front() {
            let Some(off) = module.defined_func_offset(f) else {
                continue;
            };
            let body = &module.bodies[off];
            for &callee in module.edges.direct_funcs(&body.direct_funcs) {
                if !stop.contains(callee)
                    && !exclude.contains(callee)
                    && reach.funcs.insert(callee)
                {
                    f_q.push_back(callee);
                }
            }
            for &d in module.edges.used_data(&body.used_data) {
                if (d as usize) < module.data_segments.len() && reach.data.insert(d) {
                    d_q.push_back(d);
                }
            }
            for reloc in &body.relocs {
                enqueue_reloc(
                    module,
                    reloc.entry.ty,
                    reloc.entry.index,
                    stop,
                    exclude,
                    &mut reach,
                    &mut f_q,
                    &mut d_q,
                );
            }
        }
        while let Some(d) = d_q.pop_front() {
            if let Some(seg) = module.data_segments.get(d as usize) {
                for reloc in &seg.relocs {
                    enqueue_reloc(
                        module,
                        reloc.entry.ty,
                        reloc.entry.index,
                        stop,
                        exclude,
                        &mut reach,
                        &mut f_q,
                        &mut d_q,
                    );
                }
            }
        }
    }
    reach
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
) {
    // `TypeIndexLeb` indexes the WASM type section directly (not the linking symbol table).
    if matches!(
        ty,
        RelocationType::TypeIndexLeb
            | RelocationType::TableNumberLeb
            | RelocationType::SectionOffsetI32
    ) {
        return;
    }
    match module.linking.symbols.get(index as usize) {
        Some(LinkingSymbol::Func { index: fn_idx, .. })
            if !stop.contains(*fn_idx)
                && !exclude.contains(*fn_idx)
                && reach.funcs.insert(*fn_idx) =>
        {
            f_q.push_back(*fn_idx);
        }
        Some(LinkingSymbol::Data { symbol: Some(def), .. })
            if (def.index as usize) < module.data_segments.len()
                && reach.data.insert(def.index) =>
        {
            d_q.push_back(def.index);
        }
        _ => {}
    }
}

fn sort_funcs_canonical(module: &ParsedModule, funcs: &mut [u32]) {
    rune_core::sort::small_sort_unstable_by(funcs, |a, b| {
        let na = module.func_names.get(a).map(String::as_str).unwrap_or("");
        let nb = module.func_names.get(b).map(String::as_str).unwrap_or("");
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