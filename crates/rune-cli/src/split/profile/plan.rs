//! Ownership partitioning, size-bounded `cold-N` chunk packing, and `Table(0)` placeholder-slot
//! planning for `rune split --profile`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use wasmparser::{RefType, RelocationType, TableType};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::{SHARED_CHUNK_NAME, SplitPoint};
use crate::split::dense::{DenseBitSet, DenseMap, SlotMap, check_dense_index, checked_dense_value};
use crate::split::graph::{
    OwnerSlot, SplitPlan, WbindgenDescriptors, classify_wbindgen_descriptors,
    collect_active_table_slots, collect_main_roots, func_slot, group_by_owner,
    is_table_index_reloc, sort_data_canonical, sort_funcs_canonical, traverse_reachable,
};
use crate::split::names::DenseNames;
use crate::split::plan::{
    ChunkBuildCtx, PlannedExport, PlannedExportTarget, bucket_chunk_table_slots, build_chunk_plan,
    build_main_plan, plan_cross_module_exports,
};
use crate::split::profile::{PlaceholderStub, ProfileSplitPlan};
use crate::split::reloc::{LinkingSymbol, ParsedDataKind, ParsedModule};
use crate::split::shared_guard::collect_shared_indirect_guard;

/// Builds a profile-guided [`ProfileSplitPlan`] for `module`.
///
/// Composes with explicit `.rune_split_points` when present: explicit feature chunks keep their
/// own logical names and async-only boundaries, while cold functions reachable from `main` (and
/// functions shared by `>= 2` explicit chunks) are packed into size-bounded `cold-N` chunks with
/// `Table(0)` placeholder stubs in `main`.
pub fn build_profile_split_plan(
    module: &ParsedModule,
    hot_from_profile: &DenseBitSet,
    max_chunk_bytes: u64,
) -> Result<ProfileSplitPlan, CliError> {
    if max_chunk_bytes == 0 {
        return Err(CliError::new("--max-chunk-bytes must be at least 1"));
    }
    if module.primary_table_type().is_some_and(|(_, _, t)| t.table64) {
        return Err(CliError::new("`rune split --profile` does not support `table64` modules"));
    }

    let total_funcs = module.total_funcs() as usize;
    let split_entries: BTreeMap<u32, SplitPoint> = if module.has_split_points_section {
        module.resolve_split_entries()?
    } else {
        BTreeMap::new()
    };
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
    let empty = DenseBitSet::new();

    // Reachability of the `main` side (stopping at explicit `#[rune::split]` boundaries).
    let main_side = traverse_reachable(module, &main_roots, &empty, &split_func_set, &empty)?;

    // Reachability of explicit `#[rune::split]` chunks (excluding `main_side`).
    let mut explicit_names: Vec<String> = Vec::with_capacity(logical_entries.len());
    let mut explicit_reach = Vec::with_capacity(logical_entries.len());
    let mut stop = split_func_set.clone();
    let mut cleared = Vec::new();
    for (logical, entries) in &logical_entries {
        for e in entries {
            if stop.remove(e) {
                cleared.push(e);
            }
        }
        let reach = traverse_reachable(module, entries, &empty, &stop, &main_side.funcs)?;
        for e in cleared.drain(..) {
            stop.insert(e);
        }
        explicit_names.push(logical.clone());
        explicit_reach.push(reach);
    }

    // Track ICF-folded duplicates so they are never emitted into any module.
    let mut icf_dups = DenseBitSet::new();
    for &(dup, _) in &module.icf_redirects {
        icf_dups.insert(dup);
    }

    // Compute live set including orphan active table slots and orphan active data segments.
    let mut live_roots = main_roots.clone();
    live_roots.union_with(&split_func_set);
    for (_, f) in existing_slots.iter() {
        if !wbg.is_compile_time_descriptor(f) {
            live_roots.insert(f);
        }
    }
    let active_data_roots: DenseBitSet = module
        .data_segments
        .iter()
        .enumerate()
        .filter(|(_, s)| matches!(s.kind, ParsedDataKind::Active { .. }))
        .map(|(i, _)| i as u32)
        .collect();
    let live = traverse_reachable(module, &live_roots, &active_data_roots, &empty, &empty)?;

    let hot = collect_hot_set(
        module,
        &main_roots,
        &split_func_set,
        &wbg,
        hot_from_profile,
        &live.funcs,
        &icf_dups,
    );

    // Assign explicit-chunk-exclusive functions first; multi-explicit and remaining live funcs go cold.
    let num_explicit = explicit_names.len();
    let mut func_slots = vec![OwnerSlot::Unassigned; module.bodies.len()];
    for f in hot.iter() {
        if let Some(off) = module.defined_func_offset(f) {
            func_slots[off] = OwnerSlot::Main;
        }
    }
    let mut cold_pool_set = DenseBitSet::with_capacity_bits(total_funcs);
    for (idx, reach) in explicit_reach.iter().enumerate() {
        let owner = OwnerSlot::Chunk(idx as u32);
        for f in reach.funcs.iter() {
            if wbg.is_compile_time_descriptor(f) || icf_dups.contains(f) {
                continue;
            }
            if let Some(off) = module.defined_func_offset(f) {
                match func_slots[off] {
                    OwnerSlot::Unassigned if !cold_pool_set.contains(f) => func_slots[off] = owner,
                    OwnerSlot::Chunk(_) => {
                        func_slots[off] = OwnerSlot::Unassigned;
                        cold_pool_set.insert(f);
                    }
                    OwnerSlot::Unassigned | OwnerSlot::Main | OwnerSlot::Shared => {}
                }
            }
        }
    }
    for (&f, point) in &split_entries {
        if let Some(off) = module.defined_func_offset(f) {
            let idx = explicit_names.binary_search(&point.logical_name).map_err(|_| {
                error_fmt(format_args!("missing explicit chunk `{}`", point.logical_name))
            })?;
            func_slots[off] = OwnerSlot::Chunk(idx as u32);
            cold_pool_set.remove(f);
        }
    }
    for f in live.funcs.iter() {
        if wbg.is_compile_time_descriptor(f) || icf_dups.contains(f) {
            continue;
        }
        if let Some(off) = module.defined_func_offset(f)
            && func_slots[off] == OwnerSlot::Unassigned
        {
            cold_pool_set.insert(f);
        }
    }

    // Data segments reachable from `main` functions (data -> data closure ONLY, never pulling cold funcs).
    let mut data_slots = vec![OwnerSlot::Unassigned; module.data_segments.len()];
    let main_data_set = collect_data_closure_for_funcs(module, hot.iter(), &empty);
    for d in main_data_set.iter() {
        data_slots[d as usize] = OwnerSlot::Main;
    }

    // Pack cold functions (and their newly claimed data segments) into size-bounded `cold-N` chunks.
    let mut cold_funcs: Vec<u32> = cold_pool_set.iter().collect();
    sort_funcs_canonical(module, &mut cold_funcs);
    let cold_buckets = pack_cold_chunks(module, &cold_funcs, &main_data_set, max_chunk_bytes);

    let mut chunk_names = explicit_names;
    let used_names: BTreeSet<String> = chunk_names.iter().cloned().collect();
    let mut next_cold_num = 0usize;
    let cold_start_idx = num_explicit;
    for bucket in &cold_buckets {
        let name = loop {
            let candidate = format!("cold-{next_cold_num}");
            next_cold_num += 1;
            if !used_names.contains(&candidate) {
                break candidate;
            }
        };
        let c_idx = chunk_names.len() as u32;
        chunk_names.push(name);
        for &f in bucket {
            if let Some(off) = module.defined_func_offset(f) {
                func_slots[off] = OwnerSlot::Chunk(c_idx);
            }
        }
    }
    let num_chunks = chunk_names.len();

    assign_profile_data_slots(module, num_chunks, &func_slots, &main_data_set, &mut data_slots);

    let (mut main_funcs, mut shared_funcs, func_off, mut chunk_funcs) =
        group_by_owner(num_chunks, module.num_imported_funcs, &func_slots);
    sort_funcs_canonical(module, &mut main_funcs);
    sort_funcs_canonical(module, &mut shared_funcs);
    for c in 0..num_chunks {
        sort_funcs_canonical(module, &mut chunk_funcs[func_off[c]..func_off[c + 1]]);
    }
    let (mut main_data, mut shared_data, data_off, mut chunk_data) =
        group_by_owner(num_chunks, 0, &data_slots);
    sort_data_canonical(module, &mut main_data);
    sort_data_canonical(module, &mut shared_data);
    for c in 0..num_chunks {
        sort_data_canonical(module, &mut chunk_data[data_off[c]..data_off[c + 1]]);
    }

    let (dispatch_slots, all_table_slots, table_type, stubs, loader_slot) =
        assign_profile_table_slots(
            module,
            &split_func_set,
            &wbg,
            &existing_slots,
            &func_slots,
            &data_slots,
            cold_start_idx as u32,
        )?;

    let export_maps = plan_cross_module_exports(
        module, &split_func_set, &wbg, &func_slots,
        &shared_funcs, &func_off, &chunk_funcs, &shared_data, &data_off, &chunk_data,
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

    let shared_indirect = collect_shared_indirect_guard(
        module, &main_funcs, &main.defined_globals, &main_data,
        &func_slots, &shared_funcs, &existing_slots, table_type.table64,
    )?;
    let mut active_table_slots = bucket_chunk_table_slots(
        num_chunks, module.num_imported_funcs, &wbg, &func_slots, &existing_slots, &dispatch_slots,
    );
    let empty_shared = DenseNames::new();
    let shared_ctx = ChunkBuildCtx {
        module,
        wbg: &wbg,
        shared_indirect: &shared_indirect,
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
                std::mem::take(&mut active_table_slots[0]),
            )
        })
        .transpose()?;

    let chunk_ctx = ChunkBuildCtx {
        shared_func_exports: &export_maps.shared_func_names,
        ..shared_ctx
    };
    let mut chunks = Vec::with_capacity(num_chunks);
    for (chunk_idx, name) in chunk_names.iter().enumerate() {
        let mut exports: Vec<PlannedExport> = if let Some(entries) = logical_entries.get(name) {
            entries
                .iter()
                .map(|f| PlannedExport {
                    name: split_entries[&f].symbol.clone(),
                    target: PlannedExportTarget::Func(f),
                })
                .collect()
        } else {
            Vec::new()
        };
        rune_core::sort::small_sort_unstable_by(&mut exports, |a, b| a.name < b.name);
        let split_syms: Vec<String> = exports.iter().map(|e| e.name.clone()).collect();
        let funcs = &chunk_funcs[func_off[chunk_idx]..func_off[chunk_idx + 1]];
        let segs = &chunk_data[data_off[chunk_idx]..data_off[chunk_idx + 1]];
        chunks.push(build_chunk_plan(
            &chunk_ctx,
            name,
            OwnerSlot::Chunk(chunk_idx as u32),
            funcs,
            segs,
            exports,
            split_syms,
            std::mem::take(&mut active_table_slots[chunk_idx + 1]),
        )?);
    }

    Ok(ProfileSplitPlan {
        plan: SplitPlan { main, shared, chunks, dispatch_slots: dispatch_slots.iter().collect() },
        stubs,
        loader_slot,
    })
}

fn collect_hot_set(
    module: &ParsedModule,
    main_roots: &DenseBitSet,
    split_func_set: &DenseBitSet,
    wbg: &WbindgenDescriptors,
    hot_from_profile: &DenseBitSet,
    live_funcs: &DenseBitSet,
    icf_dups: &DenseBitSet,
) -> DenseBitSet {
    let mut hot = DenseBitSet::with_capacity_bits(module.total_funcs() as usize);
    hot.union_with(main_roots);
    hot.union_with(&wbg.generic_import_shims);
    hot.union_with(&wbg.pure_describe_funcs);
    for f in hot_from_profile.iter() {
        if live_funcs.contains(f) && !split_func_set.contains(f) && !icf_dups.contains(f) {
            hot.insert(f);
        }
    }
    // Keep any function referencing `wasm-bindgen` marker imports or passive data segments in `main`
    // (marker imports cannot cross split boundaries; `memory.init`/`data.drop` index local segments).
    for (def_idx, body) in module.bodies.iter().enumerate() {
        let f = module.num_imported_funcs + def_idx as u32;
        if split_func_set.contains(f) || icf_dups.contains(f) || !live_funcs.contains(f) {
            continue;
        }
        let touches_marker = !wbg.marker_imports.is_empty()
            && module
                .edges
                .direct_funcs(&body.direct_funcs)
                .iter()
                .any(|&c| wbg.marker_imports.contains(c));
        let touches_passive = body.uses_bulk_data
            && module.edges.used_data(&body.used_data).iter().any(|&d| {
                module
                    .data_segments
                    .get(d as usize)
                    .is_some_and(|s| matches!(s.kind, ParsedDataKind::Passive))
            });
        if touches_marker || touches_passive {
            hot.insert(f);
        }
    }
    for f in split_func_set.iter() {
        hot.remove(f);
    }
    for f in icf_dups.iter() {
        hot.remove(f);
    }
    hot
}

fn collect_data_closure_for_funcs(
    module: &ParsedModule,
    funcs: impl IntoIterator<Item = u32>,
    exclude: &DenseBitSet,
) -> DenseBitSet {
    let mut visited = DenseBitSet::with_capacity_bits(module.data_segments.len());
    let mut queue = VecDeque::new();
    for f in funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        for &d in module.edges.used_data(&body.used_data) {
            if (d as usize) < module.data_segments.len() && !exclude.contains(d) && visited.insert(d) {
                queue.push_back(d);
            }
        }
        for reloc in &body.relocs {
            if let Some(d) = reloc_data_segment(module, reloc.entry.ty, reloc.entry.index)
                && !exclude.contains(d)
                && visited.insert(d)
            {
                queue.push_back(d);
            }
        }
    }
    drain_data_closure(module, exclude, &mut visited, &mut queue);
    visited
}

fn drain_data_closure(
    module: &ParsedModule,
    exclude: &DenseBitSet,
    visited: &mut DenseBitSet,
    queue: &mut VecDeque<u32>,
) {
    while let Some(d) = queue.pop_front() {
        let Some(seg) = module.data_segments.get(d as usize) else { continue };
        for reloc in &seg.relocs {
            if let Some(next) = reloc_data_segment(module, reloc.entry.ty, reloc.entry.index)
                && !exclude.contains(next)
                && visited.insert(next)
            {
                queue.push_back(next);
            }
        }
    }
}

fn reloc_data_segment(module: &ParsedModule, ty: RelocationType, sym_idx: u32) -> Option<u32> {
    if matches!(
        ty,
        RelocationType::TypeIndexLeb
            | RelocationType::TableNumberLeb
            | RelocationType::SectionOffsetI32
    ) {
        return None;
    }
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Data { symbol: Some(def), .. })
            if (def.index as usize) < module.data_segments.len() =>
        {
            Some(def.index)
        }
        _ => None,
    }
}

fn pack_cold_chunks(
    module: &ParsedModule,
    cold_funcs: &[u32],
    main_data: &DenseBitSet,
    max_chunk_bytes: u64,
) -> Vec<Vec<u32>> {
    if cold_funcs.is_empty() {
        return Vec::new();
    }
    let mut buckets: Vec<Vec<u32>> = Vec::new();
    let mut cur: Vec<u32> = Vec::new();
    let mut cur_bytes = 0u64;
    let mut claimed_data = main_data.clone();
    let mut queue = VecDeque::new();

    for &f in cold_funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        let fn_bytes = (body.body_range.len() as u64).saturating_add(16);

        queue.clear();
        let mut new_data_bytes = 0u64;
        for &d in module.edges.used_data(&body.used_data) {
            if (d as usize) < module.data_segments.len() && claimed_data.insert(d) {
                queue.push_back(d);
            }
        }
        for reloc in &body.relocs {
            if let Some(d) = reloc_data_segment(module, reloc.entry.ty, reloc.entry.index)
                && claimed_data.insert(d)
            {
                queue.push_back(d);
            }
        }
        while let Some(d) = queue.pop_front() {
            let seg = &module.data_segments[d as usize];
            new_data_bytes = new_data_bytes.saturating_add(seg.data.len() as u64).saturating_add(16);
            for reloc in &seg.relocs {
                if let Some(next) = reloc_data_segment(module, reloc.entry.ty, reloc.entry.index)
                    && claimed_data.insert(next)
                {
                    queue.push_back(next);
                }
            }
        }

        let item_bytes = fn_bytes.saturating_add(new_data_bytes);
        if !cur.is_empty() && cur_bytes.saturating_add(item_bytes) > max_chunk_bytes {
            buckets.push(std::mem::take(&mut cur));
            cur_bytes = 0;
        }
        cur.push(f);
        cur_bytes = cur_bytes.saturating_add(item_bytes);
    }
    if !cur.is_empty() {
        buckets.push(cur);
    }
    buckets
}

fn assign_profile_data_slots(
    module: &ParsedModule,
    num_chunks: usize,
    func_slots: &[OwnerSlot],
    main_data: &DenseBitSet,
    data_slots: &mut [OwnerSlot],
) {
    let mut per_chunk: Vec<Vec<u32>> = vec![Vec::new(); num_chunks];
    for (off, &slot) in func_slots.iter().enumerate() {
        if let OwnerSlot::Chunk(c) = slot {
            per_chunk[c as usize].push(module.num_imported_funcs + off as u32);
        }
    }
    for (c, funcs) in per_chunk.iter().enumerate() {
        if funcs.is_empty() {
            continue;
        }
        let owner = OwnerSlot::Chunk(c as u32);
        let reach = collect_data_closure_for_funcs(module, funcs.iter().copied(), main_data);
        for d in reach.iter() {
            match data_slots[d as usize] {
                OwnerSlot::Unassigned => data_slots[d as usize] = owner,
                OwnerSlot::Chunk(prev) if prev != c as u32 => {
                    data_slots[d as usize] = OwnerSlot::Shared;
                }
                _ => {}
            }
        }
    }
    // Keep any orphan active data segment (and its transitive data closure) in `main`.
    let mut orphan_visited = DenseBitSet::new();
    let mut queue = VecDeque::new();
    for (d, seg) in module.data_segments.iter().enumerate() {
        if data_slots[d] == OwnerSlot::Unassigned && matches!(seg.kind, ParsedDataKind::Active { .. }) {
            orphan_visited.insert(d as u32);
            queue.push_back(d as u32);
        }
    }
    if !queue.is_empty() {
        drain_data_closure(module, &DenseBitSet::new(), &mut orphan_visited, &mut queue);
        for d in orphan_visited.iter() {
            data_slots[d as usize] = OwnerSlot::Main;
        }
    }
}

#[allow(clippy::type_complexity)]
fn assign_profile_table_slots(
    module: &ParsedModule,
    split_func_set: &DenseBitSet,
    wbg: &WbindgenDescriptors,
    existing_slots: &SlotMap,
    func_slots: &[OwnerSlot],
    data_slots: &[OwnerSlot],
    cold_start_idx: u32,
) -> Result<(DenseMap, Arc<DenseMap>, TableType, Vec<PlaceholderStub>, Option<u32>), CliError> {
    let total_funcs = module.total_funcs() as usize;
    let imported = module.num_imported_funcs;
    let mut all_table_slots = DenseMap::with_capacity(total_funcs);
    let mut max_existing = existing_slots.max_end.max(1);
    let mut stubs = Vec::new();
    let mut stub_slots = DenseBitSet::new();

    for (slot, func_idx) in existing_slots.iter() {
        check_dense_index(func_idx, total_funcs, "active element function")?;
        let slot = checked_dense_value(slot as usize, "table slot")?;
        if !all_table_slots.contains_key(func_idx) {
            all_table_slots.insert(func_idx, slot);
        }
        max_existing = max_existing.max(slot + 1);
        if !wbg.is_compile_time_descriptor(func_idx)
            && let OwnerSlot::Chunk(c) = func_slot(imported, func_slots, func_idx)
            && c >= cold_start_idx
            && stub_slots.insert(slot)
        {
            stubs.push(PlaceholderStub {
                slot,
                chunk_idx: c,
                input_type_idx: module.func_type_index(func_idx)?,
            });
        }
    }

    // Collect every chunk-owned function referenced directly (or via data reloc) from a different owner.
    let mut needs_dispatch = split_func_set.clone();
    let mut mark_cross = |caller_owner: OwnerSlot, callee: u32| {
        if callee < imported || wbg.is_compile_time_descriptor(callee) {
            return;
        }
        let target_owner = func_slot(imported, func_slots, callee);
        if matches!(target_owner, OwnerSlot::Chunk(_)) && target_owner != caller_owner {
            needs_dispatch.insert(callee);
        }
    };
    for (off, &owner) in func_slots.iter().enumerate() {
        if owner == OwnerSlot::Unassigned {
            continue;
        }
        let body = &module.bodies[off];
        for &callee in module.edges.direct_funcs(&body.direct_funcs) {
            mark_cross(owner, callee);
        }
        for reloc in &body.relocs {
            if (matches!(
                reloc.entry.ty,
                RelocationType::FunctionIndexLeb
                    | RelocationType::FunctionIndexI32
                    | RelocationType::FunctionOffsetI32
                    | RelocationType::FunctionOffsetI64
            ) || is_table_index_reloc(reloc.entry.ty))
                && let Some(LinkingSymbol::Func { index, .. }) =
                    module.linking.symbols.get(reloc.entry.index as usize)
            {
                mark_cross(owner, *index);
            }
        }
    }
    for (d, &owner) in data_slots.iter().enumerate() {
        if owner == OwnerSlot::Unassigned {
            continue;
        }
        for reloc in &module.data_segments[d].relocs {
            if (matches!(
                reloc.entry.ty,
                RelocationType::FunctionIndexI32
                    | RelocationType::FunctionOffsetI32
                    | RelocationType::FunctionOffsetI64
            ) || is_table_index_reloc(reloc.entry.ty))
                && let Some(LinkingSymbol::Func { index, .. }) =
                    module.linking.symbols.get(reloc.entry.index as usize)
            {
                mark_cross(owner, *index);
            }
        }
    }

    let existing_table = module.primary_table_type();
    let table_initial = match existing_table {
        Some((_, _, t)) => u32::try_from(t.initial).map_err(|_| {
            error_fmt(format_args!("primary table initial size {} exceeds u32", t.initial))
        })?,
        None => 0,
    };
    let mut next_slot = table_initial.max(max_existing).max(1);
    let mut alloc_slot = |what: &str| -> Result<u32, CliError> {
        let s = next_slot;
        next_slot = next_slot
            .checked_add(1)
            .filter(|&n| n != u32::MAX)
            .ok_or_else(|| error_fmt(format_args!("table slot overflow assigning {what}")))?;
        Ok(s)
    };

    let mut dispatch_slots = DenseMap::with_capacity(total_funcs);
    for func_idx in needs_dispatch.iter() {
        check_dense_index(func_idx, total_funcs, "dispatch function")?;
        let slot = match all_table_slots.get(func_idx) {
            Some(s) => s,
            None => alloc_slot("dispatch slot")?,
        };
        dispatch_slots.insert(func_idx, slot);
        all_table_slots.insert(func_idx, slot);
        if let OwnerSlot::Chunk(c) = func_slot(imported, func_slots, func_idx)
            && c >= cold_start_idx
            && stub_slots.insert(slot)
        {
            stubs.push(PlaceholderStub {
                slot,
                chunk_idx: c,
                input_type_idx: module.func_type_index(func_idx)?,
            });
        }
    }

    stubs.sort_unstable_by_key(|s| s.slot);
    let loader_slot = if stubs.is_empty() {
        None
    } else {
        Some(alloc_slot("profile loader slot")?)
    };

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
    Ok((dispatch_slots, Arc::new(all_table_slots), table_type, stubs, loader_slot))
}
