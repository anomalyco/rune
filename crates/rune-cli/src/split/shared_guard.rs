//! Sound fallback guard for `call_indirect` targets sourced through WebAssembly globals.
//!
//! LLVM `--emit-relocs` attaches `TableIndex*` relocations only to `CODE` and `DATA`, not to the
//! `Global` section, and `ParsedGlobal::init_funcs` tracks only `ref.func`. An `i32` global
//! initialized to a `Shared` active `Table(0)` slot (or an imported / unresolved-const global)
//! could therefore hand a `Shared` slot index to a chunk with no `CODE`/`DATA` relocation to
//! `shared`. Normal globals such as `__stack_pointer` sit outside `Table(0)` and leave both sets
//! empty.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;

use wasmparser::{BinaryReader, ExternalKind, Operator, OperatorsReader, RelocationType, ValType};

use crate::CliError;
use crate::split::dense::{DenseBitSet, SlotMap, check_dense_index};
use crate::split::graph::{OwnerSlot, func_slot};
use crate::split::plan::SPLIT_GUARD_PREFIX;
use crate::split::reloc::{
    BodyReloc, LinkingSymbol, ParsedElemItem, ParsedElementKind, ParsedFuncBody, ParsedModule,
};

#[derive(Default)]
pub(super) struct SharedIndirectGuard {
    /// `FuncType` indices (including structurally identical aliases) of `Shared` active `Table(0)`
    /// slots reachable via `main`-read or exported globals.
    main_leaked_types: DenseBitSet,
    /// Globals whose initial value matches a `Shared` active `Table(0)` slot or has unknown index
    /// provenance (imported or unresolvable const initializer) while `shared` owns a table slot.
    shared_or_unknown_globals: DenseBitSet,
    /// `main`-owned functions that touch a global in `shared_or_unknown_globals`, execute a
    /// `call_indirect` matching `main_leaked_types`, or transitively reference another such func.
    main_tainted_funcs: DenseBitSet,
}

impl SharedIndirectGuard {
    #[inline]
    pub(super) fn is_tainted_main_func(&self, func_idx: u32) -> bool {
        self.main_tainted_funcs.contains(func_idx)
    }

    #[inline]
    pub(super) fn body_matches(&self, module: &ParsedModule, body: &ParsedFuncBody) -> bool {
        if self.main_leaked_types.is_empty()
            && self.shared_or_unknown_globals.is_empty()
            && self.main_tainted_funcs.is_empty()
        {
            return false;
        }
        if !self.main_leaked_types.is_empty()
            && module
                .edges
                .indirect_call_types(&body.indirect_call_types)
                .iter()
                .any(|&ty| self.main_leaked_types.contains(ty))
        {
            return true;
        }
        if !self.shared_or_unknown_globals.is_empty()
            && (module
                .edges
                .used_globals(&body.used_globals)
                .iter()
                .any(|&g| self.shared_or_unknown_globals.contains(g))
                || body.relocs.iter().any(|r| {
                    reloc_global_target(module, r.entry.ty, r.entry.index)
                        .is_some_and(|g| self.shared_or_unknown_globals.contains(g))
                }))
        {
            return true;
        }
        !self.main_tainted_funcs.is_empty()
            && (module
                .edges
                .direct_funcs(&body.direct_funcs)
                .iter()
                .any(|&f| self.main_tainted_funcs.contains(f))
                || body.relocs.iter().any(|r| {
                    reloc_func_target(module, r.entry.ty, r.entry.index)
                        .is_some_and(|f| self.main_tainted_funcs.contains(f))
                }))
    }
}

#[derive(Clone, Copy)]
enum GlobalVal {
    NonIndex,
    Const(u32),
    Unknown,
}

/// Returns `main`-kept globals that demoted `Shared` functions may safely reference.
///
/// Excludes prunable `__rune_split_guard_*` defined globals and any global whose initial value
/// matches a `Shared` active `Table(0)` slot or has unknown index provenance while `shared` owns
/// a `Table(0)` slot.
pub(super) fn collect_demotable_globals(
    module: &ParsedModule,
    func_slots: &[OwnerSlot],
) -> DenseBitSet {
    let base = module.num_imported_globals;
    let total_globals = base as usize + module.defined_globals.len();
    let mut safe = DenseBitSet::with_capacity_bits(total_globals);
    if total_globals == 0 {
        return safe;
    }
    let mut guards = DenseBitSet::new();
    for exp in &module.exports {
        if exp.kind == ExternalKind::Global
            && exp.name.starts_with(SPLIT_GUARD_PREFIX)
            && exp.index >= base
            && (exp.index as usize) < total_globals
        {
            guards.insert(exp.index);
        }
    }
    let table64 = module.primary_table_type().is_some_and(|(_, _, t)| t.table64);
    let (shared_slots, has_dynamic_shared) = if has_table_index_global(module, table64) {
        collect_shared_table_slots(module, func_slots)
    } else {
        (BTreeSet::new(), false)
    };
    let values = (!shared_slots.is_empty() || has_dynamic_shared)
        .then(|| eval_global_values(module, table64));
    for idx in 0..total_globals {
        let g = idx as u32;
        if guards.contains(g) || module.global_type(g).is_none() {
            continue;
        }
        if let Some(vals) = &values {
            let blocked = match vals[idx] {
                GlobalVal::NonIndex => false,
                GlobalVal::Const(slot) => has_dynamic_shared || shared_slots.contains(&slot),
                GlobalVal::Unknown => true,
            };
            if blocked {
                continue;
            }
        }
        safe.insert(g);
    }
    safe
}

fn collect_shared_table_slots(
    module: &ParsedModule,
    func_slots: &[OwnerSlot],
) -> (BTreeSet<u32>, bool) {
    let imported_funcs = module.num_imported_funcs;
    let mut shared_slots = BTreeSet::new();
    let mut has_dynamic_shared = false;
    for elem in &module.elements {
        match elem.kind {
            ParsedElementKind::Active { table_index: 0, offset_const: Some(base_slot) } => {
                for (i, &item) in elem.funcs.iter().enumerate() {
                    let Some(slot) = u32::try_from(i).ok().and_then(|n| base_slot.checked_add(n))
                    else {
                        has_dynamic_shared = true;
                        break;
                    };
                    match item {
                        ParsedElemItem::Func(f)
                            if func_slot(imported_funcs, func_slots, f) == OwnerSlot::Shared =>
                        {
                            shared_slots.insert(slot);
                        }
                        ParsedElemItem::Func(_)
                        | ParsedElemItem::Null
                        | ParsedElemItem::Other => {
                            shared_slots.remove(&slot);
                        }
                    }
                }
            }
            ParsedElementKind::Active { table_index: 0, offset_const: None } => {
                if elem.funcs.iter().any(|&item| {
                    matches!(
                        item,
                        ParsedElemItem::Func(f)
                            if func_slot(imported_funcs, func_slots, f) == OwnerSlot::Shared
                    )
                }) {
                    has_dynamic_shared = true;
                }
            }
            _ => {}
        }
    }
    (shared_slots, has_dynamic_shared)
}

/// Computes the minimal [`SharedIndirectGuard`] covering `Table(0)` slots owned by `Shared` whose
/// indices may originate from imported or defined WebAssembly globals without `CODE`/`DATA` relocs.
pub(super) fn collect_shared_indirect_guard(
    module: &ParsedModule,
    main_funcs: &[u32],
    main_defined_globals: &[u32],
    main_data: &[u32],
    func_slots: &[OwnerSlot],
    shared_funcs: &[u32],
    existing_slots: &SlotMap,
    table64: bool,
) -> Result<SharedIndirectGuard, CliError> {
    let total_globals = module.num_imported_globals as usize + module.defined_globals.len();
    if shared_funcs.is_empty() || total_globals == 0 || !has_table_index_global(module, table64) {
        return Ok(SharedIndirectGuard::default());
    }

    let imported_funcs = module.num_imported_funcs;
    let mut shared_slot_types = BTreeMap::new();
    let mut all_shared_types = DenseBitSet::with_capacity_bits(module.types.len());
    for (slot, target_fn) in existing_slots.iter() {
        if func_slot(imported_funcs, func_slots, target_fn) == OwnerSlot::Shared
            && let Ok(ty_idx) = module.func_type_index(target_fn)
        {
            check_dense_index(ty_idx, module.types.len(), "function type")?;
            shared_slot_types.insert(slot, ty_idx);
            insert_equivalent_types(module, ty_idx, &mut all_shared_types);
        }
    }
    if shared_slot_types.is_empty() {
        return Ok(SharedIndirectGuard::default());
    }

    let values = eval_global_values(module, table64);

    let mut kept_globals = DenseBitSet::with_capacity_bits(total_globals);
    for g in 0..module.num_imported_globals {
        kept_globals.insert(g);
    }
    for &g in main_defined_globals {
        if (g as usize) < total_globals {
            kept_globals.insert(g);
        }
    }

    let mut main_exposed = DenseBitSet::with_capacity_bits(total_globals);
    for exp in &module.exports {
        if exp.kind == ExternalKind::Global
            && !exp.name.starts_with(SPLIT_GUARD_PREFIX)
            && (exp.index as usize) < total_globals
        {
            main_exposed.insert(exp.index);
        }
    }
    for (g_idx, name) in module.global_names.iter() {
        if name == "__stack_pointer" && (g_idx as usize) < total_globals {
            main_exposed.insert(g_idx);
        }
    }
    for &f in main_funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        for &g in module.edges.used_globals(&body.used_globals) {
            if (g as usize) < total_globals { main_exposed.insert(g); }
        }
        for r in &body.relocs {
            if let Some(g) = reloc_global_target(module, r.entry.ty, r.entry.index)
                && (g as usize) < total_globals
            {
                main_exposed.insert(g);
            }
        }
    }

    let mut guard = SharedIndirectGuard {
        main_leaked_types: DenseBitSet::with_capacity_bits(module.types.len()),
        shared_or_unknown_globals: DenseBitSet::with_capacity_bits(total_globals),
        main_tainted_funcs: DenseBitSet::new(),
    };
    for (idx, &val) in values.iter().enumerate() {
        let g = idx as u32;
        if !kept_globals.contains(g) {
            continue;
        }
        match val {
            GlobalVal::NonIndex => {}
            GlobalVal::Const(slot) => {
                if let Some(&ty_idx) = shared_slot_types.get(&slot) {
                    guard.shared_or_unknown_globals.insert(g);
                    if main_exposed.contains(g) {
                        insert_equivalent_types(module, ty_idx, &mut guard.main_leaked_types);
                    }
                }
            }
            GlobalVal::Unknown => {
                guard.shared_or_unknown_globals.insert(g);
                if main_exposed.contains(g) {
                    guard.main_leaked_types.union_with(&all_shared_types);
                }
            }
        }
    }
    // `main_leaked_types` is non-empty whenever any `main` function references a
    // `shared_or_unknown` global (or such a global is exported), so skip the scan when empty.
    if !guard.main_leaked_types.is_empty() {
        let addr_exposed = collect_main_addr_exposed(
            module, main_funcs, main_data, func_slots, existing_slots, &values, &kept_globals, &main_exposed,
        );
        propagate_main_taint(module, main_funcs, func_slots, &addr_exposed, &mut guard);
    }
    Ok(guard)
}

fn collect_main_addr_exposed(
    module: &ParsedModule,
    main_funcs: &[u32],
    main_data: &[u32],
    func_slots: &[OwnerSlot],
    existing_slots: &SlotMap,
    global_values: &[GlobalVal],
    kept_globals: &DenseBitSet,
    main_exposed: &DenseBitSet,
) -> DenseBitSet {
    let imported = module.num_imported_funcs;
    let mut exposed = DenseBitSet::with_capacity_bits(module.total_funcs() as usize);
    let mut mark = |f: u32| {
        if func_slot(imported, func_slots, f) == OwnerSlot::Main { exposed.insert(f); }
    };
    for &d in main_data {
        for r in &module.data_segments[d as usize].relocs {
            if let Some(f) = reloc_func_target(module, r.entry.ty, r.entry.index) { mark(f); }
        }
    }
    for &mf in main_funcs {
        let Some(off) = module.defined_func_offset(mf) else { continue };
        let body = &module.bodies[off];
        for &f in module.edges.ref_funcs(&body.ref_funcs) { mark(f); }
        for r in &body.relocs {
            if !is_direct_call_reloc(module, body, r)
                && let Some(f) = reloc_func_target(module, r.entry.ty, r.entry.index)
            {
                mark(f);
            }
        }
    }
    for (i, g) in module.defined_globals.iter().enumerate() {
        if kept_globals.contains(module.num_imported_globals + i as u32) {
            for &f in &g.init_funcs { mark(f); }
        }
    }
    let (mut kept_slots, mut has_main_unknown) = (BTreeSet::new(), false);
    for (idx, &val) in global_values.iter().enumerate() {
        let g = idx as u32;
        if !kept_globals.contains(g) { continue; }
        match val {
            GlobalVal::Const(slot) => { kept_slots.insert(slot); }
            GlobalVal::Unknown if main_exposed.contains(g) => { has_main_unknown = true; }
            _ => {}
        }
    }
    if has_main_unknown || !kept_slots.is_empty() {
        for (slot, target_fn) in existing_slots.iter() {
            if has_main_unknown || kept_slots.contains(&slot) { mark(target_fn); }
        }
    }
    exposed
}

fn propagate_main_taint(
    module: &ParsedModule,
    main_funcs: &[u32],
    func_slots: &[OwnerSlot],
    addr_exposed: &DenseBitSet,
    guard: &mut SharedIndirectGuard,
) {
    let (imported, num_defs, num_types) = (module.num_imported_funcs, module.bodies.len(), module.types.len());
    if main_funcs.is_empty() || num_defs == 0 { return; }
    let mut tainted = DenseBitSet::with_capacity_bits(module.total_funcs() as usize);
    let mut queue = VecDeque::new();
    let (mut rev_off, mut ty_off) = (vec![0usize; num_defs + 1], vec![0usize; num_types + 1]);
    for &f in main_funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        if guard.body_matches(module, body) {
            if tainted.insert(f) { queue.push_back(f); }
            continue;
        }
        for_each_main_ref(module, body, imported, func_slots, |co| rev_off[co + 1] += 1);
        for &ty in module.edges.indirect_call_types(&body.indirect_call_types) {
            if (ty as usize) < num_types { ty_off[ty as usize + 1] += 1; }
        }
    }
    if queue.is_empty() { return; }
    for i in 0..num_defs { rev_off[i + 1] += rev_off[i]; }
    for i in 0..num_types { ty_off[i + 1] += ty_off[i]; }
    let (mut rev_callers, mut rev_cur) = (vec![0u32; rev_off[num_defs]], rev_off[..num_defs].to_vec());
    let (mut ty_callers, mut ty_cur) = (vec![0u32; ty_off[num_types]], ty_off[..num_types].to_vec());
    if rev_off[num_defs] > 0 || ty_off[num_types] > 0 {
        for &f in main_funcs {
            if tainted.contains(f) { continue; }
            let Some(off) = module.defined_func_offset(f) else { continue };
            let body = &module.bodies[off];
            for_each_main_ref(module, body, imported, func_slots, |co| {
                rev_callers[rev_cur[co]] = f;
                rev_cur[co] += 1;
            });
            for &ty in module.edges.indirect_call_types(&body.indirect_call_types) {
                let ti = ty as usize;
                if ti < num_types { ty_callers[ty_cur[ti]] = f; ty_cur[ti] += 1; }
            }
        }
    }
    while let Some(callee) = queue.pop_front() {
        if let Some(off) = module.defined_func_offset(callee) {
            for &caller in &rev_callers[rev_off[off]..rev_off[off + 1]] {
                if tainted.insert(caller) { queue.push_back(caller); }
            }
        }
        if addr_exposed.contains(callee)
            && let Ok(ty_idx) = module.func_type_index(callee)
            && (ty_idx as usize) < num_types
            && !guard.main_leaked_types.contains(ty_idx)
        {
            let target = &module.types[ty_idx as usize];
            for (ti, ty) in module.types.iter().enumerate() {
                if ty == target && guard.main_leaked_types.insert(ti as u32) {
                    for &mf in &ty_callers[ty_off[ti]..ty_off[ti + 1]] {
                        if tainted.insert(mf) { queue.push_back(mf); }
                    }
                }
            }
        }
    }
    guard.main_tainted_funcs = tainted;
}

fn for_each_main_ref(
    module: &ParsedModule,
    body: &ParsedFuncBody,
    imported: u32,
    func_slots: &[OwnerSlot],
    mut visit: impl FnMut(usize),
) {
    let mut emit = |callee: u32| {
        if func_slot(imported, func_slots, callee) == OwnerSlot::Main
            && let Some(off) = module.defined_func_offset(callee)
        {
            visit(off);
        }
    };
    for &callee in module.edges.direct_funcs(&body.direct_funcs) { emit(callee); }
    for r in &body.relocs {
        if let Some(callee) = reloc_func_target(module, r.entry.ty, r.entry.index) { emit(callee); }
    }
}

fn has_table_index_global(module: &ParsedModule, table64: bool) -> bool {
    module
        .imported_globals
        .iter()
        .map(|(_, ty)| ty.content_type)
        .chain(module.defined_globals.iter().map(|g| g.ty.content_type))
        .any(|vt| is_table_index_val(vt, table64))
}

fn eval_global_values(module: &ParsedModule, table64: bool) -> Vec<GlobalVal> {
    let total_globals = module.num_imported_globals as usize + module.defined_globals.len();
    let mut values = Vec::with_capacity(total_globals);
    for g in 0..module.num_imported_globals {
        let val = match module.imported_global(g) {
            Some((_, ty)) if !is_table_index_val(ty.content_type, table64) => GlobalVal::NonIndex,
            _ => GlobalVal::Unknown,
        };
        values.push(val);
    }
    for g in &module.defined_globals {
        let val = if !is_table_index_val(g.ty.content_type, table64) {
            GlobalVal::NonIndex
        } else if g.ty.content_type == ValType::I32 {
            eval_global_i32(module, &g.init_expr_range, &values)
        } else {
            GlobalVal::Unknown
        };
        values.push(val);
    }
    values
}

#[inline]
fn is_table_index_val(vt: ValType, table64: bool) -> bool {
    vt == ValType::I32 || (table64 && vt == ValType::I64)
}

#[inline]
pub(super) fn reloc_func_target(module: &ParsedModule, ty: RelocationType, sym_idx: u32) -> Option<u32> {
    if matches!(ty, RelocationType::TypeIndexLeb | RelocationType::TableNumberLeb | RelocationType::SectionOffsetI32) {
        return None;
    }
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Func { index, .. }) => Some(*index),
        _ => None,
    }
}

#[inline]
pub(super) fn reloc_global_target(module: &ParsedModule, ty: RelocationType, sym_idx: u32) -> Option<u32> {
    if !matches!(ty, RelocationType::GlobalIndexLeb | RelocationType::GlobalIndexI32) {
        return None;
    }
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Global { index, .. }) => Some(*index),
        _ => None,
    }
}

#[inline]
pub(super) fn is_opcode_reloc(
    module: &ParsedModule,
    body: &ParsedFuncBody,
    reloc: &BodyReloc,
    expected_ty: RelocationType,
    opcodes: &[u8],
) -> bool {
    reloc.entry.ty == expected_ty
        && reloc.body_offset > 0
        && reloc.body_offset < body.body_range.len()
        && body.body_range.start.checked_add(reloc.body_offset).is_some_and(|pos| {
            pos > body.ops_start && pos <= module.raw.len() && opcodes.contains(&module.raw[pos - 1])
        })
}

#[inline]
pub(super) fn is_direct_call_reloc(module: &ParsedModule, body: &ParsedFuncBody, reloc: &BodyReloc) -> bool {
    is_opcode_reloc(module, body, reloc, RelocationType::FunctionIndexLeb, &[0x10, 0x12])
}

fn insert_equivalent_types(module: &ParsedModule, ty_idx: u32, out: &mut DenseBitSet) {
    if !out.insert(ty_idx) {
        return;
    }
    let Some(target) = module.types.get(ty_idx as usize) else { return };
    for (idx, ty) in module.types.iter().enumerate() {
        if ty == target {
            out.insert(idx as u32);
        }
    }
}

fn eval_global_i32(module: &ParsedModule, range: &Range<usize>, values: &[GlobalVal]) -> GlobalVal {
    if range.start > range.end || range.end > module.raw.len() {
        return GlobalVal::Unknown;
    }
    let mut stack: Vec<i32> = Vec::with_capacity(4);
    for op in OperatorsReader::new(BinaryReader::new(&module.raw[range.clone()], range.start)) {
        match op {
            Ok(Operator::I32Const { value }) => stack.push(value),
            Ok(Operator::GlobalGet { global_index }) => {
                let is_mut = global_index
                    .checked_sub(module.num_imported_globals)
                    .and_then(|d| module.defined_globals.get(d as usize))
                    .is_some_and(|g| g.ty.mutable);
                match values.get(global_index as usize) {
                    Some(&GlobalVal::Const(v)) if !is_mut => stack.push(v as i32),
                    _ => return GlobalVal::Unknown,
                }
            }
            Ok(op @ (Operator::I32Add | Operator::I32Sub | Operator::I32Mul)) => {
                let (Some(rhs), Some(lhs)) = (stack.pop(), stack.pop()) else {
                    return GlobalVal::Unknown;
                };
                stack.push(match op {
                    Operator::I32Add => lhs.wrapping_add(rhs),
                    Operator::I32Sub => lhs.wrapping_sub(rhs),
                    Operator::I32Mul => lhs.wrapping_mul(rhs),
                    _ => unreachable!(),
                });
            }
            Ok(Operator::End) => break,
            _ => return GlobalVal::Unknown,
        }
    }
    if stack.len() == 1 { GlobalVal::Const(stack[0] as u32) } else { GlobalVal::Unknown }
}
