//! Whole-module reachability graph and partitioning into `main`, optional `shared`, and chunks.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use wasmparser::{ExternalKind, GlobalType, MemoryType, RefType, TableType};

use crate::CliError;
use crate::split::abi::{
    MAIN_IMPORT_MODULE, MAIN_MODULE_NAME, SHARED_CHUNK_NAME, SHARED_IMPORT_MODULE, SplitPoint,
};
use crate::split::reloc::{
    LinkingSymbol, ParsedDataKind, ParsedElementKind, ParsedModule, ParsedTable,
};

/// Ownership partition assigned to each function and data segment.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Owner {
    Main,
    Shared,
    Chunk(String),
}

/// Planned function import for an emitted module.
#[derive(Debug, Clone)]
pub struct PlannedFuncImport {
    pub input_func_idx: u32,
    pub module: String,
    pub name: String,
    pub input_type_idx: u32,
}

/// Planned global import for an emitted module.
#[derive(Debug, Clone)]
pub struct PlannedGlobalImport {
    pub input_global_idx: u32,
    pub module: String,
    pub name: String,
    pub ty: GlobalType,
}

/// Target of a planned export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannedExportTarget {
    Func(u32),
    Table(u32),
    Memory(u32),
    Global(u32),
    Tag(u32),
}

/// Planned export for an emitted module.
#[derive(Debug, Clone)]
pub struct PlannedExport {
    pub name: String,
    pub target: PlannedExportTarget,
}

/// Complete emission plan for one output WebAssembly module (`main`, `shared`, or feature chunk).
#[derive(Debug, Clone)]
pub struct ModulePlan {
    pub name: String,
    pub owner: Owner,
    pub imported_funcs: Vec<PlannedFuncImport>,
    pub imported_globals: Vec<PlannedGlobalImport>,
    pub import_memory: Option<(String, String, MemoryType)>,
    pub define_memory: Option<MemoryType>,
    pub import_table: Option<(String, String, TableType)>,
    pub define_table: Option<ParsedTable>,
    pub defined_globals: Vec<u32>,
    pub defined_funcs: Vec<u32>,
    pub trampolines: Vec<(u32, u32)>,
    pub exports: Vec<PlannedExport>,
    pub start_func: Option<u32>,
    pub active_elements: Vec<(u32, u32)>,
    pub data_segments: Vec<u32>,
    pub manifest_imports: Vec<String>,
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

struct ExportMaps {
    main_exports: Vec<PlannedExport>,
    main_func_names: BTreeMap<u32, String>,
    main_global_names: BTreeMap<u32, String>,
    shared_exports: Vec<PlannedExport>,
    shared_func_names: BTreeMap<u32, String>,
}

struct ChunkBuildCtx<'a> {
    module: &'a ParsedModule,
    existing_slots: &'a BTreeMap<u32, u32>,
    func_owner: &'a BTreeMap<u32, Owner>,
    dispatch_slots: &'a BTreeMap<u32, u32>,
    main_func_exports: &'a BTreeMap<u32, String>,
    main_global_exports: &'a BTreeMap<u32, String>,
    shared_func_exports: &'a BTreeMap<u32, String>,
    table_type: TableType,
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
    let main_reach = traverse_reachable(module, &main_roots, &split_func_set, &BTreeSet::new());

    let mut chunk_reach = BTreeMap::new();
    for (logical, entries) in &logical_entries {
        let mut stop = split_func_set.clone();
        for &e in entries {
            stop.remove(&e);
        }
        chunk_reach.insert(logical.clone(), traverse_reachable(module, entries, &stop, &main_reach.funcs));
    }

    let (func_owner, data_owner) = assign_ownership(
        module, &split_entries, &split_func_set, &existing_slots, &main_reach, &chunk_reach,
    );
    let (dispatch_slots, table_type) = assign_dispatch_slots(module, &split_entries, &existing_slots);

    let (mut main_funcs, mut shared_funcs, mut chunk_funcs) = group_by_owner(&logical_entries, &func_owner);
    sort_funcs_canonical(module, &mut main_funcs);
    sort_funcs_canonical(module, &mut shared_funcs);
    chunk_funcs.values_mut().for_each(|v| sort_funcs_canonical(module, v));

    let (mut main_data, mut shared_data, mut chunk_data) = group_by_owner(&logical_entries, &data_owner);
    sort_data_canonical(module, &mut main_data);
    sort_data_canonical(module, &mut shared_data);
    chunk_data.values_mut().for_each(|v| sort_data_canonical(module, v));

    let export_maps = plan_cross_module_exports(
        module, &split_func_set, &func_owner, &shared_funcs, &chunk_funcs,
    );
    let main = build_main_plan(
        module, &main_funcs, &main_data, export_maps.main_exports,
        &existing_slots, &func_owner, &dispatch_slots, table_type,
    )?;

    let empty_shared = BTreeMap::new();
    let shared_ctx = ChunkBuildCtx {
        module,
        existing_slots: &existing_slots,
        func_owner: &func_owner,
        dispatch_slots: &dispatch_slots,
        main_func_exports: &export_maps.main_func_names,
        main_global_exports: &export_maps.main_global_names,
        shared_func_exports: &empty_shared,
        table_type,
    };
    let shared = (!shared_funcs.is_empty() || !shared_data.is_empty())
        .then(|| {
            build_chunk_plan(
                &shared_ctx, SHARED_CHUNK_NAME, Owner::Shared,
                &shared_funcs, &shared_data, export_maps.shared_exports,
            )
        })
        .transpose()?;

    let chunk_ctx = ChunkBuildCtx { shared_func_exports: &export_maps.shared_func_names, ..shared_ctx };
    let mut chunks = Vec::new();
    for (logical, entries) in &logical_entries {
        let mut exports: Vec<PlannedExport> = entries
            .iter()
            .map(|&f| PlannedExport { name: split_entries[&f].symbol.clone(), target: PlannedExportTarget::Func(f) })
            .collect();
        exports.sort_by(|a, b| a.name.cmp(&b.name));
        let funcs = chunk_funcs.get(logical).map(Vec::as_slice).unwrap_or(&[]);
        let segs = chunk_data.get(logical).map(Vec::as_slice).unwrap_or(&[]);
        chunks.push(build_chunk_plan(&chunk_ctx, logical, Owner::Chunk(logical.clone()), funcs, segs, exports)?);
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
        if let Some(LinkingSymbol::Func { index, .. }) = module.linking.symbols.get(init.symbol_index as usize) {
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
            [only] => { func_owner.insert(f, Owner::Chunk((*only).to_string())); }
            _ => { func_owner.insert(f, Owner::Shared); }
        }
    }

    let orphan_table: BTreeSet<u32> = existing_slots
        .values()
        .copied()
        .filter(|f| !func_owner.contains_key(f) && module.defined_func_offset(*f).is_some())
        .collect();
    if !orphan_table.is_empty() {
        for f in traverse_reachable(module, &orphan_table, split_func_set, &BTreeSet::new()).funcs {
            if module.defined_func_offset(f).is_some() {
                func_owner.entry(f).or_insert(Owner::Main);
            }
        }
    }

    let mut data_owner: BTreeMap<u32, Owner> =
        main_reach.data.iter().copied().map(|d| (d, Owner::Main)).collect();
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
            [only] => { data_owner.insert(d, Owner::Chunk((*only).to_string())); }
            _ => { data_owner.insert(d, Owner::Shared); }
        }
    }
    (func_owner, data_owner)
}

fn assign_dispatch_slots(
    module: &ParsedModule,
    split_entries: &BTreeMap<u32, SplitPoint>,
    existing_slots: &BTreeMap<u32, u32>,
) -> (BTreeMap<u32, u32>, TableType) {
    let mut existing_func_to_slot = BTreeMap::new();
    for (&slot, &func_idx) in existing_slots {
        existing_func_to_slot.entry(func_idx).or_insert(slot);
    }
    let existing_table = module.primary_table_type();
    let max_existing = existing_slots.keys().next_back().map(|s| s + 1).unwrap_or(1);
    let mut next_slot = existing_table
        .map(|(_, _, t)| (t.initial as u32).max(max_existing))
        .unwrap_or(max_existing)
        .max(1);

    let mut ordered: Vec<(u32, &SplitPoint)> = split_entries.iter().map(|(&f, p)| (f, p)).collect();
    ordered.sort_by(|a, b| a.1.logical_name.cmp(&b.1.logical_name).then_with(|| a.1.symbol.cmp(&b.1.symbol)));

    let mut dispatch_slots = BTreeMap::new();
    for (func_idx, _) in ordered {
        let slot = existing_func_to_slot.get(&func_idx).copied().unwrap_or_else(|| {
            let s = next_slot;
            next_slot += 1;
            s
        });
        dispatch_slots.insert(func_idx, slot);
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
    (dispatch_slots, table_type)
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

fn plan_cross_module_exports(
    module: &ParsedModule,
    split_func_set: &BTreeSet<u32>,
    func_owner: &BTreeMap<u32, Owner>,
    shared_funcs: &[u32],
    chunk_funcs: &BTreeMap<String, Vec<u32>>,
) -> ExportMaps {
    let (mut main_needed_funcs, mut main_needed_globals, mut shared_needed_funcs) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());

    for &f in shared_funcs.iter().chain(chunk_funcs.values().flat_map(|v| v.iter())) {
        if let Some(off) = module.defined_func_offset(f) {
            let body = &module.bodies[off];
            for &callee in &body.direct_funcs {
                match func_owner.get(&callee) {
                    Some(Owner::Main) => { main_needed_funcs.insert(callee); }
                    Some(Owner::Shared) if func_owner.get(&f) != Some(&Owner::Shared) => {
                        shared_needed_funcs.insert(callee);
                    }
                    _ => {}
                }
            }
            main_needed_globals.extend(&body.used_globals);
        }
    }

    let (mut used_main, mut main_exports) = (BTreeSet::new(), Vec::new());
    let (mut main_func_names, mut main_global_names) = (BTreeMap::new(), BTreeMap::new());

    for exp in &module.exports {
        if exp.kind == ExternalKind::Func && split_func_set.contains(&exp.index) {
            continue;
        }
        let target = match exp.kind {
            ExternalKind::Func => PlannedExportTarget::Func(exp.index),
            ExternalKind::Table => PlannedExportTarget::Table(exp.index),
            ExternalKind::Memory => PlannedExportTarget::Memory(exp.index),
            ExternalKind::Global => PlannedExportTarget::Global(exp.index),
            ExternalKind::Tag => PlannedExportTarget::Tag(exp.index),
        };
        if used_main.insert(exp.name.clone()) {
            match target {
                PlannedExportTarget::Func(i) => { main_func_names.entry(i).or_insert_with(|| exp.name.clone()); }
                PlannedExportTarget::Global(i) => { main_global_names.entry(i).or_insert_with(|| exp.name.clone()); }
                _ => {}
            }
            main_exports.push(PlannedExport { name: exp.name.clone(), target });
        }
    }

    if module.primary_memory_type().is_some() && used_main.insert("memory".into()) {
        main_exports.push(PlannedExport { name: "memory".into(), target: PlannedExportTarget::Memory(0) });
    }
    if used_main.insert("__indirect_function_table".into()) {
        main_exports.push(PlannedExport { name: "__indirect_function_table".into(), target: PlannedExportTarget::Table(0) });
    }
    for (&g_idx, g_name) in &module.global_names {
        if g_name == "__stack_pointer" && !main_global_names.contains_key(&g_idx) && used_main.insert("__stack_pointer".into()) {
            main_global_names.insert(g_idx, "__stack_pointer".into());
            main_exports.push(PlannedExport { name: "__stack_pointer".into(), target: PlannedExportTarget::Global(g_idx) });
        }
    }
    for &f in &main_needed_funcs {
        if !main_func_names.contains_key(&f) {
            let base = module.func_names.get(&f).map(|s| format!("__rune_main_{s}")).unwrap_or_else(|| format!("__rune_main_fn_{f}"));
            let name = unique_export_name(&base, &mut used_main);
            main_func_names.insert(f, name.clone());
            main_exports.push(PlannedExport { name, target: PlannedExportTarget::Func(f) });
        }
    }
    for &g in &main_needed_globals {
        if !main_global_names.contains_key(&g) {
            let base = module.global_names.get(&g).cloned().unwrap_or_else(|| format!("__rune_main_global_{g}"));
            let name = unique_export_name(&base, &mut used_main);
            main_global_names.insert(g, name.clone());
            main_exports.push(PlannedExport { name, target: PlannedExportTarget::Global(g) });
        }
    }
    main_exports.sort_by(|a, b| a.name.cmp(&b.name));

    let (mut used_shared, mut shared_func_names, mut shared_exports) = (BTreeSet::new(), BTreeMap::new(), Vec::new());
    for &f in &shared_needed_funcs {
        let base = module.func_names.get(&f).map(|s| format!("__rune_shared_{s}")).unwrap_or_else(|| format!("__rune_shared_fn_{f}"));
        let name = unique_export_name(&base, &mut used_shared);
        shared_func_names.insert(f, name.clone());
        shared_exports.push(PlannedExport { name, target: PlannedExportTarget::Func(f) });
    }
    shared_exports.sort_by(|a, b| a.name.cmp(&b.name));

    ExportMaps { main_exports, main_func_names, main_global_names, shared_exports, shared_func_names }
}

fn traverse_reachable(
    module: &ParsedModule,
    roots: &BTreeSet<u32>,
    stop: &BTreeSet<u32>,
    exclude: &BTreeSet<u32>,
) -> Reachable {
    let mut reach = Reachable::default();
    let (mut f_q, mut d_q) = (VecDeque::new(), VecDeque::new());
    for &r in roots {
        if !stop.contains(&r) && !exclude.contains(&r) && reach.funcs.insert(r) {
            f_q.push_back(r);
        }
    }
    while !f_q.is_empty() || !d_q.is_empty() {
        while let Some(f) = f_q.pop_front() {
            let Some(off) = module.defined_func_offset(f) else { continue };
            let body = &module.bodies[off];
            for &callee in &body.direct_funcs {
                if !stop.contains(&callee) && !exclude.contains(&callee) && reach.funcs.insert(callee) {
                    f_q.push_back(callee);
                }
            }
            for &d in &body.used_data {
                if (d as usize) < module.data_segments.len() && reach.data.insert(d) {
                    d_q.push_back(d);
                }
            }
            for reloc in &body.relocs {
                enqueue_reloc(module, reloc.index, stop, exclude, &mut reach, &mut f_q, &mut d_q);
            }
        }
        while let Some(d) = d_q.pop_front() {
            if let Some(seg) = module.data_segments.get(d as usize) {
                for reloc in &seg.relocs {
                    enqueue_reloc(module, reloc.index, stop, exclude, &mut reach, &mut f_q, &mut d_q);
                }
            }
        }
    }
    reach
}

fn enqueue_reloc(
    module: &ParsedModule,
    sym_idx: u32,
    stop: &BTreeSet<u32>,
    exclude: &BTreeSet<u32>,
    reach: &mut Reachable,
    f_q: &mut VecDeque<u32>,
    d_q: &mut VecDeque<u32>,
) {
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Func { index, .. })
            if !stop.contains(index) && !exclude.contains(index) && reach.funcs.insert(*index) =>
        {
            f_q.push_back(*index);
        }
        Some(LinkingSymbol::Data { symbol: Some(def), .. })
            if (def.index as usize) < module.data_segments.len() && reach.data.insert(def.index) =>
        {
            d_q.push_back(def.index);
        }
        _ => {}
    }
}

fn build_main_plan(
    module: &ParsedModule,
    main_funcs: &[u32],
    main_data: &[u32],
    exports: Vec<PlannedExport>,
    existing_slots: &BTreeMap<u32, u32>,
    func_owner: &BTreeMap<u32, Owner>,
    dispatch_slots: &BTreeMap<u32, u32>,
    table_type: TableType,
) -> Result<ModulePlan, CliError> {
    let (mut host_funcs, mut trampolines) = (BTreeSet::new(), BTreeSet::new());
    for &f in main_funcs {
        if let Some(off) = module.defined_func_offset(f) {
            for &callee in &module.bodies[off].direct_funcs {
                if callee < module.num_imported_funcs {
                    host_funcs.insert(callee);
                } else if let Some(&slot) = dispatch_slots.get(&callee) {
                    trampolines.insert((callee, slot));
                }
            }
        }
    }
    for exp in &exports {
        if let PlannedExportTarget::Func(f) = exp.target {
            if f < module.num_imported_funcs {
                host_funcs.insert(f);
            }
        }
    }
    for g in &module.defined_globals {
        host_funcs.extend(g.init_funcs.iter().copied().filter(|&f| f < module.num_imported_funcs));
    }

    let mut active_elements = Vec::new();
    for (&slot, &func_idx) in existing_slots {
        if func_owner.get(&func_idx) == Some(&Owner::Main) || func_idx < module.num_imported_funcs {
            if func_idx < module.num_imported_funcs {
                host_funcs.insert(func_idx);
            }
            active_elements.push((slot, func_idx));
        }
    }

    let mut imported_funcs = collect_host_func_imports(module, &host_funcs);
    imported_funcs.sort_by(|a, b| a.module.cmp(&b.module).then_with(|| a.name.cmp(&b.name)));
    let imported_globals: Vec<PlannedGlobalImport> = (0..module.num_imported_globals)
        .filter_map(|g| module.imported_global(g).map(|(imp, ty)| PlannedGlobalImport {
            input_global_idx: g, module: imp.module.clone(), name: imp.name.clone(), ty,
        }))
        .collect();

    let (import_memory, define_memory) = match module.primary_memory_type() {
        Some((true, Some(imp), mem)) => (Some((imp.module.clone(), imp.name.clone(), mem)), None),
        Some((false, _, mem)) => (None, Some(mem)),
        _ => (None, None),
    };
    let (import_table, define_table) = match module.primary_table_type() {
        Some((true, Some(imp), _)) => (Some((imp.module.clone(), imp.name.clone(), table_type)), None),
        Some((false, _, _)) => (None, Some(ParsedTable {
            ty: table_type,
            init_expr: module.defined_tables.first().and_then(|t| t.init_expr.clone()),
        })),
        _ => (None, Some(ParsedTable { ty: table_type, init_expr: None })),
    };

    let mut manifest_imports: BTreeSet<String> = imported_funcs
        .iter().map(|i| i.module.clone())
        .chain(imported_globals.iter().map(|g| g.module.clone()))
        .collect();
    if let Some((m, _, _)) = &import_memory {
        manifest_imports.insert(m.clone());
    }

    Ok(ModulePlan {
        name: MAIN_MODULE_NAME.into(),
        owner: Owner::Main,
        imported_funcs,
        imported_globals,
        import_memory,
        define_memory,
        import_table,
        define_table,
        defined_globals: (0..module.defined_globals.len() as u32).map(|i| module.num_imported_globals + i).collect(),
        defined_funcs: main_funcs.to_vec(),
        trampolines: trampolines.into_iter().collect(),
        exports,
        start_func: module.start_func.filter(|f| func_owner.get(f) == Some(&Owner::Main)),
        active_elements,
        data_segments: main_data.to_vec(),
        manifest_imports: manifest_imports.into_iter().collect(),
    })
}

fn build_chunk_plan(
    ctx: &ChunkBuildCtx<'_>,
    name: &str,
    owner: Owner,
    owned_funcs: &[u32],
    owned_data: &[u32],
    exports: Vec<PlannedExport>,
) -> Result<ModulePlan, CliError> {
    let module = ctx.module;
    let (mut host_funcs, mut main_funcs, mut shared_funcs) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let (mut trampolines, mut needed_globals) = (BTreeSet::new(), BTreeSet::new());
    let mut needs_memory = owned_data.iter().any(|&d| matches!(module.data_segments[d as usize].kind, ParsedDataKind::Active { .. }));
    let mut needs_table = false;

    for &f in owned_funcs {
        if let Some(off) = module.defined_func_offset(f) {
            let body = &module.bodies[off];
            needs_memory |= body.uses_memory;
            needs_table |= !body.used_tables.is_empty();
            needed_globals.extend(&body.used_globals);
            for &callee in &body.direct_funcs {
                if callee < module.num_imported_funcs {
                    host_funcs.insert(callee);
                } else if ctx.func_owner.get(&callee) == Some(&owner) {
                } else if ctx.func_owner.get(&callee) == Some(&Owner::Main) {
                    main_funcs.insert(callee);
                } else if ctx.func_owner.get(&callee) == Some(&Owner::Shared) {
                    shared_funcs.insert(callee);
                } else if let Some(&slot) = ctx.dispatch_slots.get(&callee) {
                    trampolines.insert((callee, slot));
                    needs_table = true;
                }
            }
        }
    }

    let mut active_map = BTreeMap::new();
    for (&slot, &func_idx) in ctx.existing_slots {
        if ctx.func_owner.get(&func_idx) == Some(&owner) {
            active_map.insert(slot, func_idx);
        }
    }
    for (&func_idx, &slot) in ctx.dispatch_slots {
        if ctx.func_owner.get(&func_idx) == Some(&owner) {
            active_map.insert(slot, func_idx);
        }
    }
    needs_table |= !active_map.is_empty();

    let mut imported_funcs = collect_host_func_imports(module, &host_funcs);
    for f in main_funcs {
        imported_funcs.push(PlannedFuncImport {
            input_func_idx: f,
            module: MAIN_IMPORT_MODULE.into(),
            name: ctx.main_func_exports.get(&f).cloned().unwrap_or_else(|| format!("__rune_main_fn_{f}")),
            input_type_idx: module.func_type_index(f)?,
        });
    }
    for f in shared_funcs {
        imported_funcs.push(PlannedFuncImport {
            input_func_idx: f,
            module: SHARED_IMPORT_MODULE.into(),
            name: ctx.shared_func_exports.get(&f).cloned().unwrap_or_else(|| format!("__rune_shared_fn_{f}")),
            input_type_idx: module.func_type_index(f)?,
        });
    }
    imported_funcs.sort_by(|a, b| a.module.cmp(&b.module).then_with(|| a.name.cmp(&b.name)));

    let mut imported_globals: Vec<PlannedGlobalImport> = needed_globals
        .into_iter()
        .filter_map(|g| module.global_type(g).map(|ty| PlannedGlobalImport {
            input_global_idx: g,
            module: MAIN_IMPORT_MODULE.into(),
            name: ctx.main_global_exports.get(&g).cloned().unwrap_or_else(|| format!("__rune_main_global_{g}")),
            ty,
        }))
        .collect();
    imported_globals.sort_by(|a, b| a.module.cmp(&b.module).then_with(|| a.name.cmp(&b.name)));

    let import_memory = needs_memory
        .then(|| module.primary_memory_type())
        .flatten()
        .map(|(_, _, mem)| (MAIN_IMPORT_MODULE.into(), "memory".into(), mem));
    let import_table = needs_table
        .then(|| (MAIN_IMPORT_MODULE.into(), "__indirect_function_table".into(), ctx.table_type));

    let manifest_imports = collect_chunk_manifest_imports(
        &imported_funcs, &imported_globals, import_memory.is_some() || import_table.is_some(),
    );

    Ok(ModulePlan {
        name: name.into(),
        owner,
        imported_funcs,
        imported_globals,
        import_memory,
        define_memory: None,
        import_table,
        define_table: None,
        defined_globals: Vec::new(),
        defined_funcs: owned_funcs.to_vec(),
        trampolines: trampolines.into_iter().collect(),
        exports,
        start_func: None,
        active_elements: active_map.into_iter().collect(),
        data_segments: owned_data.to_vec(),
        manifest_imports,
    })
}

fn collect_host_func_imports(module: &ParsedModule, funcs: &BTreeSet<u32>) -> Vec<PlannedFuncImport> {
    funcs.iter().filter_map(|&f| {
        module.imported_func(f).map(|(imp, ty_idx)| PlannedFuncImport {
            input_func_idx: f, module: imp.module.clone(), name: imp.name.clone(), input_type_idx: ty_idx,
        })
    }).collect()
}

fn collect_chunk_manifest_imports(
    funcs: &[PlannedFuncImport],
    globals: &[PlannedGlobalImport],
    uses_main_mem_or_tab: bool,
) -> Vec<String> {
    let (mut uses_main, mut uses_shared, mut external) = (uses_main_mem_or_tab, false, BTreeSet::new());
    for m in funcs.iter().map(|i| i.module.as_str()).chain(globals.iter().map(|g| g.module.as_str())) {
        if m == MAIN_IMPORT_MODULE { uses_main = true; }
        else if m == SHARED_IMPORT_MODULE { uses_shared = true; }
        else { external.insert(m.to_string()); }
    }
    let mut out = Vec::new();
    if uses_main { out.push(MAIN_MODULE_NAME.into()); }
    if uses_shared { out.push(SHARED_CHUNK_NAME.into()); }
    out.extend(external);
    out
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
            ParsedDataKind::Active { memory_index, offset_const, .. } => (0u8, memory_index, offset_const.unwrap_or(u32::MAX)),
            ParsedDataKind::Passive => (1u8, 0, 0),
        };
        key(*a).cmp(&key(*b)).then_with(|| a.cmp(b))
    });
}

fn unique_export_name(base: &str, used: &mut BTreeSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    for n in 1u32.. {
        let candidate = format!("{base}_{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}