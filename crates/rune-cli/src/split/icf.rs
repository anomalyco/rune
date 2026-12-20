//! Whole-module relocation-aware identical code folding (ICF) before split partitioning.
//!
//! Runs after [`crate::split::reloc::parse_wasm_module`] and before
//! [`crate::split::graph::build_split_plan`] so duplicate monomorphizations fold once across the
//! entire module (including across lazy split chunks) before bridge exports are synthesized.
//! Address-taken functions keep distinct `Table(0)` slots via
//! [`crate::split::reloc::LinkingMetadata::sym_table_slots`], preserving function-pointer
//! inequality (`std::ptr::fn_addr_eq`) while sharing one canonical body.

use std::collections::{BTreeMap, VecDeque};
use std::hash::Hasher;

use rune_core::fx::{FxHashMap, FxHasher};
use wasmparser::{
    BinaryReader, BlockType, ExternalKind, FuncType, Operator, OperatorsReader, RelocationType,
    SymbolFlags,
};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::SplitPoint;
use crate::split::dense::{DenseBitSet, DenseMap, check_dense_index, checked_dense_value};
use crate::split::graph::{
    SlotMap, WBINDGEN_DESCRIBE_GENERIC_IMPORT, WBINDGEN_DESCRIBE_IMPORT,
    WBINDGEN_PLACEHOLDER_MODULE,
};
use crate::split::reloc::{
    BodyReloc, LinkingSymbol, ParsedElementKind, ParsedFuncBody, ParsedModule,
};

const MAX_ICF_PASSES: usize = 4;
const SELF_FUNC_MARKER: u32 = u32::MAX;

struct IcfCtx<'a> {
    canon_types: Vec<u32>,
    func_slots: DenseMap,
    split_entries: &'a BTreeMap<u32, SplitPoint>,
}

/// Folds semantically identical non-pinned defined functions in place, recording per-symbol
/// pre-ICF `Table(0)` slots and `(duplicate, canonical)` redirect pairs for the emitter.
pub(super) fn fold_identical_funcs(module: &mut ParsedModule) -> Result<(), CliError> {
    if module.bodies.len() < 2 || module.bodies.len() != module.defined_func_types.len() {
        return Ok(());
    }
    let Some(total_funcs) = u32::try_from(module.bodies.len())
        .ok()
        .and_then(|n| module.num_imported_funcs.checked_add(n))
        .filter(|&n| n < SELF_FUNC_MARKER)
    else {
        return Ok(());
    };
    let split_entries = module.resolve_split_entries()?;
    let (existing_slots, func_slots) = collect_pre_icf_slots(module, total_funcs)?;
    let (pinned, main_roots) = collect_pinned(module, total_funcs, &split_entries, &existing_slots)?;
    let canon_types = intern_types(&module.types);
    let mut canon: Vec<u32> = (0..total_funcs).collect();

    let non_leaves = fold_leaves(module, &pinned, &canon_types, &mut canon);
    let ctx = IcfCtx { canon_types, func_slots, split_entries: &split_entries };
    if non_leaves.len() >= 2 {
        fold_non_leaves(module, &ctx, &non_leaves, &mut canon)?;
    }
    compress_canon(&mut canon);
    if canon.iter().enumerate().any(|(idx, &c)| c as usize != idx) {
        let func_slots = ctx.func_slots;
        apply_folds(module, &canon, &func_slots, &main_roots, &split_entries);
    }
    Ok(())
}

fn collect_pre_icf_slots(module: &ParsedModule, total_funcs: u32) -> Result<(SlotMap, DenseMap), CliError> {
    let total = total_funcs as usize;
    let elems: usize = module
        .elements
        .iter()
        .filter(|e| matches!(e.kind, ParsedElementKind::Active { table_index: 0, offset_const: Some(_) }))
        .map(|e| e.funcs.len())
        .sum();
    let mut existing = SlotMap::new(elems.saturating_mul(2).saturating_add(4096));
    for elem in &module.elements {
        if let ParsedElementKind::Active { table_index: 0, offset_const: Some(base) } = elem.kind {
            for (i, &func_idx) in elem.funcs.iter().enumerate() {
                check_dense_index(func_idx, total, "element segment function")?;
                let slot = u32::try_from(i)
                    .ok()
                    .and_then(|n| base.checked_add(n))
                    .filter(|&s| s != u32::MAX)
                    .ok_or_else(|| error_fmt(format_args!("active element segment slot overflow at base {base} + {i}")))?;
                existing.insert(slot, func_idx);
            }
        }
    }
    if existing.is_empty() {
        return Ok((existing, DenseMap::new()));
    }
    let mut func_slots = DenseMap::with_capacity(total);
    for (slot, func_idx) in existing.iter() {
        let slot = checked_dense_value(slot as usize, "table slot")?;
        if !func_slots.contains_key(func_idx) { func_slots.insert(func_idx, slot); }
    }
    Ok((existing, func_slots))
}

fn collect_pinned(
    module: &ParsedModule,
    total_funcs: u32,
    split_entries: &BTreeMap<u32, SplitPoint>,
    existing_slots: &SlotMap,
) -> Result<(DenseBitSet, DenseBitSet), CliError> {
    let total = total_funcs as usize;
    let (mut pinned, mut main_roots) =
        (DenseBitSet::with_capacity_bits(total), DenseBitSet::with_capacity_bits(total));
    let (mut markers, mut generics) = (DenseBitSet::new(), DenseBitSet::new());

    for f in 0..module.num_imported_funcs {
        pinned.insert(f);
        if let Some((imp, _)) = module.imported_func(f) && imp.module == WBINDGEN_PLACEHOLDER_MODULE {
            if imp.name == WBINDGEN_DESCRIBE_IMPORT {
                markers.insert(f);
            } else if imp.name == WBINDGEN_DESCRIBE_GENERIC_IMPORT {
                markers.insert(f);
                generics.insert(f);
            }
        }
    }
    for &f in split_entries.keys() {
        check_dense_index(f, total, "split-point function")?;
        pinned.insert(f);
    }
    for exp in &module.exports {
        if exp.kind == ExternalKind::Func {
            pin_root(exp.index, total, "exported function", split_entries, &mut pinned, &mut main_roots)?;
        }
    }
    if let Some(start) = module.start_func {
        pin_root(start, total, "start function", split_entries, &mut pinned, &mut main_roots)?;
    }
    for init in &module.linking.init_funcs {
        if let Some(LinkingSymbol::Func { index, .. }) = module.linking.symbols.get(init.symbol_index as usize) {
            pin_root(*index, total, "init function", split_entries, &mut pinned, &mut main_roots)?;
        }
    }
    for g in &module.defined_globals {
        for &f in &g.init_funcs {
            pin_root(f, total, "global init function", split_entries, &mut pinned, &mut main_roots)?;
        }
    }
    for tab in &module.defined_tables {
        if let Some(init) = &tab.init_expr {
            for op in OperatorsReader::new(BinaryReader::new(init, 0)) {
                if let Ok(Operator::RefFunc { function_index }) = op && (function_index as usize) < total {
                    pinned.insert(function_index);
                }
            }
        }
    }

    let mut table_reloc_funcs = DenseBitSet::with_capacity_bits(total);
    let mut reloc_scratch = Vec::new();
    for (def_idx, body) in module.bodies.iter().enumerate() {
        let f = module.num_imported_funcs + def_idx as u32;
        if body.body_range.end > module.raw.len()
            || body.ops_start < body.body_range.start
            || body.ops_start > body.body_range.end
        {
            pinned.insert(f);
            continue;
        }
        let locals_len = body.ops_start - body.body_range.start;
        if (!markers.is_empty()
            && module.edges.direct_funcs(&body.direct_funcs).iter().any(|&c| markers.contains(c)))
            || has_bad_relocs(body, locals_len, &mut reloc_scratch)
        {
            pinned.insert(f);
        }
        if !generics.is_empty()
            && !split_entries.contains_key(&f)
            && module.edges.direct_calls(&body.direct_calls).iter().any(|&c| generics.contains(c))
        {
            main_roots.insert(f);
        }
        for reloc in &body.relocs {
            let ty = reloc.entry.ty;
            if is_table_index_reloc(ty) {
                record_defined_func_sym(module, reloc.entry.index, total, &mut table_reloc_funcs);
            } else if code_reloc_tag(ty).is_none() {
                pinned.insert(f);
                if matches!(ty, RelocationType::FunctionOffsetI32 | RelocationType::FunctionOffsetI64) {
                    record_defined_func_sym(module, reloc.entry.index, total, &mut pinned);
                }
            } else if !markers.is_empty()
                && matches!(ty, RelocationType::FunctionIndexLeb | RelocationType::FunctionIndexI32)
                && let Some(LinkingSymbol::Func { index, .. }) = module.linking.symbols.get(reloc.entry.index as usize)
                && markers.contains(*index)
            {
                pinned.insert(f);
            }
        }
    }
    for seg in &module.data_segments {
        for reloc in &seg.relocs {
            if is_table_index_reloc(reloc.entry.ty) {
                record_defined_func_sym(module, reloc.entry.index, total, &mut table_reloc_funcs);
            } else if matches!(
                reloc.entry.ty,
                RelocationType::FunctionIndexLeb | RelocationType::FunctionIndexI32
                    | RelocationType::FunctionOffsetI32 | RelocationType::FunctionOffsetI64
            ) {
                record_defined_func_sym(module, reloc.entry.index, total, &mut pinned);
            }
        }
    }
    for elem in &module.elements {
        if matches!(
            elem.kind,
            ParsedElementKind::Passive
                | ParsedElementKind::Active { offset_const: None, .. }
                | ParsedElementKind::Active { table_index: 1.., .. }
        ) {
            for &f in &elem.funcs {
                if (f as usize) < total { pinned.insert(f); }
            }
        }
    }
    // Pin orphan active `Table(0)` entries (no explicit `TableIndex*` reloc) so folding never pulls
    // an unrelocated `main`-only callback into a lazy chunk.
    for (_, func_idx) in existing_slots.iter() {
        if !table_reloc_funcs.contains(func_idx) { pinned.insert(func_idx); }
    }
    Ok((pinned, main_roots))
}

fn pin_root(
    func_idx: u32,
    total: usize,
    kind: &str,
    split_entries: &BTreeMap<u32, SplitPoint>,
    pinned: &mut DenseBitSet,
    main_roots: &mut DenseBitSet,
) -> Result<(), CliError> {
    check_dense_index(func_idx, total, kind)?;
    pinned.insert(func_idx);
    if !split_entries.contains_key(&func_idx) { main_roots.insert(func_idx); }
    Ok(())
}

fn record_defined_func_sym(module: &ParsedModule, sym_idx: u32, total: usize, out: &mut DenseBitSet) {
    if let Some(LinkingSymbol::Func { flags, index, .. }) = module.linking.symbols.get(sym_idx as usize)
        && !flags.contains(SymbolFlags::UNDEFINED)
        && (*index as usize) < total
    {
        out.insert(*index);
    }
}

fn has_bad_relocs(body: &ParsedFuncBody, locals_len: usize, scratch: &mut Vec<(usize, usize)>) -> bool {
    let body_len = body.body_range.len();
    if body.relocs.len() <= 1 {
        return body.relocs.first().is_some_and(|r| {
            r.body_offset < locals_len
                || r.body_offset.checked_add(r.entry.ty.extent()).is_none_or(|e| e > body_len)
        });
    }
    scratch.clear();
    for r in &body.relocs {
        let Some(end) = r.body_offset.checked_add(r.entry.ty.extent()) else { return true };
        if r.body_offset < locals_len || end > body_len { return true; }
        scratch.push((r.body_offset, end));
    }
    if !scratch.is_sorted_by_key(|&(start, _)| start) {
        scratch.sort_unstable_by_key(|&(start, end)| (start, end));
    }
    scratch.windows(2).any(|w| w[0].1 > w[1].0)
}

fn intern_types(types: &[FuncType]) -> Vec<u32> {
    let mut by_sig: FxHashMap<&FuncType, u32> = FxHashMap::default();
    types.iter().enumerate().map(|(i, ty)| *by_sig.entry(ty).or_insert(i as u32)).collect()
}

fn fold_leaves(
    module: &ParsedModule,
    pinned: &DenseBitSet,
    canon_types: &[u32],
    canon: &mut [u32],
) -> Vec<u32> {
    let mut seen: FxHashMap<(u32, &[u8]), u32> = FxHashMap::default();
    let mut non_leaves = Vec::new();
    for (def_idx, body) in module.bodies.iter().enumerate() {
        let f = module.num_imported_funcs + def_idx as u32;
        let Some(&ct) = canon_types.get(module.defined_func_types[def_idx] as usize) else { continue };
        if pinned.contains(f) { continue; }
        if body.direct_funcs.is_empty() && body.relocs.is_empty() && body.used_types.is_empty() {
            let key = (ct, &module.raw[body.body_range.clone()]);
            if let Some(&rep) = seen.get(&key) { canon[f as usize] = rep; } else { seen.insert(key, f); }
        } else {
            non_leaves.push(f);
        }
    }
    non_leaves
}

fn fold_non_leaves(
    module: &ParsedModule,
    ctx: &IcfCtx<'_>,
    non_leaves: &[u32],
    canon: &mut [u32],
) -> Result<(), CliError> {
    let mut buckets: FxHashMap<u64, Vec<(u32, usize, usize)>> = FxHashMap::default();
    let (mut norm_buf, mut reloc_scratch) = (Vec::new(), Vec::new());
    for _ in 0..MAX_ICF_PASSES {
        buckets.clear();
        norm_buf.clear();
        let mut merged = 0usize;
        for &f in non_leaves {
            if canon[f as usize] != f { continue; }
            let start = norm_buf.len();
            if !normalize_body(module, ctx, f, canon, &mut reloc_scratch, &mut norm_buf)? {
                norm_buf.truncate(start);
                continue;
            }
            let end = norm_buf.len();
            let mut hasher = FxHasher::default();
            hasher.write(&norm_buf[start..end]);
            let bucket = buckets.entry(hasher.finish()).or_default();
            let matched = bucket
                .iter()
                .find(|&&(_, rs, re)| norm_buf[rs..re] == norm_buf[start..end])
                .map(|&(rep, _, _)| rep);
            if let Some(rep) = matched {
                norm_buf.truncate(start);
                canon[f as usize] = rep;
                merged += 1;
            } else {
                bucket.push((f, start, end));
            }
        }
        if merged == 0 { break; }
        compress_canon(canon);
    }
    Ok(())
}

fn normalize_body(
    module: &ParsedModule,
    ctx: &IcfCtx<'_>,
    cur_func: u32,
    canon: &[u32],
    reloc_scratch: &mut Vec<BodyReloc>,
    out: &mut Vec<u8>,
) -> Result<bool, CliError> {
    let def_idx = (cur_func - module.num_imported_funcs) as usize;
    let Some(&ct) = ctx.canon_types.get(module.defined_func_types[def_idx] as usize) else {
        return Ok(false);
    };
    let body = &module.bodies[def_idx];
    let (body_start, raw_body) = (body.body_range.start, &module.raw[body.body_range.clone()]);
    out.extend_from_slice(&ct.to_le_bytes());
    push_slice(0xFE, &raw_body[..body.ops_start - body_start], out);

    let sorted: &[BodyReloc] = if body.relocs.is_sorted_by_key(|r| r.body_offset) {
        &body.relocs
    } else {
        reloc_scratch.clear();
        reloc_scratch.extend_from_slice(&body.relocs);
        reloc_scratch.sort_unstable_by_key(|r| r.body_offset);
        reloc_scratch.as_slice()
    };
    let reader = BinaryReader::new(&module.raw[body.ops_start..body.body_range.end], body.ops_start);
    let mut ops = OperatorsReader::new(reader).into_iter_with_offsets().peekable();
    let mut rel_cur = 0usize;
    while let Some(item) = ops.next() {
        let (op, start) = item.map_err(|e| error_fmt(format_args!("failed to decode operators: {e}")))?;
        let end = match ops.peek() {
            Some(Ok((_, next))) => *next,
            Some(Err(e)) => return Err(error_fmt(format_args!("failed to decode operators: {e}"))),
            None => body.body_range.end,
        };
        let (rel_start, rel_end) = (start - body_start, end - body_start);
        if sorted.get(rel_cur).is_some_and(|r| r.body_offset < rel_end) {
            out.push(0x01);
            let mut pos = rel_start;
            while let Some(reloc) = sorted.get(rel_cur) && reloc.body_offset < rel_end {
                let r_start = reloc.body_offset;
                let Some(r_end) = r_start.checked_add(reloc.entry.ty.extent()) else { return Ok(false); };
                if r_start < pos || r_end > rel_end { return Ok(false); }
                push_slice(0x10, &raw_body[pos..r_start], out);
                if !write_norm_reloc(module, ctx, reloc, &raw_body[r_start..r_end], (cur_func, canon), out) {
                    return Ok(false);
                }
                pos = r_end;
                rel_cur += 1;
            }
            push_slice(0x10, &raw_body[pos..rel_end], out);
            out.push(0x1F);
        } else {
            out.push(0x00);
            if !write_norm_op(&op, &raw_body[rel_start..rel_end], (cur_func, canon), &ctx.canon_types, out) {
                return Ok(false);
            }
        }
    }
    Ok(rel_cur == sorted.len())
}

fn write_norm_reloc(
    module: &ParsedModule,
    ctx: &IcfCtx<'_>,
    reloc: &BodyReloc,
    raw_slice: &[u8],
    cur_canon: (u32, &[u32]),
    out: &mut Vec<u8>,
) -> bool {
    let (cur_func, canon) = cur_canon;
    let entry = reloc.entry;
    let Some(tag) = code_reloc_tag(entry.ty) else { return false };
    out.push(0x11);
    out.push(tag);
    match tag {
        1 | 2 => match module.linking.symbols.get(entry.index as usize) {
            Some(LinkingSymbol::Func { flags, .. }) if is_weak_undef(*flags) => push_u32(0, entry.index, out),
            Some(LinkingSymbol::Func { index, .. }) => push_u32(1, norm_func(*index, cur_func, canon), out),
            _ => return false,
        },
        3..=6 => match module.linking.symbols.get(entry.index as usize) {
            Some(LinkingSymbol::Func { flags, .. }) if is_weak_undef(*flags) => push_u32(0, 0, out),
            Some(LinkingSymbol::Func { index, .. }) => {
                if let Some(slot) = ctx.func_slots.get(*index) {
                    push_u32(1, slot, out);
                } else if ctx.split_entries.contains_key(index) {
                    push_u32(2, *index, out);
                } else {
                    return false;
                }
            }
            _ => return false,
        },
        7 => {
            let Some(&ct) = ctx.canon_types.get(entry.index as usize) else { return false };
            out.extend_from_slice(&ct.to_le_bytes());
        }
        8 | 9 => match module.linking.symbols.get(entry.index as usize) {
            Some(LinkingSymbol::Global { index, .. }) => out.extend_from_slice(&index.to_le_bytes()),
            _ => return false,
        },
        10 => {}
        11..=16 => match module.linking.symbols.get(entry.index as usize) {
            Some(LinkingSymbol::Data { symbol: Some(def), .. })
                if (def.index as usize) < module.data_segments.len() =>
            {
                out.push(1);
                out.extend_from_slice(&def.index.to_le_bytes());
                out.extend_from_slice(&def.offset.to_le_bytes());
                out.extend_from_slice(&entry.addend.to_le_bytes());
            }
            Some(LinkingSymbol::Data { .. }) => {
                out.push(0);
                out.extend_from_slice(raw_slice);
            }
            _ => return false,
        },
        _ => return false,
    }
    true
}

fn write_norm_op(
    op: &Operator<'_>,
    raw_op: &[u8],
    cur_canon: (u32, &[u32]),
    canon_types: &[u32],
    out: &mut Vec<u8>,
) -> bool {
    let (cur_func, canon) = cur_canon;
    match op {
        Operator::Call { function_index } => push_u32(0x01, norm_func(*function_index, cur_func, canon), out),
        Operator::ReturnCall { function_index } => push_u32(0x02, norm_func(*function_index, cur_func, canon), out),
        Operator::RefFunc { function_index } => push_u32(0x03, norm_func(*function_index, cur_func, canon), out),
        Operator::CallIndirect { type_index, table_index } => {
            let Some(&ct) = canon_types.get(*type_index as usize) else { return false };
            push_u32(0x04, ct, out);
            out.extend_from_slice(&table_index.to_le_bytes());
        }
        Operator::ReturnCallIndirect { type_index, table_index } => {
            let Some(&ct) = canon_types.get(*type_index as usize) else { return false };
            push_u32(0x05, ct, out);
            out.extend_from_slice(&table_index.to_le_bytes());
        }
        Operator::Block { blockty: BlockType::FuncType(ty) }
        | Operator::Loop { blockty: BlockType::FuncType(ty) }
        | Operator::If { blockty: BlockType::FuncType(ty) } => {
            let Some(&ct) = canon_types.get(*ty as usize) else { return false };
            let tag = match op {
                Operator::Block { .. } => 0x06,
                Operator::Loop { .. } => 0x07,
                _ => 0x08,
            };
            push_u32(tag, ct, out);
        }
        _ => push_slice(0x00, raw_op, out),
    }
    true
}

fn apply_folds(
    module: &mut ParsedModule,
    canon: &[u32],
    func_slots: &DenseMap,
    main_roots: &DenseBitSet,
    split_entries: &BTreeMap<u32, SplitPoint>,
) {
    let mut redirects = Vec::new();
    let mut in_folded = DenseBitSet::with_capacity_bits(canon.len());
    let mut groups: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (idx, &rep) in canon.iter().enumerate() {
        let f = idx as u32;
        if rep != f {
            redirects.push((f, rep));
            in_folded.insert(f);
            in_folded.insert(rep);
            groups.entry(rep).or_insert_with(|| vec![rep]).push(f);
        }
    }
    let new_names = choose_canonical_names(module, &groups, main_roots, split_entries);
    let linking = &mut module.linking;
    for (sym_idx, sym) in linking.symbols.iter_mut().enumerate() {
        if let LinkingSymbol::Func { flags, index, .. } = sym && !flags.contains(SymbolFlags::UNDEFINED) {
            if in_folded.contains(*index)
                && let Some(slot) = func_slots.get(*index)
                && let Ok(sym_u32) = u32::try_from(sym_idx)
            {
                linking.sym_table_slots.insert(sym_u32, slot);
            }
            if let Some(&rep) = canon.get(*index as usize) { *index = rep; }
        }
    }
    for elem in &mut module.elements { remap_slice(&mut elem.funcs, canon); }
    remap_slice(&mut module.edges.direct_funcs, canon);
    remap_slice(&mut module.edges.direct_calls, canon);
    remap_slice(&mut module.edges.ref_funcs, canon);
    for (f, name) in new_names { module.func_names.insert(f, name); }
    module.icf_redirects = redirects;
}

fn choose_canonical_names(
    module: &ParsedModule,
    groups: &BTreeMap<u32, Vec<u32>>,
    main_roots: &DenseBitSet,
    split_entries: &BTreeMap<u32, SplitPoint>,
) -> Vec<(u32, String)> {
    let mut main_reach: Option<DenseBitSet> = None;
    let mut out = Vec::new();
    for (&canon, members) in groups {
        let (mut has_any, mut best_shared): (bool, Option<&str>) = (false, None);
        for &m in members {
            if let Some(name) = module.func_names.get(m) {
                has_any = true;
                if is_safe_shared_name(name) && best_shared.is_none_or(|cur| name < cur) {
                    best_shared = Some(name);
                }
            }
        }
        if !has_any { continue; }
        let chosen = if let Some(name) = best_shared {
            name.to_string()
        } else {
            let reach = main_reach
                .get_or_insert_with(|| compute_main_reachable(module, main_roots, split_entries));
            let best_main = members
                .iter()
                .filter(|&&m| reach.contains(m))
                .filter_map(|&m| module.func_names.get(m))
                .min();
            best_main.map_or_else(|| format!("__rune_icf_{canon}"), str::to_string)
        };
        out.push((canon, chosen));
    }
    out
}

fn compute_main_reachable(
    module: &ParsedModule,
    main_roots: &DenseBitSet,
    split_entries: &BTreeMap<u32, SplitPoint>,
) -> DenseBitSet {
    let total = module.total_funcs() as usize;
    let (mut seen_f, mut seen_d) = (
        DenseBitSet::with_capacity_bits(total),
        DenseBitSet::with_capacity_bits(module.data_segments.len()),
    );
    let (mut fq, mut dq) = (VecDeque::new(), VecDeque::new());
    for r in main_roots {
        if !split_entries.contains_key(&r) && (r as usize) < total && seen_f.insert(r) { fq.push_back(r); }
    }
    while !fq.is_empty() || !dq.is_empty() {
        while let Some(f) = fq.pop_front() {
            let Some(off) = module.defined_func_offset(f) else { continue };
            let body = &module.bodies[off];
            for &c in module.edges.direct_funcs(&body.direct_funcs) {
                if !split_entries.contains_key(&c) && (c as usize) < total && seen_f.insert(c) { fq.push_back(c); }
            }
            for &d in module.edges.used_data(&body.used_data) {
                if (d as usize) < module.data_segments.len() && seen_d.insert(d) { dq.push_back(d); }
            }
            for reloc in &body.relocs {
                push_reloc_reach(module, reloc.entry.ty, reloc.entry.index, split_entries, (&mut seen_f, &mut fq), (&mut seen_d, &mut dq));
            }
        }
        while let Some(d) = dq.pop_front() {
            if let Some(seg) = module.data_segments.get(d as usize) {
                for reloc in &seg.relocs {
                    push_reloc_reach(module, reloc.entry.ty, reloc.entry.index, split_entries, (&mut seen_f, &mut fq), (&mut seen_d, &mut dq));
                }
            }
        }
    }
    seen_f
}

fn push_reloc_reach(
    module: &ParsedModule,
    ty: RelocationType,
    index: u32,
    split_entries: &BTreeMap<u32, SplitPoint>,
    funcs: (&mut DenseBitSet, &mut VecDeque<u32>),
    data: (&mut DenseBitSet, &mut VecDeque<u32>),
) {
    if matches!(ty, RelocationType::TypeIndexLeb | RelocationType::TableNumberLeb | RelocationType::SectionOffsetI32) {
        return;
    }
    match module.linking.symbols.get(index as usize) {
        Some(LinkingSymbol::Func { flags, index: fn_idx, .. })
            if !is_weak_undef(*flags)
                && !split_entries.contains_key(fn_idx)
                && (*fn_idx as usize) < module.total_funcs() as usize
                && funcs.0.insert(*fn_idx) => funcs.1.push_back(*fn_idx),
        Some(LinkingSymbol::Data { symbol: Some(def), .. })
            if (def.index as usize) < module.data_segments.len() && data.0.insert(def.index) => {
            data.1.push_back(def.index);
        }
        _ => {}
    }
}

fn is_safe_shared_name(name: &str) -> bool {
    if name.contains('<') || name.contains("$LT$") || name.contains("$u3c$") || name.contains("{{") {
        return false;
    }
    if name.starts_with("core::") || name.starts_with("alloc::") || name.starts_with("std::")
        || name.starts_with("rune::") || name.starts_with("rune_")
    {
        return true;
    }
    let Some(rest) = name.strip_prefix("_ZN") else { return false };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let Ok(len) = rest[..digits].parse::<usize>() else { return false };
    let Some(krate) = rest.get(digits..digits.saturating_add(len)) else { return false };
    matches!(krate, "core" | "alloc" | "std" | "rune") || krate.starts_with("rune_")
}

fn norm_func(callee: u32, cur_func: u32, canon: &[u32]) -> u32 {
    let mut c = callee;
    while let Some(&next) = canon.get(c as usize) {
        if next == c { break; }
        c = next;
    }
    if c == cur_func { SELF_FUNC_MARKER } else { c }
}

fn compress_canon(canon: &mut [u32]) {
    for idx in 0..canon.len() {
        let mut c = canon[idx];
        while canon[c as usize] != c { c = canon[c as usize]; }
        canon[idx] = c;
    }
}

fn remap_slice(items: &mut [u32], canon: &[u32]) {
    for item in items {
        if let Some(&rep) = canon.get(*item as usize) { *item = rep; }
    }
}

fn is_weak_undef(flags: SymbolFlags) -> bool {
    flags.contains(SymbolFlags::UNDEFINED) && flags.contains(SymbolFlags::BINDING_WEAK)
}

fn is_table_index_reloc(ty: RelocationType) -> bool {
    matches!(code_reloc_tag(ty), Some(3..=6))
}

fn code_reloc_tag(ty: RelocationType) -> Option<u8> {
    Some(match ty {
        RelocationType::FunctionIndexLeb => 1,
        RelocationType::FunctionIndexI32 => 2,
        RelocationType::TableIndexSleb => 3,
        RelocationType::TableIndexI32 => 4,
        RelocationType::TableIndexSleb64 => 5,
        RelocationType::TableIndexI64 => 6,
        RelocationType::TypeIndexLeb => 7,
        RelocationType::GlobalIndexLeb => 8,
        RelocationType::GlobalIndexI32 => 9,
        RelocationType::TableNumberLeb => 10,
        RelocationType::MemoryAddrLeb => 11,
        RelocationType::MemoryAddrSleb => 12,
        RelocationType::MemoryAddrI32 => 13,
        RelocationType::MemoryAddrLeb64 => 14,
        RelocationType::MemoryAddrSleb64 => 15,
        RelocationType::MemoryAddrI64 => 16,
        _ => return None,
    })
}

fn push_u32(tag: u8, value: u32, out: &mut Vec<u8>) {
    out.push(tag);
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_slice(tag: u8, bytes: &[u8], out: &mut Vec<u8>) {
    out.push(tag);
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}
