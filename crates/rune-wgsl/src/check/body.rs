//! Function-body semantic validation: identifier resolution, mutability/storage-access checks,
//! return-type compatibility, loop/switch control-flow rules, and call arity checking.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};

use super::eval::{self, MAX_CHECK_DEPTH};
use super::matrix::{
    assign_to_bin, check_member_ty, contains_runtime_sized_array, index_result_ty,
    resolve_const_types, validate_call_graph,
};
use super::{CheckCtx, ConstValue, Scalar, Type, ops};
use crate::ast::*;
use crate::lexer::Span;
use crate::{WgslError, WgslStage};

#[path = "tex_builtins.rs"]
mod tex_builtins;
#[cfg(all(test, feature = "hlsl", feature = "msl", feature = "spv"))]
#[path = "texture_type_tests.rs"]
mod texture_type_tests;

#[derive(Clone, Debug)]
pub(super) struct Binding {
    ty: Type,
    view: Option<(AddressSpace, AccessMode)>,
    const_val: Option<Option<ConstValue>>,
    abs_vec: (bool, bool),
    is_ms_tex: bool,
}

#[derive(Clone)]
pub(super) struct FnSig {
    param_tys: Vec<Type>,
    param_ms: Vec<bool>,
    ret_ty: Type,
}

pub(super) fn validate_all_bodies(
    ast: &Module,
    ctx: &CheckCtx,
    globals: &[super::GlobalBindingInfo],
) -> Result<(), WgslError> {
    let mut fn_sigs: HashMap<&str, FnSig> = HashMap::with_capacity(ast.functions.len());
    for f in &ast.functions {
        let ret_ty = match &f.return_ty {
            Some(rt) => ctx.resolve_type(rt, f.span)?,
            None => Type::Void,
        };
        let mut param_tys = Vec::with_capacity(f.params.len());
        let mut param_ms = Vec::with_capacity(f.params.len());
        for p in &f.params {
            param_tys.push(ctx.resolve_type(&p.ty, p.span)?);
            param_ms.push(tex_builtins::is_ast_multisampled_tex(ast, &p.ty));
        }
        fn_sigs.insert(&f.name, FnSig { param_tys, param_ms, ret_ty });
    }

    let mut global_bindings: HashMap<&str, (usize, Binding)> = HashMap::with_capacity(globals.len());
    for (idx, g) in globals.iter().enumerate() {
        let view = match g.space {
            AddressSpace::Private | AddressSpace::Workgroup => {
                Some((g.space, AccessMode::ReadWrite))
            }
            AddressSpace::Storage => Some((g.space, g.access.unwrap_or(AccessMode::Read))),
            AddressSpace::Uniform => Some((g.space, AccessMode::Read)),
            AddressSpace::Function | AddressSpace::Immediate | AddressSpace::Handle => None,
        };
        let is_ms_tex = ast.globals.get(idx).and_then(|d| d.ty.as_ref()).is_some_and(|t| tex_builtins::is_ast_multisampled_tex(ast, t));
        global_bindings.insert(&g.name, (idx, Binding { ty: g.ty.clone(), view, const_val: None, abs_vec: (false, false), is_ms_tex }));
    }
    let (abs_vecs, const_types) = tex_builtins::with_probe_abs_vecs(ast, ctx, || resolve_const_types(ast, ctx));
    let const_types = const_types?;
    validate_call_graph(&ast.functions)?;
    let mut fn_usage: HashMap<&str, (Vec<usize>, Vec<&str>)> =
        HashMap::with_capacity(ast.functions.len());
    let mut deriv_fns: HashMap<&str, (String, Span)> = HashMap::new();

    for f in &ast.functions {
        let stage = f.attrs.iter().find_map(|a| match a.name.as_str() {
            "vertex" => Some(WgslStage::Vertex),
            "fragment" => Some(WgslStage::Fragment),
            "compute" => Some(WgslStage::Compute),
            _ => None,
        });
        let ret_ty = fn_sigs[f.name.as_str()].ret_ty.clone();
        let mut scope = HashMap::new();
        for (p, &is_ms_tex) in f.params.iter().zip(&fn_sigs[f.name.as_str()].param_ms) {
            let pt = ctx.resolve_type(&p.ty, p.span)?;
            scope.insert(p.name.clone(), Binding { ty: pt, view: None, const_val: None, abs_vec: (false, false), is_ms_tex });
        }
        let mut bc = BodyChecker {
            ctx,
            fn_sigs: &fn_sigs,
            globals: &global_bindings,
            const_types: &const_types,
            abs_vecs: Some(&abs_vecs),
            scopes: vec![scope],
            ret_ty,
            stage,
            loop_depth: 0,
            continuing_loop_floor: 0,
            switch_depth: 0,
            depth: 0,
            used_globals: Vec::new(),
            called_fns: Vec::new(),
            first_deriv: None,
        };
        bc.check_block(&f.body)?;
        if bc.ret_ty != Type::Void && !ops::block_always_returns(&f.body) {
            return Err(WgslError::at(
                f.span,
                format!("function '{}' does not return a value on all control paths", f.name),
            ));
        }
        if let Some(deriv) = bc.first_deriv {
            deriv_fns.insert(f.name.as_str(), deriv);
        }
        fn_usage.insert(f.name.as_str(), (bc.used_globals, bc.called_fns));
    }
    super::io::validate_entry_point_derivatives(ast, &fn_usage, &deriv_fns)?;
    super::io::validate_entry_point_bindings(ast, globals, &fn_usage)
}

pub(super) struct BodyChecker<'a> {
    ctx: &'a CheckCtx,
    fn_sigs: &'a HashMap<&'a str, FnSig>,
    globals: &'a HashMap<&'a str, (usize, Binding)>,
    const_types: &'a HashMap<&'a str, Type>,
    abs_vecs: Option<&'a HashMap<String, (bool, bool)>>,
    scopes: Vec<HashMap<String, Binding>>,
    ret_ty: Type,
    stage: Option<WgslStage>,
    loop_depth: u32,
    continuing_loop_floor: u32,
    switch_depth: u32,
    depth: u32,
    used_globals: Vec<usize>,
    called_fns: Vec<&'a str>,
    first_deriv: Option<(String, Span)>,
}

impl<'a> BodyChecker<'a> {
    pub(super) fn new_probe(
        ctx: &'a CheckCtx,
        fn_sigs: &'a HashMap<&'a str, FnSig>,
        globals: &'a HashMap<&'a str, (usize, Binding)>,
        const_types: &'a HashMap<&'a str, Type>,
    ) -> Self {
        Self {
            ctx,
            fn_sigs,
            globals,
            const_types,
            abs_vecs: None,
            scopes: Vec::new(),
            ret_ty: Type::Void,
            stage: None,
            loop_depth: 0,
            continuing_loop_floor: 0,
            switch_depth: 0,
            depth: 0,
            used_globals: Vec::new(),
            called_fns: Vec::new(),
            first_deriv: None,
        }
    }

    fn lookup_scalar_const(&self, name: &str) -> Option<ConstValue> {
        for s in self.scopes.iter().rev() {
            if let Some(b) = s.get(name) {
                return b.const_val.flatten();
            }
        }
        if self.globals.contains_key(name) {
            return None;
        }
        self.ctx.consts.get(name).copied()
    }

    fn lookup_abs_vec(&self, name: &str) -> (bool, bool) {
        if let Some(b) = self.scopes.iter().rev().find_map(|s| s.get(name)) { return b.abs_vec; }
        if self.globals.contains_key(name) { return (false, false); }
        self.abs_vecs.map_or_else(|| tex_builtins::lookup_probe_abs_vec(name), |m| m.get(name).copied().unwrap_or((false, false)))
    }

    fn expr_is_ms_tex(&self, expr: &Expr) -> bool {
        let Expr::Ident(name) = expr else { return false };
        if let Some(b) = self.scopes.iter().rev().find_map(|s| s.get(name)) { return b.is_ms_tex; }
        self.globals.get(name.as_str()).is_some_and(|(_, b)| b.is_ms_tex)
    }

    fn local_const_env(&self) -> (BTreeMap<String, ConstValue>, HashSet<String>, HashSet<String>) {
        let mut consts = self.ctx.consts.clone();
        let mut composites = self.ctx.composite_consts.clone();
        let mut f16_names: HashSet<String> = self
            .const_types
            .iter()
            .filter_map(|(&k, t)| {
                (*t == Type::Scalar(Scalar::F16) && self.ctx.consts.contains_key(k))
                    .then(|| k.to_owned())
            })
            .collect();
        for scope in &self.scopes {
            for (k, b) in scope {
                f16_names.remove(k);
                match b.const_val {
                    Some(Some(v)) => {
                        composites.remove(k);
                        consts.insert(k.clone(), v);
                        if b.ty == Type::Scalar(Scalar::F16) { f16_names.insert(k.clone()); }
                    }
                    Some(None) => {
                        consts.remove(k);
                        composites.insert(k.clone());
                    }
                    None => {
                        consts.remove(k);
                        composites.remove(k);
                    }
                }
            }
        }
        (consts, composites, f16_names)
    }

    fn lookup(&mut self, name: &str) -> Option<Binding> {
        for s in self.scopes.iter().rev() {
            if let Some(b) = s.get(name) {
                return Some(b.clone());
            }
        }
        if let Some((idx, g)) = self.globals.get(name) {
            self.used_globals.push(*idx);
            return Some(g.clone());
        }
        if let Some(ty) = self.const_types.get(name) {
            let const_val = self.ctx.consts.get(name).copied().map(Some)
                .or_else(|| self.ctx.composite_consts.contains(name).then_some(None));
            return Some(Binding { ty: ty.clone(), view: None, const_val, abs_vec: (false, false), is_ms_tex: false });
        }
        None
    }

    fn insert_local(&mut self, name: String, binding: Binding) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name, binding);
        }
    }

    fn check_block(&mut self, stmts: &[Stmt]) -> Result<(), WgslError> {
        self.scopes.push(HashMap::new());
        for s in stmts {
            self.check_stmt(s)?;
        }
        self.scopes.pop();
        Ok(())
    }

    fn check_stmt(&mut self, stmt: &Stmt) -> Result<(), WgslError> {
        self.depth += 1;
        let res = if self.depth > MAX_CHECK_DEPTH {
            Err(WgslError::at(ops::stmt_span(stmt), "expression exceeds maximum validation depth"))
        } else {
            self.check_stmt_inner(stmt)
        };
        self.depth -= 1;
        res
    }

    fn reject_runtime_array(&self, name: &str, ty: &Type, span: Span) -> Result<(), WgslError> {
        if contains_runtime_sized_array(&self.ctx.structs, ty) {
            return Err(WgslError::at(
                span,
                format!("runtime-sized array is not allowed in local declaration '{name}'"),
            ));
        }
        Ok(())
    }

    fn check_stmt_inner(&mut self, stmt: &Stmt) -> Result<(), WgslError> {
        match stmt {
            Stmt::Block(stmts) => self.check_block(stmts),
            Stmt::Let { name, ty, init, span } => {
                let init_ty = self.check_expr(init, *span)?;
                let final_ty = match ty {
                    Some(t) => {
                        let declared = self.ctx.resolve_type(t, *span)?;
                        let lookup = |n: &str| self.lookup_scalar_const(n);
                        if !ops::types_compatible_with_expr_in(&declared, &init_ty, init, &lookup) {
                            return Err(WgslError::at(
                                *span,
                                format!("initializer type mismatch for '{name}': expected {declared:?}, got {init_ty:?}"),
                            ));
                        }
                        declared
                    }
                    None => init_ty,
                };
                self.reject_runtime_array(name, &final_ty, *span)?;
                let is_ms_tex = self.expr_is_ms_tex(init);
                self.insert_local(name.clone(), Binding { ty: final_ty, view: None, const_val: None, abs_vec: (false, false), is_ms_tex });
                Ok(())
            }
            Stmt::Const { name, ty, init, span } => {
                let init_ty = self.check_expr(init, *span)?;
                let declared = match ty {
                    Some(t) => Some(self.ctx.resolve_type(t, *span)?),
                    None => None,
                };
                let hint = declared.as_ref().and_then(eval::scalar_type_hint);
                let (consts, composites, f16_names) = self.local_const_env();
                let const_val = eval::validate_const_expr_f16(
                    &consts, &composites, &self.ctx.structs, &self.ctx.aliases,
                    &f16_names, init, hint.as_ref().or(ty.as_ref()), *span, self.depth,
                )?.map(|(v, _)| v);
                let final_ty = if let Some(d) = declared {
                    let lookup = |n: &str| consts.get(n).copied();
                    if !ops::types_compatible_with_expr_in(&d, &init_ty, init, &lookup) {
                        return Err(WgslError::at(
                            *span,
                            format!("initializer type mismatch for '{name}': expected {d:?}, got {init_ty:?}"),
                        ));
                    }
                    d
                } else {
                    init_ty
                };
                self.reject_runtime_array(name, &final_ty, *span)?;
                let abs_vec = if ty.is_none() { ops::vec_abstractness(&|n| consts.get(n).copied(), &|n| self.lookup_abs_vec(n), init) } else { (false, false) };
                self.insert_local(name.clone(), Binding { ty: final_ty, view: None, const_val: Some(const_val), abs_vec, is_ms_tex: false });
                Ok(())
            }
            Stmt::Var { name, ty, init, span } => {
                let init_ty = match init {
                    Some(e) => Some(self.check_expr(e, *span)?),
                    None => None,
                };
                let final_ty = match (ty, init_ty) {
                    (Some(t), Some(it)) => {
                        let declared = self.ctx.resolve_type(t, *span)?;
                        let lookup = |n: &str| self.lookup_scalar_const(n);
                        if !ops::types_compatible_with_expr_in(&declared, &it, init.as_ref().unwrap(), &lookup) {
                            return Err(WgslError::at(
                                *span,
                                format!("var '{name}' initializer mismatch: expected {declared:?}, got {it:?}"),
                            ));
                        }
                        declared
                    }
                    (Some(t), None) => self.ctx.resolve_type(t, *span)?,
                    (None, Some(it)) => it,
                    (None, None) => {
                        return Err(WgslError::at(
                            *span,
                            format!("variable '{name}' requires type annotation or initializer"),
                        ));
                    }
                };
                self.reject_runtime_array(name, &final_ty, *span)?;
                self.insert_local(name.clone(), Binding { ty: final_ty, view: Some((AddressSpace::Function, AccessMode::ReadWrite)), const_val: None, abs_vec: (false, false), is_ms_tex: false });
                Ok(())
            }
            Stmt::Assign { lhs, op, rhs, span } => {
                let lhs_ty = self.check_lvalue_mutable(lhs, *span)?;
                let rhs_ty = self.check_expr(rhs, *span)?;
                let lookup = |n: &str| self.lookup_scalar_const(n);
                if *op == AssignOp::Assign {
                    if !ops::types_compatible_with_expr_in(&lhs_ty, &rhs_ty, rhs, &lookup) {
                        return Err(WgslError::at(
                            *span,
                            format!("assignment type mismatch: expected {lhs_ty:?}, got {rhs_ty:?}"),
                        ));
                    }
                } else {
                    let res_ty = ops::check_binary_type(assign_to_bin(*op), &lhs_ty, &rhs_ty, lhs, rhs, &lookup, *span)?;
                    if !ops::types_compatible_with_expr_in(&lhs_ty, &res_ty, rhs, &lookup) {
                        return Err(WgslError::at(
                            *span,
                            format!("compound assignment type mismatch: expected {lhs_ty:?}, got {res_ty:?}"),
                        ));
                    }
                }
                Ok(())
            }
            Stmt::PhonyAssign { rhs, span } => {
                let _ = self.check_expr(rhs, *span)?;
                Ok(())
            }
            Stmt::IncrDecr { lhs, span, .. } => {
                let lhs_ty = self.check_lvalue_mutable(lhs, *span)?;
                if !matches!(lhs_ty, Type::Scalar(Scalar::I32 | Scalar::U32)) {
                    return Err(WgslError::at(
                        *span,
                        format!("increment/decrement target must be writable i32 or u32, got {lhs_ty:?}"),
                    ));
                }
                Ok(())
            }
            Stmt::Return { value, span } => {
                let ret_ty = self.ret_ty.clone();
                match (&ret_ty, value) {
                    (Type::Void, Some(_)) => {
                        Err(WgslError::at(*span, "void function cannot return a value"))
                    }
                    (Type::Void, None) => Ok(()),
                    (_, None) => Err(WgslError::at(*span, "non-void function must return a value")),
                    (expected, Some(e)) => {
                        let got = self.check_expr(e, *span)?;
                        if !ops::types_return_compatible(expected, &got) {
                            return Err(WgslError::at(
                                *span,
                                format!("return type mismatch: expected {expected:?}, got {got:?}"),
                            ));
                        }
                        Ok(())
                    }
                }
            }
            Stmt::If { cond, then_body, else_body, span } => {
                let ct = self.check_expr(cond, *span)?;
                if ct != Type::Scalar(Scalar::Bool) {
                    return Err(WgslError::at(*span, format!("if condition must be bool, got {ct:?}")));
                }
                self.check_block(then_body)?;
                if let Some(eb) = else_body {
                    self.check_block(eb)?;
                }
                Ok(())
            }
            Stmt::For { init, cond, update, body, span } => {
                self.scopes.push(HashMap::new());
                if let Some(i) = init {
                    self.check_stmt(i)?;
                }
                if let Some(c) = cond {
                    let ct = self.check_expr(c, *span)?;
                    if ct != Type::Scalar(Scalar::Bool) {
                        self.scopes.pop();
                        return Err(WgslError::at(*span, format!("for condition must be bool, got {ct:?}")));
                    }
                }
                if let Some(u) = update {
                    self.check_stmt(u)?;
                }
                self.loop_depth += 1;
                let res = self.check_block(body);
                self.loop_depth -= 1;
                self.scopes.pop();
                res
            }
            Stmt::While { cond, body, span } => {
                let ct = self.check_expr(cond, *span)?;
                if ct != Type::Scalar(Scalar::Bool) {
                    return Err(WgslError::at(*span, format!("while condition must be bool, got {ct:?}")));
                }
                self.loop_depth += 1;
                let res = self.check_block(body);
                self.loop_depth -= 1;
                res
            }
            Stmt::Loop { body, continuing, .. } => {
                self.scopes.push(HashMap::new());
                self.loop_depth += 1;
                let mut res = Ok(());
                for s in body {
                    if let Err(e) = self.check_stmt(s) {
                        res = Err(e);
                        break;
                    }
                }
                if res.is_ok()
                    && let Some(cont) = continuing
                {
                    let prev_floor = self.continuing_loop_floor;
                    self.continuing_loop_floor = self.loop_depth;
                    res = self.check_block(cont);
                    self.continuing_loop_floor = prev_floor;
                }
                self.loop_depth -= 1;
                self.scopes.pop();
                res
            }
            Stmt::Switch { selector, cases, span } => self.check_switch(selector, cases, *span),
            Stmt::Break(span) => {
                if self.loop_depth == 0 && self.switch_depth == 0 {
                    Err(WgslError::at(*span, "`break` outside loop or switch"))
                } else {
                    Ok(())
                }
            }
            Stmt::Continue(span) => {
                if self.loop_depth == 0 {
                    Err(WgslError::at(*span, "`continue` outside loop"))
                } else if self.loop_depth <= self.continuing_loop_floor {
                    Err(WgslError::at(*span, "`continue` is not allowed directly inside `continuing`"))
                } else {
                    Ok(())
                }
            }
            Stmt::Discard(span) => {
                if self.stage == Some(WgslStage::Vertex) || self.stage == Some(WgslStage::Compute) {
                    Err(WgslError::at(*span, "`discard` is only valid in fragment shaders"))
                } else {
                    Ok(())
                }
            }
            Stmt::Expr(e) => {
                let _ = self.check_expr(e, Span::default())?;
                Ok(())
            }
        }
    }

    fn check_switch(
        &mut self,
        selector: &Expr,
        cases: &[SwitchCase],
        span: Span,
    ) -> Result<(), WgslError> {
        let sel_ty = self.check_expr(selector, span)?;
        let sel_is_ai = ops::is_abstract_int_expr_in(&|n: &str| self.lookup_scalar_const(n), selector);
        let sel_scalar = match sel_ty {
            Type::Scalar(s @ (Scalar::I32 | Scalar::U32)) => s,
            other => {
                return Err(WgslError::at(span, format!("switch selector must be i32 or u32, got {other:?}")));
            }
        };
        let (consts, _, f16_names) = self.local_const_env();
        let (mut default_count, mut inferred) = (0u32, (!sel_is_ai).then_some(sel_scalar));
        let (mut seen_i32, mut seen_u32, mut seen_ai) = (HashSet::new(), HashSet::new(), Vec::new());
        self.switch_depth += 1;
        let mut res = Ok(());
        'cases: for c in cases {
            if c.is_default {
                default_count += 1;
                if default_count > 1 {
                    res = Err(WgslError::at(span, "switch statement has duplicate `default` clause"));
                    break;
                }
            }
            for sel in &c.selectors {
                let val = match eval::eval_const_in_f16(&consts, &f16_names, sel, None, span, self.depth) {
                    Ok(v) => v,
                    Err(e) => { res = Err(e); break 'cases; }
                };
                if let Err(e) = self.check_expr(sel, span) {
                    res = Err(e);
                    break 'cases;
                }
                if let Err(e) = eval::record_switch_case_value(
                    val, &mut inferred, &mut seen_i32, &mut seen_u32, &mut seen_ai, span,
                ) {
                    res = Err(e);
                    break 'cases;
                }
            }
            if let Err(e) = self.check_block(&c.body) {
                res = Err(e);
                break;
            }
        }
        self.switch_depth -= 1;
        res?;
        if default_count == 0 {
            return Err(WgslError::at(span, "switch statement must have a `default` clause"));
        }
        if sel_is_ai
            && let Some(target_s) = inferred
            && let Ok(ConstValue::AbstractInt(v)) = eval::eval_const_in_f16(&consts, &f16_names, selector, None, span, self.depth)
        {
            let ok = match target_s {
                Scalar::U32 => u32::try_from(v).is_ok(),
                Scalar::I32 => i32::try_from(v).is_ok(),
                _ => true,
            };
            if !ok {
                return Err(WgslError::at(span, format!("switch selector {v} out of {target_s:?} range")));
            }
        }
        Ok(())
    }

    fn check_lvalue_mutable(&mut self, expr: &Expr, span: Span) -> Result<Type, WgslError> {
        let (ty, view) = self.eval_place(expr, span, true)?;
        match view {
            Some((_, AccessMode::ReadWrite)) => Ok(ty),
            Some(_) => Err(WgslError::at(span, "cannot assign to read-only reference")),
            None => Err(WgslError::at(span, "cannot assign to immutable or non-reference target")),
        }
    }

    fn eval_place(
        &mut self,
        expr: &Expr,
        span: Span,
        allow_vec_elem: bool,
    ) -> Result<(Type, Option<(AddressSpace, AccessMode)>), WgslError> {
        self.depth += 1;
        let res = if self.depth > MAX_CHECK_DEPTH {
            Err(WgslError::at(span, "expression exceeds maximum validation depth"))
        } else {
            self.eval_place_inner(expr, span, allow_vec_elem)
        };
        self.depth -= 1;
        res
    }

    fn eval_place_inner(
        &mut self,
        expr: &Expr,
        span: Span,
        allow_vec_elem: bool,
    ) -> Result<(Type, Option<(AddressSpace, AccessMode)>), WgslError> {
        match expr {
            Expr::Ident(name) => self
                .lookup(name)
                .map(|b| (b.ty, b.view))
                .ok_or_else(|| WgslError::at(span, format!("undefined identifier '{name}'"))),
            Expr::Unary { op: UnOp::Deref, expr } => match self.check_expr(expr, span)? {
                Type::Ptr { space, inner, access } => Ok((*inner, Some((space, access)))),
                other => {
                    Err(WgslError::at(span, format!("cannot dereference non-pointer type {other:?}")))
                }
            },
            Expr::Member { base, field } => {
                let (bt, bv) = self.eval_place(base, span, allow_vec_elem)?;
                let (deref, view) = match bt {
                    Type::Ptr { space, inner, access } => (*inner, Some((space, access))),
                    other => (other, bv),
                };
                let ty = check_member_ty(self.ctx, &deref, field, span)?;
                let out = match deref {
                    Type::Struct(_) => view,
                    Type::Vec(_, _) if allow_vec_elem && field.len() == 1 => view,
                    _ => None,
                };
                Ok((ty, out))
            }
            Expr::Index { base, index } => {
                let (bt, bv) = self.eval_place(base, span, allow_vec_elem)?;
                let _ = self.check_expr(index, span)?;
                let (deref, view) = match bt {
                    Type::Ptr { space, inner, access } => (*inner, Some((space, access))),
                    other => (other, bv),
                };
                let out = match &deref {
                    Type::Array { .. } | Type::Mat(..) => view,
                    Type::Vec(_, _) if allow_vec_elem => view,
                    _ => None,
                };
                Ok((index_result_ty(deref), out))
            }
            _ => Ok((self.check_expr(expr, span)?, None)),
        }
    }

    pub(super) fn check_expr(&mut self, expr: &Expr, span: Span) -> Result<Type, WgslError> {
        self.depth += 1;
        let res = if self.depth > MAX_CHECK_DEPTH {
            Err(WgslError::at(span, "expression exceeds maximum validation depth"))
        } else {
            self.check_expr_inner(expr, span)
        };
        self.depth -= 1;
        res
    }

    fn check_expr_inner(&mut self, expr: &Expr, span: Span) -> Result<Type, WgslError> {
        match expr {
            Expr::Lit(Literal::Bool(_)) => Ok(Type::Scalar(Scalar::Bool)),
            Expr::Lit(Literal::Int(_, Some('u'))) => Ok(Type::Scalar(Scalar::U32)),
            Expr::Lit(Literal::Int(_, _)) => Ok(Type::Scalar(Scalar::I32)),
            Expr::Lit(Literal::Float(_, Some('h'))) => Ok(Type::Scalar(Scalar::F16)),
            Expr::Lit(Literal::Float(_, _)) => Ok(Type::Scalar(Scalar::F32)),
            Expr::Ident(name) => {
                if let Some(b) = self.lookup(name) {
                    return Ok(b.ty);
                }
                Err(WgslError::at(span, format!("undefined identifier '{name}'")))
            }
            Expr::Unary { op: UnOp::AddrOf, expr } => {
                let (t, view) = self.eval_place(expr, span, false)?;
                let Some((space, access)) = view else {
                    return Err(WgslError::at(span, "cannot take address of non-reference expression"));
                };
                if matches!(t, Type::Ptr { .. }) {
                    return Err(WgslError::at(span, "cannot take address of pointer"));
                }
                Ok(Type::Ptr { space, inner: Box::new(t), access })
            }
            Expr::Unary { op: UnOp::Deref, expr } => match self.check_expr(expr, span)? {
                Type::Ptr { inner, .. } => Ok(*inner),
                other => {
                    Err(WgslError::at(span, format!("cannot dereference non-pointer type {other:?}")))
                }
            },
            Expr::Unary { op, expr } => {
                let inner = self.check_expr(expr, span)?;
                ops::check_unary_type(*op, &inner, expr, &|n: &str| self.lookup_scalar_const(n), span)
            }
            Expr::Binary { op, left, right } => {
                let lt = self.check_expr(left, span)?;
                let rt = self.check_expr(right, span)?;
                ops::check_binary_type(*op, &lt, &rt, left, right, &|n: &str| self.lookup_scalar_const(n), span)
            }
            Expr::Member { base, field } => {
                let bt = self.check_expr(base, span)?;
                check_member_ty(self.ctx, &bt, field, span)
            }
            Expr::Index { base, index } => {
                let bt = self.check_expr(base, span)?;
                let _ = self.check_expr(index, span)?;
                Ok(index_result_ty(bt))
            }
            Expr::Call { callee, template_args, args } => {
                let mut arg_tys = Vec::with_capacity(args.len());
                for a in args {
                    arg_tys.push(self.check_expr(a, span)?);
                }
                if self.scopes.iter().rev().any(|s| s.contains_key(callee.as_str())) {
                    return Err(WgslError::at(
                        span,
                        format!("cannot call shadowed local '{callee}' as a function"),
                    ));
                }
                if let Some((&callee_name, sig)) = self.fn_sigs.get_key_value(callee.as_str()) {
                    if args.len() != sig.param_tys.len() {
                        return Err(WgslError::at(span, format!("function '{callee}' expects {} arguments, got {}", sig.param_tys.len(), args.len())));
                    }
                    let lookup = |n: &str| self.lookup_scalar_const(n);
                    for (idx, ((param_ty, got_ty), arg_expr)) in sig.param_tys.iter().zip(&arg_tys).zip(args).enumerate() {
                        if !ops::types_compatible_with_expr_in(param_ty, got_ty, arg_expr, &lookup) {
                            return Err(WgslError::at(span, format!("argument {} of '{callee}' type mismatch: expected {param_ty:?}, got {got_ty:?}", idx + 1)));
                        }
                        let expected_ms = sig.param_ms[idx];
                        if expected_ms != self.expr_is_ms_tex(arg_expr) {
                            let kind = if expected_ms { "multisampled" } else { "non-multisampled" };
                            return Err(WgslError::at(span, format!("argument {} of '{callee}' type mismatch: expected {kind} texture", idx + 1)));
                        }
                    }
                    let ret_ty = sig.ret_ty.clone();
                    self.called_fns.push(callee_name);
                    return Ok(ret_ty);
                }
                if let Some(sl) = self.ctx.structs.get(callee) {
                    let lookup = |n: &str| self.lookup_scalar_const(n);
                    ops::validate_struct_ctor_args(callee, sl, args, &arg_tys, &lookup, span)?;
                    return Ok(Type::Struct(callee.clone()));
                }
                if let Some(ty) = self.resolve_builtin_or_ctor(callee, template_args, args, &arg_tys, span)? {
                    return Ok(ty);
                }
                Err(WgslError::at(span, format!("unknown function or type '{callee}'")))
            }
        }
    }

    fn resolve_builtin_or_ctor(
        &mut self,
        callee: &str,
        template_args: &[TemplateArg],
        args: &[Expr],
        arg_tys: &[Type],
        span: Span,
    ) -> Result<Option<Type>, WgslError> {
        let resolved = {
            let lookup = |n: &str| self.lookup_scalar_const(n);
            if let Some(ty) = ops::resolve_type_ctor(
                self.ctx, callee, template_args, args, arg_tys, &lookup, span,
            )? {
                return Ok(Some(ty));
            }
            if let Some(ty) = tex_builtins::resolve_texture_builtin_return(callee, args, arg_tys, &|e| self.expr_is_ms_tex(e), span)? {
                return Ok(Some(ty));
            }
            if let Some(ty) = ops::resolve_std_builtin_return(callee, args, arg_tys, &lookup, span)? {
                return Ok(Some(ty));
            }
            tex_builtins::resolve_math_or_derivative_builtin(callee, args, arg_tys, &lookup, &|n| self.lookup_abs_vec(n), span)?
        };
        if let Some(ty) = resolved {
            if tex_builtins::is_derivative_builtin(callee) {
                if matches!(self.stage, Some(WgslStage::Vertex | WgslStage::Compute)) {
                    return Err(WgslError::at(span, format!("`{callee}` is only valid in fragment shaders")));
                }
                if self.stage.is_none() {
                    self.first_deriv.get_or_insert_with(|| (callee.to_owned(), span));
                }
            }
            return Ok(Some(ty));
        }
        Ok(None)
    }
}
