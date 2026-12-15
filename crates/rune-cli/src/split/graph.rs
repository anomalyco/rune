//! Whole-module reachability graph and ownership partitioning (`main`, `shared`, feature chunks).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use wasmparser::{ExternalKind, RefType, RelocationType, TableType};

use crate::CliError;
use crate::split::abi::{SHARED_CHUNK_NAME, SplitPoint};
use crate::split::plan::{
    ChunkBuildCtx, ModulePlan, PlannedExport, PlannedExportTarget, build_chunk_plan,
    build_main_plan, plan_cross_module_exports,
};
use crate::split::reloc::{LinkingSymbol, ParsedDataKind, ParsedElementKind, ParsedModule};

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

#[derive(Default)]
struct Reachable {
    funcs: BTreeSet<u32>,
    data: BTreeSet<u32>,
}

/// Builds the whole-module reachability graph and partitions functions, data, and table slots.
pub fn build_split_plan(module: &ParsedModule) -> Result<SplitPlan, CliError> {
    let split_entries = module.resolve_split_entries()?;
    let split_func_set: BTreeSet<u32> = split_entries.keys().copied().collect();

    let mut logical_entries: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for (&func_idx, point) in &split_entries {
        logical_entries.entry(point.logical_name.clone()).or_default().insert(func_idx);
    }

    let existing_slots = collect_active_table_slots(module);
    let main_roots = collect_main_roots(module, &split_func_set);
    // Include table targets reachable via indirect calls and `TableIndex*` relocations.
    let main_reach = traverse_reachable(
        module,
        &main_roots,
        &split_func_set,
        &BTreeSet::new(),
        Some(&existing_slots),
    );

    let mut chunk_reach = BTreeMap::new();
    for (logical, entries) in &logical_entries {
        let mut stop = split_func_set.clone();
        for &e in entries {
            stop.remove(&e);
        }
        chunk_reach.insert(
            logical.clone(),
            traverse_reachable(module, entries, &stop, &main_reach.funcs, Some(&existing_slots)),
        );
    }

    let (func_owner, data_owner) = assign_ownership(
        module,
        &split_entries,
        &split_func_set,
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
        &func_owner,
        &shared_funcs,
        &chunk_funcs,
    );
    let main = build_main_plan(
        module,
        &main_funcs,
        &main_data,
        export_maps.main_exports,
        &existing_slots,
        &all_table_slots,
        &func_owner,
        &dispatch_slots,
        table_type,
    )?;

    let empty_shared = BTreeMap::new();
    let shared_ctx = ChunkBuildCtx {
        module,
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
            .map(|&f| PlannedExport {
                name: split_entries[&f].symbol.clone(),
                target: PlannedExportTarget::Func(f),
            })
            .collect();
        exports.sort_by(|a, b| a.name.cmp(&b.name));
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

    Ok(SplitPlan { main, shared, chunks, dispatch_slots })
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

fn collect_main_roots(module: &ParsedModule, split_funcs: &BTreeSet<u32>) -> BTreeSet<u32> {
    let mut roots = BTreeSet::new();
    for exp in &module.exports {
        if exp.kind == ExternalKind::Func && !split_funcs.contains(&exp.index) {
            roots.insert(exp.index);
        }
    }
    if let Some(start) = module.start_func.filter(|f| !split_funcs.contains(f)) {
        roots.insert(start);
    }
    for init in &module.linking.init_funcs {
        if let Some(LinkingSymbol::Func { index, .. }) =
            module.linking.symbols.get(init.symbol_index as usize)
        {
            if !split_funcs.contains(index) {
                roots.insert(*index);
            }
        }
    }
    for g in &module.defined_globals {
        roots.extend(g.init_funcs.iter().copied().filter(|f| !split_funcs.contains(f)));
    }
    roots
}

fn assign_ownership(
    module: &ParsedModule,
    split_entries: &BTreeMap<u32, SplitPoint>,
    split_func_set: &BTreeSet<u32>,
    existing_slots: &BTreeMap<u32, u32>,
    main_reach: &Reachable,
    chunk_reach: &BTreeMap<String, Reachable>,
) -> (BTreeMap<u32, Owner>, BTreeMap<u32, Owner>) {
    let mut func_owner: BTreeMap<u32, Owner> = main_reach
        .funcs
        .iter()
        .copied()
        .filter(|&f| module.defined_func_offset(f).is_some())
        .map(|f| (f, Owner::Main))
        .collect();
    for (&f, point) in split_entries {
        func_owner.insert(f, Owner::Chunk(point.logical_name.clone()));
    }
    for def_idx in 0..module.bodies.len() {
        let f = module.num_imported_funcs + def_idx as u32;
        if func_owner.contains_key(&f) {
            continue;
        }
        let users: Vec<&str> = chunk_reach
            .iter()
            .filter_map(|(name, r)| r.funcs.contains(&f).then_some(name.as_str()))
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
        main_reach.data.iter().copied().map(|d| (d, Owner::Main)).collect();

    // Keep orphan active table-0 targets AND all data/functions reachable from them in `main`.
    let orphan_table: BTreeSet<u32> = existing_slots
        .values()
        .copied()
        .filter(|f| !func_owner.contains_key(f) && module.defined_func_offset(*f).is_some())
        .collect();
    if !orphan_table.is_empty() {
        let extra = traverse_reachable(
            module,
            &orphan_table,
            split_func_set,
            &BTreeSet::new(),
            Some(existing_slots),
        );
        for f in extra.funcs {
            if module.defined_func_offset(f).is_some() {
                func_owner.entry(f).or_insert(Owner::Main);
            }
        }
        for d in extra.data {
            data_owner.entry(d).or_insert(Owner::Main);
        }
    }

    for d in 0..module.data_segments.len() as u32 {
        if data_owner.contains_key(&d) {
            continue;
        }
        let users: Vec<&str> = chunk_reach
            .iter()
            .filter_map(|(name, r)| r.data.contains(&d).then_some(name.as_str()))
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
) -> (BTreeMap<u32, u32>, BTreeMap<u32, u32>, TableType) {
    let mut all_table_slots = BTreeMap::new();
    for (&slot, &func_idx) in existing_slots {
        all_table_slots.entry(func_idx).or_insert(slot);
    }
    let existing_table = module.primary_table_type();
    let max_existing = existing_slots.keys().next_back().map(|s| s + 1).unwrap_or(1);
    let mut next_slot = existing_table
        .map(|(_, _, t)| (t.initial as u32).max(max_existing))
        .unwrap_or(max_existing)
        .max(1);

    let mut ordered: Vec<(u32, &SplitPoint)> = split_entries.iter().map(|(&f, p)| (f, p)).collect();
    ordered.sort_by(|a, b| {
        a.1.logical_name
            .cmp(&b.1.logical_name)
            .then_with(|| a.1.symbol.cmp(&b.1.symbol))
    });

    let mut dispatch_slots = BTreeMap::new();
    for (func_idx, _) in ordered {
        let slot = all_table_slots.get(&func_idx).copied().unwrap_or_else(|| {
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
    logical_entries: &BTreeMap<String, BTreeSet<u32>>,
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
    roots: &BTreeSet<u32>,
    stop: &BTreeSet<u32>,
    exclude: &BTreeSet<u32>,
    table_slots: Option<&BTreeMap<u32, u32>>,
) -> Reachable {
    let mut reach = Reachable::default();
    let (mut f_q, mut d_q) = (VecDeque::new(), VecDeque::new());
    let mut seen_indirect_types = BTreeSet::new();

    for &r in roots {
        if !stop.contains(&r) && !exclude.contains(&r) && reach.funcs.insert(r) {
            f_q.push_back(r);
        }
    }
    while !f_q.is_empty() || !d_q.is_empty() {
        while let Some(f) = f_q.pop_front() {
            let Some(off) = module.defined_func_offset(f) else {
                continue;
            };
            let body = &module.bodies[off];
            for &callee in &body.direct_funcs {
                if !stop.contains(&callee)
                    && !exclude.contains(&callee)
                    && reach.funcs.insert(callee)
                {
                    f_q.push_back(callee);
                }
            }
            for &d in &body.used_data {
                if (d as usize) < module.data_segments.len() && reach.data.insert(d) {
                    d_q.push_back(d);
                }
            }
            if let Some(slots) = table_slots {
                for &ty_idx in &body.indirect_call_types {
                    if seen_indirect_types.insert(ty_idx) {
                        for &target_fn in slots.values() {
                            if !stop.contains(&target_fn)
                                && !exclude.contains(&target_fn)
                                && module.func_type_index(target_fn).ok() == Some(ty_idx)
                                && reach.funcs.insert(target_fn)
                            {
                                f_q.push_back(target_fn);
                            }
                        }
                    }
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
    stop: &BTreeSet<u32>,
    exclude: &BTreeSet<u32>,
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
            if !stop.contains(fn_idx)
                && !exclude.contains(fn_idx)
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
    funcs.sort_by(|a, b| {
        let na = module.func_names.get(a).map(String::as_str).unwrap_or("");
        let nb = module.func_names.get(b).map(String::as_str).unwrap_or("");
        na.cmp(nb).then_with(|| a.cmp(b))
    });
}

fn sort_data_canonical(module: &ParsedModule, segs: &mut [u32]) {
    segs.sort_by(|a, b| {
        let key = |d: u32| match module.data_segments[d as usize].kind {
            ParsedDataKind::Active { memory_index, offset_const, .. } => {
                (0u8, memory_index, offset_const.unwrap_or(u32::MAX))
            }
            ParsedDataKind::Passive => (1u8, 0, 0),
        };
        key(*a).cmp(&key(*b)).then_with(|| a.cmp(b))
    });
}