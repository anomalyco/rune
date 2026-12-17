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
use crate::wgsl::ast::{
    AccessMode, AddressSpace, Expr, FnDecl, Stmt, TemplateArg, TypeExpr, UnOp,
};
use crate::wgsl::check::{FieldBinding, Scalar, Type, ValidatedModule};
use crate::wgsl::{WgslError, WgslStage};

const MAX_WALK_DEPTH: usize = 256;

/// Deferred copy-out record for a sub-object `Function` or `Private` pointer call argument.
pub(super) struct PtrCopyBack {
    orig_ptr: u32,
    tmp_ptr: u32,
    sc: u32,
    ty: Type,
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

/// Returns `(reachable_fns, reachable_globals)` statically reachable from `entry_name`,
/// honoring lexical shadowing across parameters, blocks, loops, and switch cases.
pub(super) fn collect_reachable<'a>(
    module: &'a ValidatedModule,
    entry_name: &str,
) -> (HashSet<&'a str>, HashSet<&'a str>) {
    let mut walker = ReachWalker {
        helpers: module
            .ast
            .functions
            .iter()
            .filter(|f| entry_stage(&f.attrs).is_none())
            .map(|f| (f.name.as_str(), f))
            .collect(),
        globals: module.globals().iter().map(|g| g.name.as_str()).collect(),
        visited_fns: HashSet::new(),
        reachable_globals: HashSet::new(),
    };
    if let Some(ep) = module
        .ast
        .functions
        .iter()
        .find(|f| f.name == entry_name && entry_stage(&f.attrs).is_some())
    {
        walker.visit_fn(ep, 0);
    }
    (walker.visited_fns, walker.reachable_globals)
}

struct ReachWalker<'a> {
    helpers: HashMap<&'a str, &'a FnDecl>,
    globals: HashSet<&'a str>,
    visited_fns: HashSet<&'a str>,
    reachable_globals: HashSet<&'a str>,
}

fn is_shadowed(scopes: &[HashSet<&str>], name: &str) -> bool {
    scopes.iter().rev().any(|s| s.contains(name))
}

impl<'a> ReachWalker<'a> {
    fn visit_fn(&mut self, decl: &'a FnDecl, depth: usize) {
        if depth > MAX_WALK_DEPTH || !self.visited_fns.insert(decl.name.as_str()) {
            return;
        }
        let params: HashSet<&'a str> = decl.params.iter().map(|p| p.name.as_str()).collect();
        let mut scopes = vec![params];
        self.visit_block(&decl.body, &mut scopes, depth + 1);
    }

    fn visit_block(&mut self, stmts: &'a [Stmt], scopes: &mut Vec<HashSet<&'a str>>, depth: usize) {
        if depth > MAX_WALK_DEPTH {
            return;
        }
        scopes.push(HashSet::new());
        for s in stmts {
            self.visit_stmt(s, scopes, depth + 1);
        }
        scopes.pop();
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt, scopes: &mut Vec<HashSet<&'a str>>, depth: usize) {
        if depth > MAX_WALK_DEPTH {
            return;
        }
        match stmt {
            Stmt::Block(stmts) => self.visit_block(stmts, scopes, depth + 1),
            Stmt::Let { name, init, .. } | Stmt::Const { name, init, .. } => {
                self.visit_expr(init, scopes, depth + 1);
                if let Some(top) = scopes.last_mut() {
                    top.insert(name.as_str());
                }
            }
            Stmt::Var { name, init, .. } => {
                if let Some(e) = init {
                    self.visit_expr(e, scopes, depth + 1);
                }
                if let Some(top) = scopes.last_mut() {
                    top.insert(name.as_str());
                }
            }
            Stmt::Assign { lhs, rhs, .. } => {
                self.visit_expr(lhs, scopes, depth + 1);
                self.visit_expr(rhs, scopes, depth + 1);
            }
            Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => {
                self.visit_expr(rhs, scopes, depth + 1);
            }
            Stmt::IncrDecr { lhs, .. } => self.visit_expr(lhs, scopes, depth + 1),
            Stmt::Return { value: Some(e), .. } => self.visit_expr(e, scopes, depth + 1),
            Stmt::If { cond, then_body, else_body, .. } => {
                self.visit_expr(cond, scopes, depth + 1);
                self.visit_block(then_body, scopes, depth + 1);
                if let Some(eb) = else_body {
                    self.visit_block(eb, scopes, depth + 1);
                }
            }
            Stmt::For { init, cond, update, body, .. } => {
                scopes.push(HashSet::new());
                if let Some(i) = init { self.visit_stmt(i, scopes, depth + 1); }
                if let Some(c) = cond { self.visit_expr(c, scopes, depth + 1); }
                self.visit_block(body, scopes, depth + 1);
                if let Some(u) = update { self.visit_stmt(u, scopes, depth + 1); }
                scopes.pop();
            }
            Stmt::While { cond, body, .. } => {
                self.visit_expr(cond, scopes, depth + 1);
                self.visit_block(body, scopes, depth + 1);
            }
            Stmt::Loop { body, continuing, .. } => {
                scopes.push(HashSet::new());
                for s in body { self.visit_stmt(s, scopes, depth + 1); }
                if let Some(cont) = continuing { self.visit_block(cont, scopes, depth + 1); }
                scopes.pop();
            }
            Stmt::Switch { selector, cases, .. } => {
                self.visit_expr(selector, scopes, depth + 1);
                for case in cases {
                    for sel in &case.selectors { self.visit_expr(sel, scopes, depth + 1); }
                    self.visit_block(&case.body, scopes, depth + 1);
                }
            }
            Stmt::Return { value: None, .. } | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr, scopes: &[HashSet<&'a str>], depth: usize) {
        if depth > MAX_WALK_DEPTH {
            return;
        }
        match expr {
            Expr::Lit(_) => {}
            Expr::Ident(name) => {
                if !is_shadowed(scopes, name) && self.globals.contains(name.as_str()) {
                    self.reachable_globals.insert(name.as_str());
                }
            }
            Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
                self.visit_expr(expr, scopes, depth + 1);
            }
            Expr::Binary { left, right, .. } | Expr::Index { base: left, index: right } => {
                self.visit_expr(left, scopes, depth + 1);
                self.visit_expr(right, scopes, depth + 1);
            }
            Expr::Call { callee, template_args, args } => {
                for ta in template_args {
                    if let TemplateArg::Expr(e) = ta { self.visit_expr(e, scopes, depth + 1); }
                }
                for arg in args { self.visit_expr(arg, scopes, depth + 1); }
                if !is_shadowed(scopes, callee)
                    && let Some(&target) = self.helpers.get(callee.as_str())
                {
                    self.visit_fn(target, depth + 1);
                }
            }
        }
    }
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
    let wg_globals: Vec<(u32, Type)> = {
        let (_, rg) = collect_reachable(b.module, &f.name);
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

    pub(super) fn emit_ptr_call_arg(
        &mut self,
        expr: &Expr,
        space: AddressSpace,
        inner: &Type,
        copy_backs: &mut Vec<PtrCopyBack>,
    ) -> Result<u32, WgslError> {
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
        if is_mem_obj {
            return Ok(ptr_id);
        }
        if expected_sc == SC_WORKGROUP {
            return Err(WgslError::msg(
                "SPIR-V: sub-object ptr<workgroup, ...> call argument requires whole workgroup variable",
            ));
        }
        if type_contains_atomic(self.b.module, inner)? {
            return Err(WgslError::msg(
                "SPIR-V: cannot copy-in/copy-out sub-object pointer containing atomic",
            ));
        }
        if let Some(existing) =
            copy_backs.iter().find(|cb| cb.orig_ptr == ptr_id && cb.sc == expected_sc)
        {
            return Ok(existing.tmp_ptr);
        }
        let ptr_ty = self.b.intern_type(SpvType::Ptr(expected_sc, Box::new(expected_spv)))?;
        let tmp_ptr = self.b.alloc_id();
        let target_buf =
            if expected_sc == SC_FUNCTION { &mut self.vars } else { &mut self.b.types_consts };
        push_inst(target_buf, OP_VARIABLE, &[ptr_ty, tmp_ptr, expected_sc]);
        let init = self.load_from_ptr(ptr_id, inner, expected_sc)?;
        push_inst(&mut self.body, OP_STORE, &[tmp_ptr, init.id]);
        copy_backs.push(PtrCopyBack {
            orig_ptr: ptr_id,
            tmp_ptr,
            sc: expected_sc,
            ty: inner.clone(),
        });
        Ok(tmp_ptr)
    }

    pub(super) fn flush_ptr_copy_backs(
        &mut self,
        copy_backs: &[PtrCopyBack],
    ) -> Result<(), WgslError> {
        for cb in copy_backs {
            let updated = self.load_from_ptr(cb.tmp_ptr, &cb.ty, cb.sc)?;
            push_inst(&mut self.body, OP_STORE, &[cb.orig_ptr, updated.id]);
        }
        Ok(())
    }
}
