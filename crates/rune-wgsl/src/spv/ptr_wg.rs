//! SPIR-V 1.3 helpers for `var<workgroup>` reachability and zero-initialization, pointer types,
//! local pointer aliases, atomic pointer resolution, and helper-call copy-in/copy-out.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::calls::{
    MEM_SEM_NONE, MEM_SEM_WORKGROUP, OP_ATOMIC_STORE, OP_CONTROL_BARRIER, SCOPE_WORKGROUP,
};
use super::fn_emit::{FnCtx, LocalSlot, load_io_input};
use super::image::reject_runtime_array;
use super::layout::{MAX_COMPOSITE_DEPTH, check_composite_depth};
use super::{
    OP_ACCESS_CHAIN, OP_BRANCH, OP_BRANCH_CONDITIONAL, OP_I_EQUAL, OP_SELECTION_MERGE, OP_STORE,
    OP_VARIABLE, SC_FUNCTION, SC_INPUT, SC_PRIVATE, SC_PUSH_CONSTANT, SC_STORAGE_BUFFER,
    SC_UNIFORM, SC_UNIFORM_CONSTANT, SC_WORKGROUP, SpvBuilder, SpvType, Val, emit_io_var,
    entry_stage, push_inst,
};
use crate::ast::{
    AccessMode, AddressSpace, Expr, FnDecl, Stmt, TemplateArg, TypeExpr, UnOp,
};
use crate::check::{FieldBinding, Scalar, Type, ValidatedModule};
use crate::{WgslError, WgslStage};

const MAX_WALK_DEPTH: usize = 256;

const ALIAS_PTR_ERR: &str = "SPIR-V: potentially aliasing pointer arguments cannot use sub-object copy-back";

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChainStep { Const(u32), Dyn }

#[derive(Clone, Default)]
struct AccessPath { root: u32, steps: Vec<ChainStep> }

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathRel { Disjoint, Same, Overlap }

/// Phase-1 evaluated pointer argument awaiting phase-2 copy-in before `OpFunctionCall`.
pub(super) struct PendingPtrArg {
    arg_idx: usize,
    pub(super) ptr_id: u32,
    sc: u32,
    is_mem_obj: bool,
    ty: Type,
    spv_ty: SpvType,
}

/// Deferred copy-out record for a sub-object `Function` or `Private` pointer call argument.
pub(super) struct PtrCopyBack {
    orig_ptr: u32,
    tmp_ptr: u32,
    sc: u32,
    ty: Type,
    path: AccessPath,
}

/// Resolves `ptr<space, T[, access]>` using `resolve_inner` for the pointee type.
pub(super) fn resolve_ptr_type(
    args: &[TemplateArg],
    mut resolve_inner: impl FnMut(&TypeExpr) -> Result<Type, WgslError>,
) -> Result<Type, WgslError> {
    if !matches!(args.len(), 2 | 3) {
        return Err(WgslError::msg("SPIR-V: ptr expects 2 or 3 template arguments"));
    }
    let space = match args.first() {
        Some(TemplateArg::Type(TypeExpr::Named(s))) => match s.as_str() {
            "function" => AddressSpace::Function,
            "private" => AddressSpace::Private,
            "workgroup" => AddressSpace::Workgroup,
            "uniform" => AddressSpace::Uniform,
            "storage" => AddressSpace::Storage,
            other => {
                return Err(WgslError::msg(format!("SPIR-V: invalid ptr address space '{other}'")));
            }
        },
        _ => return Err(WgslError::msg("SPIR-V: ptr requires an address space")),
    };
    let explicit = match args.get(2) {
        Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "read" => Some(AccessMode::Read),
        Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "read_write" => {
            Some(AccessMode::ReadWrite)
        }
        Some(_) => return Err(WgslError::msg("SPIR-V: invalid ptr access mode")),
        None => None,
    };
    let access = match (space, explicit) {
        (
            AddressSpace::Function | AddressSpace::Private | AddressSpace::Workgroup,
            None | Some(AccessMode::ReadWrite),
        )
        | (AddressSpace::Storage, Some(AccessMode::ReadWrite)) => AccessMode::ReadWrite,
        (AddressSpace::Uniform | AddressSpace::Storage, None | Some(AccessMode::Read)) => {
            AccessMode::Read
        }
        _ => return Err(WgslError::msg("SPIR-V: invalid ptr access mode for address space")),
    };
    let Some(TemplateArg::Type(t)) = args.get(1) else {
        return Err(WgslError::msg("SPIR-V: ptr requires a pointee type"));
    };
    let inner = resolve_inner(t)?;
    if matches!(inner, Type::Ptr { .. }) {
        return Err(WgslError::msg("SPIR-V: pointer-to-pointer types are not allowed"));
    }
    Ok(Type::Ptr { space, inner: Box::new(inner), access })
}

/// Resolves `atomic<i32>` or `atomic<u32>` template arguments.
pub(super) fn resolve_atomic_ast_type(
    args: &[TemplateArg],
    mut resolve_inner: impl FnMut(&TypeExpr) -> Result<Type, WgslError>,
) -> Result<Type, WgslError> {
    if args.len() != 1 {
        return Err(WgslError::msg("SPIR-V: atomic<> expects 1 type argument"));
    }
    match args.first() {
        Some(TemplateArg::Type(t)) => match resolve_inner(t)? {
            Type::Scalar(s @ (Scalar::I32 | Scalar::U32)) => Ok(Type::Atomic(s)),
            other => {
                Err(WgslError::msg(format!("SPIR-V: atomic<> requires i32 or u32, got {other:?}")))
            }
        },
        _ => Err(WgslError::msg("SPIR-V: atomic<> requires a scalar type argument")),
    }
}

pub(super) fn address_space_sc(space: AddressSpace) -> u32 {
    match space {
        AddressSpace::Function => SC_FUNCTION,
        AddressSpace::Private => SC_PRIVATE,
        AddressSpace::Workgroup => SC_WORKGROUP,
        AddressSpace::Uniform => SC_UNIFORM,
        AddressSpace::Storage => SC_STORAGE_BUFFER,
        AddressSpace::Immediate => SC_PUSH_CONSTANT,
        AddressSpace::Handle => SC_UNIFORM_CONSTANT,
    }
}

pub(super) fn ptr_param_storage_class(space: AddressSpace) -> Result<u32, WgslError> {
    match space {
        AddressSpace::Function => Ok(SC_FUNCTION),
        AddressSpace::Private => Ok(SC_PRIVATE),
        AddressSpace::Workgroup => Ok(SC_WORKGROUP),
        other => Err(WgslError::msg(format!(
            "SPIR-V: unsupported ptr<{other:?}, ...> helper parameter"
        ))),
    }
}

pub(super) fn ptr_param_spv_type(
    b: &SpvBuilder<'_>,
    space: AddressSpace,
    inner: &Type,
) -> Result<SpvType, WgslError> {
    let sc = ptr_param_storage_class(space)?;
    reject_runtime_array(b.module, inner)?;
    Ok(SpvType::Ptr(sc, Box::new(b.spv_type_for(inner, false)?)))
}

fn type_contains_atomic<'a>(module: &'a ValidatedModule, ty: &'a Type) -> Result<bool, WgslError> {
    check_composite_depth(module, ty)?;
    let mut seen = HashSet::new();
    let mut stack = vec![ty];
    while let Some(cur) = stack.pop() {
        match cur {
            Type::Atomic(_) => return Ok(true),
            Type::Array { elem, .. } => stack.push(elem),
            Type::Struct(sn) => {
                if seen.insert(sn.as_str())
                    && let Some(sl) = module.struct_layout_for(sn, false)
                {
                    stack.extend(sl.fields.iter().map(|f| &f.ty));
                }
            }
            _ => {}
        }
    }
    Ok(false)
}

enum ReachWork<'a> {
    Stmt(&'a Stmt),
    Expr(&'a Expr),
    Bind(&'a str),
    PushScope,
    PopScope,
}

fn push_scoped_block<'a>(work: &mut Vec<ReachWork<'a>>, stmts: &'a [Stmt]) {
    work.push(ReachWork::PopScope);
    work.extend(stmts.iter().rev().map(ReachWork::Stmt));
    work.push(ReachWork::PushScope);
}

fn bind_shadow<'a>(
    locals: &mut Vec<&'a str>,
    globals: &HashSet<&str>,
    helpers: &HashMap<&str, &FnDecl>,
    name: &'a str,
) {
    if (globals.contains(name) || helpers.contains_key(name)) && !locals.contains(&name) {
        locals.push(name);
    }
}

/// Returns `(reachable_fns, reachable_globals)` statically reachable from `entry_name`,
/// traversing helper calls, statements, and expressions iteratively (no depth cap) while
/// honoring lexical shadowing across parameters, blocks, loops, and switch cases.
pub(super) fn collect_reachable<'a>(
    module: &'a ValidatedModule,
    entry_name: &str,
) -> (HashSet<&'a str>, HashSet<&'a str>) {
    let helpers: HashMap<&'a str, &'a FnDecl> = module.ast.functions.iter()
        .filter(|f| entry_stage(&f.attrs).is_none()).map(|f| (f.name.as_str(), f)).collect();
    let globals: HashSet<&'a str> = module.globals().iter().map(|g| g.name.as_str()).collect();
    let (mut visited_fns, mut reachable_globals) = (HashSet::new(), HashSet::new());
    let mut fn_worklist: Vec<&'a FnDecl> = module.ast.functions.iter()
        .filter(|f| f.name == entry_name && entry_stage(&f.attrs).is_some()).collect();
    let mut locals: Vec<&'a str> = Vec::new();
    let mut marks: Vec<usize> = Vec::new();
    let mut work: Vec<ReachWork<'a>> = Vec::new();
    while let Some(decl) = fn_worklist.pop() {
        if !visited_fns.insert(decl.name.as_str()) {
            continue;
        }
        locals.clear();
        marks.clear();
        for p in &decl.params {
            bind_shadow(&mut locals, &globals, &helpers, p.name.as_str());
        }
        work.extend(decl.body.iter().rev().map(ReachWork::Stmt));
        while let Some(item) = work.pop() {
            match item {
                ReachWork::PushScope => marks.push(locals.len()),
                ReachWork::PopScope => {
                    if let Some(mark) = marks.pop() {
                        locals.truncate(mark);
                    }
                }
                ReachWork::Bind(name) => bind_shadow(&mut locals, &globals, &helpers, name),
                ReachWork::Stmt(stmt) => match stmt {
                    Stmt::Block(stmts) => push_scoped_block(&mut work, stmts),
                    Stmt::Let { name, init, .. } | Stmt::Const { name, init, .. } => {
                        work.push(ReachWork::Bind(name.as_str()));
                        work.push(ReachWork::Expr(init));
                    }
                    Stmt::Var { name, init, .. } => {
                        work.push(ReachWork::Bind(name.as_str()));
                        if let Some(e) = init { work.push(ReachWork::Expr(e)); }
                    }
                    Stmt::Assign { lhs, rhs, .. } => {
                        work.push(ReachWork::Expr(rhs));
                        work.push(ReachWork::Expr(lhs));
                    }
                    Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => {
                        work.push(ReachWork::Expr(rhs));
                    }
                    Stmt::IncrDecr { lhs, .. } => work.push(ReachWork::Expr(lhs)),
                    Stmt::Return { value: Some(e), .. } => work.push(ReachWork::Expr(e)),
                    Stmt::If { cond, then_body, else_body, .. } => {
                        if let Some(eb) = else_body { push_scoped_block(&mut work, eb); }
                        push_scoped_block(&mut work, then_body);
                        work.push(ReachWork::Expr(cond));
                    }
                    Stmt::For { init, cond, update, body, .. } => {
                        work.push(ReachWork::PopScope);
                        if let Some(u) = update { work.push(ReachWork::Stmt(u)); }
                        push_scoped_block(&mut work, body);
                        if let Some(c) = cond { work.push(ReachWork::Expr(c)); }
                        if let Some(i) = init { work.push(ReachWork::Stmt(i)); }
                        work.push(ReachWork::PushScope);
                    }
                    Stmt::While { cond, body, .. } => {
                        push_scoped_block(&mut work, body);
                        work.push(ReachWork::Expr(cond));
                    }
                    Stmt::Loop { body, continuing, .. } => {
                        work.push(ReachWork::PopScope);
                        if let Some(cont) = continuing { push_scoped_block(&mut work, cont); }
                        work.extend(body.iter().rev().map(ReachWork::Stmt));
                        work.push(ReachWork::PushScope);
                    }
                    Stmt::Switch { selector, cases, .. } => {
                        for case in cases.iter().rev() {
                            push_scoped_block(&mut work, &case.body);
                            work.extend(case.selectors.iter().rev().map(ReachWork::Expr));
                        }
                        work.push(ReachWork::Expr(selector));
                    }
                    Stmt::Return { value: None, .. } | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
                },
                ReachWork::Expr(expr) => match expr {
                    Expr::Lit(_) => {}
                    Expr::Ident(name) => {
                        let key = name.as_str();
                        if globals.contains(key) && !locals.contains(&key) {
                            reachable_globals.insert(key);
                        }
                    }
                    Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
                        work.push(ReachWork::Expr(expr));
                    }
                    Expr::Binary { left, right, .. } | Expr::Index { base: left, index: right } => {
                        work.push(ReachWork::Expr(right));
                        work.push(ReachWork::Expr(left));
                    }
                    Expr::Call { callee, template_args, args } => {
                        let key = callee.as_str();
                        if let Some(&target) = helpers.get(key)
                            && !visited_fns.contains(target.name.as_str())
                            && !locals.contains(&key)
                        {
                            fn_worklist.push(target);
                        }
                        work.extend(args.iter().rev().map(ReachWork::Expr));
                        for ta in template_args.iter().rev() {
                            if let TemplateArg::Expr(e) = ta { work.push(ReachWork::Expr(e)); }
                        }
                    }
                },
            }
        }
    }
    (visited_fns, reachable_globals)
}

/// Collects reachable `var<workgroup>` globals for `f` and ensures a loaded `LocalInvocationIndex`
/// `u32` SSA ID exists when `f` is a compute entry point that reaches at least one workgroup global.
pub(super) fn prepare_workgroup_init(
    b: &mut SpvBuilder<'_>,
    f: &FnDecl,
    stage: WgslStage,
    local_inv_idx_id: Option<u32>,
    interface_vars: &mut Vec<u32>,
    preload: &mut Vec<u32>,
) -> Result<Option<(u32, Vec<(u32, Type)>)>, WgslError> {
    if !b.module.globals().iter().any(|g| g.space == AddressSpace::Workgroup) {
        return Ok(None);
    }
    let wg_globals: Vec<(u32, Type)> = {
        let computed;
        let rg = if let Some(cached) = b
            .reachable_globals
            .as_ref()
            .filter(|_| b.opts.entry_point.as_deref() == Some(f.name.as_str()))
        {
            cached
        } else {
            computed = collect_reachable(b.module, &f.name).1;
            &computed
        };
        b.module
            .globals()
            .iter()
            .filter(|g| g.space == AddressSpace::Workgroup && rg.contains(g.name.as_str()))
            .filter_map(|g| {
                b.globals
                    .get(&g.name)
                    .filter(|h| h.storage_class == SC_WORKGROUP)
                    .map(|h| (h.var_id, h.ty.clone()))
            })
            .collect()
    };
    if wg_globals.is_empty() {
        return Ok(None);
    }
    if stage != WgslStage::Compute {
        return Err(WgslError::msg(format!(
            "SPIR-V: entry point '{}' uses var<workgroup> outside a compute shader",
            f.name
        )));
    }
    let li_val = match local_inv_idx_id {
        Some(id) => id,
        None => {
            let u32_ty = Type::Scalar(Scalar::U32);
            let binding = FieldBinding::Builtin("local_invocation_index".to_owned());
            let vid = emit_io_var(b, SC_INPUT, &u32_ty, &binding, stage)?;
            interface_vars.push(vid);
            load_io_input(b, preload, vid, &u32_ty, &binding)?
        }
    };
    Ok(Some((li_val, wg_globals)))
}

fn root_ident(mut expr: &Expr) -> Option<&str> {
    loop {
        match expr {
            Expr::Ident(name) => return Some(name.as_str()),
            Expr::Member { base, .. }
            | Expr::Index { base, .. }
            | Expr::Unary { op: UnOp::Deref | UnOp::AddrOf, expr: base } => expr = base,
            _ => return None,
        }
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn emit_workgroup_zero_init(
        &mut self,
        li_val: u32,
        globals: &[(u32, Type)],
    ) -> Result<(), WgslError> {
        let zero_u = self.b.intern_const_u32(0)?;
        let bool_ty = self.b.intern_type(SpvType::Bool)?;
        let is_zero = self.b.alloc_id();
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        push_inst(&mut self.body, OP_I_EQUAL, &[bool_ty, is_zero, li_val, zero_u]);
        push_inst(&mut self.body, OP_SELECTION_MERGE, &[merge_lbl, 0]);
        push_inst(&mut self.body, OP_BRANCH_CONDITIONAL, &[is_zero, then_lbl, merge_lbl]);
        self.emit_label(then_lbl);
        for (var_id, ty) in globals {
            self.zero_init_workgroup_place(*var_id, ty, 0)?;
        }
        push_inst(&mut self.body, OP_BRANCH, &[merge_lbl]);
        self.emit_label(merge_lbl);
        let scope = self.b.intern_const_u32(SCOPE_WORKGROUP)?;
        let sem = self.b.intern_const_u32(MEM_SEM_WORKGROUP)?;
        push_inst(&mut self.body, OP_CONTROL_BARRIER, &[scope, scope, sem]);
        Ok(())
    }

    fn zero_init_workgroup_place(
        &mut self,
        ptr_id: u32,
        ty: &Type,
        depth: usize,
    ) -> Result<(), WgslError> {
        if depth > MAX_COMPOSITE_DEPTH {
            return Err(WgslError::msg(format!(
                "SPIR-V: workgroup type nesting exceeded maximum depth ({MAX_COMPOSITE_DEPTH})"
            )));
        }
        self.charge_composite_expand()?;
        if !type_contains_atomic(self.b.module, ty)? {
            let zero = self.zero_value(ty)?;
            push_inst(&mut self.body, OP_STORE, &[ptr_id, zero.id]);
            return Ok(());
        }
        match ty {
            Type::Atomic(s @ (Scalar::I32 | Scalar::U32)) => {
                let scope = self.b.intern_const_u32(SCOPE_WORKGROUP)?;
                let sem = self.b.intern_const_u32(MEM_SEM_NONE)?;
                let z = if *s == Scalar::I32 {
                    self.b.intern_const_i32(0)?
                } else {
                    self.b.intern_const_u32(0)?
                };
                push_inst(&mut self.body, OP_ATOMIC_STORE, &[ptr_id, scope, sem, z]);
                Ok(())
            }
            Type::Struct(sn) => {
                let sl = self
                    .b
                    .module
                    .struct_layout_for(sn, false)
                    .cloned()
                    .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
                for (idx, fl) in sl.fields.iter().enumerate() {
                    let idx_id = self.b.intern_const_i32(idx as i32)?;
                    let fspv = self.b.spv_type_for(&fl.ty, false)?;
                    let fptr_ty = self.b.intern_type(SpvType::Ptr(SC_WORKGROUP, Box::new(fspv)))?;
                    let fac = self.b.alloc_id();
                    push_inst(&mut self.body, OP_ACCESS_CHAIN, &[fptr_ty, fac, ptr_id, idx_id]);
                    self.zero_init_workgroup_place(fac, &fl.ty, depth + 1)?;
                }
                Ok(())
            }
            Type::Array { elem, len: Some(n), .. } => {
                let espv = self.b.spv_type_for(elem, false)?;
                let eptr_ty = self.b.intern_type(SpvType::Ptr(SC_WORKGROUP, Box::new(espv)))?;
                let elem_owned = (**elem).clone();
                self.emit_index_loop(*n, |ctx, i| {
                    let eac = ctx.b.alloc_id();
                    push_inst(&mut ctx.body, OP_ACCESS_CHAIN, &[eptr_ty, eac, ptr_id, i]);
                    ctx.zero_init_workgroup_place(eac, &elem_owned, depth + 1)
                })
            }
            other => {
                Err(WgslError::msg(format!("SPIR-V: cannot zero-init workgroup type {other:?}")))
            }
        }
    }

    /// Resolves a pointer-valued expression (`&place`, pointer identifier, or `&*p`) into
    /// `(ptr_id, storage_class, pointee_ty, is_mem_obj)`.
    pub(super) fn emit_ptr_expr(
        &mut self,
        expr: &Expr,
    ) -> Result<Option<(u32, u32, Type, bool)>, WgslError> {
        self.emit_ptr_expr_at(expr, 0)
    }

    fn emit_ptr_expr_at(
        &mut self,
        expr: &Expr,
        depth: usize,
    ) -> Result<Option<(u32, u32, Type, bool)>, WgslError> {
        if depth >= MAX_WALK_DEPTH {
            return Err(WgslError::msg(format!(
                "SPIR-V: pointer expression nesting exceeded maximum depth ({MAX_WALK_DEPTH})"
            )));
        }
        match expr {
            Expr::Ident(name) if self.const_visiting.is_empty() => {
                if let Some(LocalSlot::Ptr { ptr_id, sc, ty, is_mem_obj }) = self.locals.get(name) {
                    return Ok(Some((*ptr_id, *sc, ty.clone(), *is_mem_obj)));
                }
                Ok(None)
            }
            Expr::Unary { op: UnOp::AddrOf, expr: inner } => {
                if let Expr::Unary { op: UnOp::Deref, expr: ptr } = inner.as_ref() {
                    return self.emit_ptr_expr_at(ptr, depth + 1)?.map_or_else(
                        || Err(WgslError::msg("SPIR-V: cannot dereference non-pointer expression")),
                        |v| Ok(Some(v)),
                    );
                }
                if let Expr::Ident(name) = inner.as_ref() {
                    if self.const_visiting.is_empty()
                        && let Some(slot) = self.locals.get(name).cloned()
                    {
                        return match slot {
                            LocalSlot::Var { ptr_id, ty } => {
                                Ok(Some((ptr_id, SC_FUNCTION, ty, true)))
                            }
                            LocalSlot::Ptr { .. } => Err(WgslError::msg(format!(
                                "SPIR-V: cannot take address of pointer '{name}'"
                            ))),
                            LocalSlot::HandlePtr { .. } => {
                                Err(WgslError::msg("SPIR-V: cannot take address of handle resource"))
                            }
                            LocalSlot::Value(_) | LocalSlot::Const { .. } => {
                                Err(WgslError::msg(format!(
                                    "SPIR-V: cannot take address of immutable value '{name}'"
                                )))
                            }
                        };
                    }
                    if let Some(g) = self.b.globals.get(name).cloned() {
                        if g.storage_class == SC_UNIFORM_CONSTANT {
                            return Err(WgslError::msg(
                                "SPIR-V: cannot take address of handle resource",
                            ));
                        }
                        if !g.wrapped_block {
                            return Ok(Some((g.var_id, g.storage_class, g.ty, true)));
                        }
                        let (ptr_id, ty) = self.emit_lvalue(inner)?;
                        return Ok(Some((ptr_id, g.storage_class, ty, false)));
                    }
                }
                let (ptr_id, ty) = self.emit_lvalue(inner)?;
                let sc = self.lvalue_storage_class(inner);
                if sc == SC_UNIFORM_CONSTANT {
                    return Err(WgslError::msg("SPIR-V: cannot take address of handle resource"));
                }
                Ok(Some((ptr_id, sc, ty, false)))
            }
            _ => Ok(None),
        }
    }

    pub(super) fn emit_value_or_deref(&mut self, expr: &Expr) -> Result<Val, WgslError> {
        if let Some((ptr_id, sc, ty, _)) = self.emit_ptr_expr(expr)? {
            self.load_from_ptr(ptr_id, &ty, sc)
        } else {
            self.emit_expr(expr, None)
        }
    }

    pub(super) fn reject_bare_ptr_target(&self, expr: &Expr) -> Result<(), WgslError> {
        if let Expr::Ident(name) = expr
            && matches!(self.locals.get(name), Some(LocalSlot::Ptr { .. }))
        {
            return Err(WgslError::msg(format!("SPIR-V: cannot assign to pointer '{name}'")));
        }
        Ok(())
    }

    pub(super) fn resolve_atomic_ptr(
        &mut self,
        callee: &str,
        arg: &Expr,
        is_load: bool,
    ) -> Result<(u32, u32, Scalar), WgslError> {
        let Some((ptr_id, sc, dst_ty, _)) = self.emit_ptr_expr(arg)? else {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() requires a pointer pointing to an atomic"
            )));
        };
        if sc != SC_STORAGE_BUFFER && sc != SC_WORKGROUP {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() only supports storage or workgroup atomics"
            )));
        }
        if !is_load
            && sc == SC_STORAGE_BUFFER
            && let Some(root) = root_ident(arg)
            && !self.locals.contains_key(root)
            && self
                .b
                .module
                .globals()
                .iter()
                .any(|g| g.name == root && g.access == Some(AccessMode::Read))
        {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() requires a read_write storage buffer, got read-only '{root}'"
            )));
        }
        let Type::Atomic(scalar @ (Scalar::I32 | Scalar::U32)) = dst_ty else {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() requires pointer to atomic<i32> or atomic<u32>, got {dst_ty:?}"
            )));
        };
        Ok((ptr_id, sc, scalar))
    }

    /// Phase 1: evaluates `expr` to a pointer SSA ID without allocating or loading scratch storage.
    pub(super) fn prepare_ptr_call_arg(
        &mut self,
        arg_idx: usize,
        expr: &Expr,
        space: AddressSpace,
        inner: &Type,
    ) -> Result<PendingPtrArg, WgslError> {
        let expected_sc = ptr_param_storage_class(space)?;
        let Some((ptr_id, got_sc, got_ty, is_mem_obj)) = self.emit_ptr_expr(expr)? else {
            return Err(WgslError::msg("SPIR-V: expected pointer argument"));
        };
        if got_sc != expected_sc {
            return Err(WgslError::msg(format!(
                "SPIR-V: pointer argument address space mismatch (expected {space:?})"
            )));
        }
        let expected_spv = self.b.spv_type_for(inner, false)?;
        let got_spv = self.b.spv_type_for(&got_ty, false)?;
        if got_spv != expected_spv {
            return Err(WgslError::msg(format!(
                "SPIR-V: pointer argument type mismatch: expected {inner:?}, got {got_ty:?}"
            )));
        }
        if !is_mem_obj && expected_sc == SC_WORKGROUP {
            return Err(WgslError::msg(
                "SPIR-V: sub-object ptr<workgroup, ...> call argument requires whole workgroup variable",
            ));
        }
        if !is_mem_obj && type_contains_atomic(self.b.module, inner)? {
            return Err(WgslError::msg(
                "SPIR-V: cannot copy-in/copy-out sub-object pointer containing atomic",
            ));
        }
        Ok(PendingPtrArg { arg_idx, ptr_id, sc: expected_sc, is_mem_obj, ty: inner.clone(), spv_ty: expected_spv })
    }

    /// Phase 2: emits copy-in scratch `OpVariable`s for sub-object `Function`/`Private` arguments
    /// right before `OpFunctionCall`, sharing scratch for identical static paths and rejecting
    /// potentially overlapping sub-object pointer arguments on the same root variable.
    pub(super) fn copy_in_ptr_call_args(
        &mut self,
        ptr_args: &[PendingPtrArg],
        arg_ids: &mut [u32],
    ) -> Result<Vec<PtrCopyBack>, WgslError> {
        if ptr_args.iter().all(|p| p.is_mem_obj) { return Ok(Vec::new()); }
        let paths = (ptr_args.len() >= 2).then(|| {
            let ac_map = build_access_chain_map(&self.body);
            ptr_args.iter().map(|p| trace_access_path(self.b, &ac_map, p.ptr_id)).collect::<Vec<_>>()
        });
        if let Some(paths) = &paths
            && ptr_args.iter().enumerate().any(|(i, a)| {
                !a.is_mem_obj && ptr_args.iter().enumerate().any(|(j, b)| {
                    b.is_mem_obj
                        && a.sc == b.sc
                        && path_rel(&paths[i], &paths[j], a.sc, &self.param_ptr_roots) != PathRel::Disjoint
                })
            })
        {
            return Err(WgslError::msg(ALIAS_PTR_ERR));
        }
        let mut copy_backs: Vec<PtrCopyBack> = Vec::new();
        for (i, arg) in ptr_args.iter().enumerate() {
            if arg.is_mem_obj { continue; }
            if let Some(cb) = copy_backs.iter().find(|cb| cb.sc == arg.sc && cb.orig_ptr == arg.ptr_id) {
                arg_ids[arg.arg_idx] = cb.tmp_ptr;
                continue;
            }
            if let Some(paths) = &paths
                && let Some(tmp_ptr) = find_or_reject_alias(&copy_backs, arg.sc, &paths[i], &self.param_ptr_roots)?
            {
                arg_ids[arg.arg_idx] = tmp_ptr;
                continue;
            }
            let ptr_ty = self.b.intern_type(SpvType::Ptr(arg.sc, Box::new(arg.spv_ty.clone())))?;
            let tmp_ptr = self.b.alloc_id();
            let buf = if arg.sc == SC_FUNCTION { &mut self.vars } else { &mut self.b.types_consts };
            push_inst(buf, OP_VARIABLE, &[ptr_ty, tmp_ptr, arg.sc]);
            let init = self.load_from_ptr(arg.ptr_id, &arg.ty, arg.sc)?;
            push_inst(&mut self.body, OP_STORE, &[tmp_ptr, init.id]);
            arg_ids[arg.arg_idx] = tmp_ptr;
            let path = paths.as_ref().map_or_else(AccessPath::default, |ps| ps[i].clone());
            copy_backs.push(PtrCopyBack { orig_ptr: arg.ptr_id, tmp_ptr, sc: arg.sc, ty: arg.ty.clone(), path });
        }
        Ok(copy_backs)
    }

    pub(super) fn flush_ptr_copy_backs(&mut self, copy_backs: &[PtrCopyBack]) -> Result<(), WgslError> {
        for cb in copy_backs {
            let updated = self.load_from_ptr(cb.tmp_ptr, &cb.ty, cb.sc)?;
            push_inst(&mut self.body, OP_STORE, &[cb.orig_ptr, updated.id]);
        }
        Ok(())
    }
}

fn find_or_reject_alias(
    cbs: &[PtrCopyBack],
    sc: u32,
    path: &AccessPath,
    param_roots: &HashSet<u32>,
) -> Result<Option<u32>, WgslError> {
    for cb in cbs.iter().filter(|cb| cb.sc == sc) {
        match path_rel(&cb.path, path, sc, param_roots) {
            PathRel::Same => return Ok(Some(cb.tmp_ptr)),
            PathRel::Overlap => return Err(WgslError::msg(ALIAS_PTR_ERR)),
            PathRel::Disjoint => {}
        }
    }
    Ok(None)
}

fn build_access_chain_map(body: &[u32]) -> HashMap<u32, (u32, &[u32])> {
    let (mut map, mut idx) = (HashMap::new(), 0usize);
    while idx < body.len() {
        let (wc, op) = ((body[idx] >> 16) as usize, (body[idx] & 0xffff) as u16);
        if wc == 0 || idx + wc > body.len() { break; }
        if op == OP_ACCESS_CHAIN && wc >= 4 {
            map.insert(body[idx + 2], (body[idx + 3], &body[idx + 4..idx + wc]));
        }
        idx += wc;
    }
    map
}

fn const_index_val(b: &SpvBuilder<'_>, id: u32) -> Option<u32> {
    if id == 0 { return None; }
    if let Some(v) = b.const_u32_lo.iter().position(|&cid| cid == id) { return Some(v as u32); }
    if let Some((&v, _)) = b.const_u32.iter().find(|&(_, &cid)| cid == id) { return Some(v); }
    if let Some(v) = b.const_i32_lo.iter().position(|&cid| cid == id) { return Some(v as u32); }
    b.const_i32.iter().find(|&(_, &cid)| cid == id).and_then(|(&v, _)| u32::try_from(v).ok())
}

fn trace_access_path(b: &SpvBuilder<'_>, ac_map: &HashMap<u32, (u32, &[u32])>, ptr_id: u32) -> AccessPath {
    let (mut rev_chunks, mut seen, mut cur) = (Vec::new(), HashSet::new(), ptr_id);
    while seen.insert(cur) && let Some(&(base, idxs)) = ac_map.get(&cur) {
        rev_chunks.push(idxs);
        cur = base;
    }
    let steps = rev_chunks.into_iter().rev().flatten()
        .map(|&id| const_index_val(b, id).map_or(ChainStep::Dyn, ChainStep::Const)).collect();
    AccessPath { root: cur, steps }
}

fn path_rel(a: &AccessPath, b: &AccessPath, sc: u32, param_roots: &HashSet<u32>) -> PathRel {
    if a.root != b.root {
        let (pa, pb) = (param_roots.contains(&a.root), param_roots.contains(&b.root));
        return if (pa && pb) || ((pa || pb) && sc == SC_PRIVATE) {
            PathRel::Overlap
        } else {
            PathRel::Disjoint
        };
    }
    let mut all_const_eq = a.steps.len() == b.steps.len();
    for (&sa, &sb) in a.steps.iter().zip(&b.steps) {
        match (sa, sb) {
            (ChainStep::Const(x), ChainStep::Const(y)) if x != y => return PathRel::Disjoint,
            (ChainStep::Const(_), ChainStep::Const(_)) => {}
            _ => all_const_eq = false,
        }
    }
    if all_const_eq { PathRel::Same } else { PathRel::Overlap }
}
