//! Function-body semantic validation: identifier resolution, mutability/storage-access checks,
//! return-type compatibility, loop/switch control-flow rules, and call arity checking.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use super::matrix::{
    assign_to_bin, check_binary_type, check_member_ty, index_result_ty, resolve_const_types,
    validate_call_graph, validate_mat_ctor_args,
};
use super::{CheckCtx, Scalar, Type, parse_mat_alias, parse_mat_dims};
use crate::wgsl::ast::*;
use crate::wgsl::lexer::Span;
use crate::wgsl::{WgslError, WgslStage};

#[derive(Clone, Debug)]
pub(super) struct Binding {
    ty: Type,
    view: Option<(AddressSpace, AccessMode)>,
}

#[derive(Clone)]
pub(super) struct FnSig {
    param_tys: Vec<Type>,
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
        for p in &f.params {
            param_tys.push(ctx.resolve_type(&p.ty, p.span)?);
        }
        fn_sigs.insert(&f.name, FnSig { param_tys, ret_ty });
    }

    let mut global_bindings: HashMap<&str, Binding> = HashMap::new();
    for g in globals {
        let view = match g.space {
            AddressSpace::Private | AddressSpace::Workgroup => {
                Some((g.space, AccessMode::ReadWrite))
            }
            AddressSpace::Storage => Some((g.space, g.access.unwrap_or(AccessMode::Read))),
            AddressSpace::Uniform => Some((g.space, AccessMode::Read)),
            AddressSpace::Function | AddressSpace::Immediate | AddressSpace::Handle => None,
        };
        global_bindings.insert(&g.name, Binding { ty: g.ty.clone(), view });
    }
    let const_types = resolve_const_types(ast, ctx, &fn_sigs, &global_bindings)?;
    validate_call_graph(&ast.functions)?;

    for f in &ast.functions {
        let stage = f.attrs.iter().find_map(|a| match a.name.as_str() {
            "vertex" => Some(WgslStage::Vertex),
            "fragment" => Some(WgslStage::Fragment),
            "compute" => Some(WgslStage::Compute),
            _ => None,
        });
        let ret_ty = fn_sigs[f.name.as_str()].ret_ty.clone();
        let mut scope = HashMap::new();
        for p in &f.params {
            let pt = ctx.resolve_type(&p.ty, p.span)?;
            scope.insert(p.name.clone(), Binding { ty: pt, view: None });
        }
        let mut bc = BodyChecker {
            ctx,
            fn_sigs: &fn_sigs,
            globals: &global_bindings,
            const_types: &const_types,
            scopes: vec![scope],
            ret_ty,
            stage,
            loop_depth: 0,
            switch_depth: 0,
        };
        bc.check_block(&f.body)?;
    }
    Ok(())
}

pub(super) struct BodyChecker<'a> {
    ctx: &'a CheckCtx,
    fn_sigs: &'a HashMap<&'a str, FnSig>,
    globals: &'a HashMap<&'a str, Binding>,
    const_types: &'a HashMap<&'a str, Type>,
    scopes: Vec<HashMap<String, Binding>>,
    ret_ty: Type,
    stage: Option<WgslStage>,
    loop_depth: u32,
    switch_depth: u32,
}

impl<'a> BodyChecker<'a> {
    pub(super) fn new_probe(
        ctx: &'a CheckCtx,
        fn_sigs: &'a HashMap<&'a str, FnSig>,
        globals: &'a HashMap<&'a str, Binding>,
        const_types: &'a HashMap<&'a str, Type>,
    ) -> Self {
        Self {
            ctx,
            fn_sigs,
            globals,
            const_types,
            scopes: Vec::new(),
            ret_ty: Type::Void,
            stage: None,
            loop_depth: 0,
            switch_depth: 0,
        }
    }
    fn lookup(&self, name: &str) -> Option<Binding> {
        for s in self.scopes.iter().rev() {
            if let Some(b) = s.get(name) {
                return Some(b.clone());
            }
        }
        if let Some(g) = self.globals.get(name) {
            return Some(g.clone());
        }
        if let Some(ty) = self.const_types.get(name) {
            return Some(Binding { ty: ty.clone(), view: None });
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
        match stmt {
            Stmt::Block(stmts) => self.check_block(stmts),
            Stmt::Let { name, ty, init, span } | Stmt::Const { name, ty, init, span } => {
                let init_ty = self.check_expr(init, *span)?;
                let final_ty = match ty {
                    Some(t) => {
                        let declared = self.ctx.resolve_type(t, *span)?;
                        if !types_compatible_with_expr(&declared, &init_ty, init) {
                            return Err(WgslError::at(
                                *span,
                                format!("initializer type mismatch for '{name}': expected {declared:?}, got {init_ty:?}"),
                            ));
                        }
                        declared
                    }
                    None => init_ty,
                };
                self.insert_local(name.clone(), Binding { ty: final_ty, view: None });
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
                        if !types_compatible_with_expr(&declared, &it, init.as_ref().unwrap()) {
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
                self.insert_local(
                    name.clone(),
                    Binding {
                        ty: final_ty,
                        view: Some((AddressSpace::Function, AccessMode::ReadWrite)),
                    },
                );
                Ok(())
            }
            Stmt::Assign { lhs, op, rhs, span } => {
                let lhs_ty = self.check_lvalue_mutable(lhs, *span)?;
                let rhs_ty = self.check_expr(rhs, *span)?;
                if *op == AssignOp::Assign {
                    if !types_compatible_with_expr(&lhs_ty, &rhs_ty, rhs) {
                        return Err(WgslError::at(
                            *span,
                            format!("assignment type mismatch: expected {lhs_ty:?}, got {rhs_ty:?}"),
                        ));
                    }
                } else {
                    let res_ty = check_binary_type(assign_to_bin(*op), &lhs_ty, &rhs_ty, lhs, rhs, *span)?;
                    if !types_compatible_with_expr(&lhs_ty, &res_ty, rhs) {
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
            Stmt::Return { value, span } => match (&self.ret_ty, value) {
                (Type::Void, Some(_)) => {
                    Err(WgslError::at(*span, "void function cannot return a value"))
                }
                (Type::Void, None) => Ok(()),
                (_, None) => Err(WgslError::at(*span, "non-void function must return a value")),
                (expected, Some(e)) => {
                    let got = self.check_expr(e, *span)?;
                    if !types_return_compatible(expected, &got) {
                        return Err(WgslError::at(
                            *span,
                            format!("return type mismatch: expected {expected:?}, got {got:?}"),
                        ));
                    }
                    Ok(())
                }
            },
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
                self.loop_depth += 1;
                let mut res = self.check_block(body);
                if res.is_ok()
                    && let Some(cont) = continuing
                {
                    res = self.check_block(cont);
                }
                self.loop_depth -= 1;
                res
            }
            Stmt::Switch { selector, cases, span } => {
                let _ = self.check_expr(selector, *span)?;
                self.switch_depth += 1;
                let mut res = Ok(());
                for c in cases {
                    for sel in &c.selectors {
                        if let Err(e) = self.check_expr(sel, *span) {
                            res = Err(e);
                            break;
                        }
                    }
                    if res.is_err() {
                        break;
                    }
                    if let Err(e) = self.check_block(&c.body) {
                        res = Err(e);
                        break;
                    }
                }
                self.switch_depth -= 1;
                res
            }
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

    fn check_lvalue_mutable(&self, expr: &Expr, span: Span) -> Result<Type, WgslError> {
        let (ty, view) = self.eval_place(expr, span, true)?;
        match view {
            Some((_, AccessMode::ReadWrite)) => Ok(ty),
            Some(_) => Err(WgslError::at(span, "cannot assign to read-only reference")),
            None => Err(WgslError::at(span, "cannot assign to immutable or non-reference target")),
        }
    }

    fn eval_place(
        &self,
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
                other => Ok((other, None)),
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

    pub(super) fn check_expr(&self, expr: &Expr, span: Span) -> Result<Type, WgslError> {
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
                other => Ok(other),
            },
            Expr::Unary { expr, .. } => self.check_expr(expr, span),
            Expr::Binary { op, left, right } => {
                let lt = self.check_expr(left, span)?;
                let rt = self.check_expr(right, span)?;
                check_binary_type(*op, &lt, &rt, left, right, span)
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
                if let Some(sig) = self.fn_sigs.get(callee.as_str()) {
                    if args.len() != sig.param_tys.len() {
                        return Err(WgslError::at(
                            span,
                            format!(
                                "function '{callee}' expects {} arguments, got {}",
                                sig.param_tys.len(),
                                args.len()
                            ),
                        ));
                    }
                    for (idx, ((param_ty, got_ty), arg_expr)) in
                        sig.param_tys.iter().zip(&arg_tys).zip(args).enumerate()
                    {
                        if !types_compatible_with_expr(param_ty, got_ty, arg_expr) {
                            return Err(WgslError::at(
                                span,
                                format!(
                                    "argument {} of '{callee}' type mismatch: expected {param_ty:?}, got {got_ty:?}",
                                    idx + 1
                                ),
                            ));
                        }
                    }
                    return Ok(sig.ret_ty.clone());
                }
                if let Some(sl) = self.ctx.structs.get(callee) {
                    if !args.is_empty() && args.len() != sl.fields.len() {
                        return Err(WgslError::at(
                            span,
                            format!(
                                "struct '{callee}' expects {} fields, got {}",
                                sl.fields.len(),
                                args.len()
                            ),
                        ));
                    }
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
        &self,
        callee: &str,
        template_args: &[TemplateArg],
        args: &[Expr],
        arg_tys: &[Type],
        span: Span,
    ) -> Result<Option<Type>, WgslError> {
        // Type constructors & casts
        if matches!(callee, "bool" | "i32" | "u32" | "f32" | "f16") {
            let s = match callee {
                "bool" => Scalar::Bool,
                "i32" => Scalar::I32,
                "u32" => Scalar::U32,
                "f16" => Scalar::F16,
                _ => Scalar::F32,
            };
            return Ok(Some(Type::Scalar(s)));
        }
        if let Some(ty) = match callee {
            "vec2f" => Some(Type::Vec(2, Scalar::F32)),
            "vec3f" => Some(Type::Vec(3, Scalar::F32)),
            "vec4f" => Some(Type::Vec(4, Scalar::F32)),
            "vec2u" => Some(Type::Vec(2, Scalar::U32)),
            "vec3u" => Some(Type::Vec(3, Scalar::U32)),
            "vec4u" => Some(Type::Vec(4, Scalar::U32)),
            "vec2i" => Some(Type::Vec(2, Scalar::I32)),
            "vec3i" => Some(Type::Vec(3, Scalar::I32)),
            "vec4i" => Some(Type::Vec(4, Scalar::I32)),
            "vec2h" => Some(Type::Vec(2, Scalar::F16)),
            "vec3h" => Some(Type::Vec(3, Scalar::F16)),
            "vec4h" => Some(Type::Vec(4, Scalar::F16)),
            other => parse_mat_alias(other).map(|(c, r, s)| Type::Mat(c, r, s)),
        } {
            if let Type::Mat(c, r, s) = ty {
                validate_mat_ctor_args(c, r, s, args, arg_tys, span)?;
            }
            return Ok(Some(ty));
        }
        if matches!(callee, "vec2" | "vec3" | "vec4") {
            let n = callee.as_bytes()[3] - b'0';
            let s = match template_args.first() {
                Some(TemplateArg::Type(t)) => match self.ctx.resolve_type(t, span)? {
                    Type::Scalar(s) => s,
                    _ => Scalar::F32,
                },
                _ => arg_tys.first().map_or(Scalar::F32, scalar_of_ty),
            };
            return Ok(Some(Type::Vec(n, s)));
        }
        if let Some((c, r)) = parse_mat_dims(callee) {
            let s = match template_args.first() {
                Some(TemplateArg::Type(t)) => match self.ctx.resolve_type(t, span)? {
                    Type::Scalar(s) => s,
                    other => {
                        return Err(WgslError::at(
                            span,
                            format!("matrix element type must be floating-point, got {other:?}"),
                        ));
                    }
                },
                _ => match arg_tys.first().map(scalar_of_ty) {
                    Some(Scalar::F16) => Scalar::F16,
                    Some(Scalar::F32) | None => Scalar::F32,
                    Some(_) if args.first().is_some_and(is_abstract_int_expr) => Scalar::F32,
                    Some(other) => {
                        return Err(WgslError::at(
                            span,
                            format!("matrix element type must be floating-point, got {other:?}"),
                        ));
                    }
                },
            };
            if !matches!(s, Scalar::F32 | Scalar::F16) {
                return Err(WgslError::at(
                    span,
                    format!("matrix element type must be floating-point, got {s:?}"),
                ));
            }
            validate_mat_ctor_args(c, r, s, args, arg_tys, span)?;
            return Ok(Some(Type::Mat(c, r, s)));
        }
        if let Some(ty) = self.ctx.aliases.get(callee) {
            if let Type::Mat(c, r, s) = *ty {
                validate_mat_ctor_args(c, r, s, args, arg_tys, span)?;
            }
            return Ok(Some(ty.clone()));
        }
        if callee == "array" {
            if !template_args.is_empty() {
                let Type::Array { elem, len: tpl_len, .. } = self.ctx.resolve_type(
                    &TypeExpr::Template { name: callee.to_owned(), args: template_args.to_vec() },
                    span,
                )? else {
                    unreachable!();
                };
                if tpl_len == Some(0) {
                    return Err(WgslError::at(span, "array length must be a positive integer"));
                }
                let len = if arg_tys.is_empty() {
                    tpl_len.ok_or_else(|| {
                        WgslError::at(span, "zero-value array constructor requires an explicit length")
                    })?
                } else {
                    if let Some(n) = tpl_len && arg_tys.len() != n as usize {
                        return Err(WgslError::at(
                            span,
                            format!("array constructor expects {n} elements, got {}", arg_tys.len()),
                        ));
                    }
                    arg_tys.len() as u32
                };
                return Ok(Some(Type::Array { elem, len: Some(len), stride: 0 }));
            }
            if arg_tys.is_empty() {
                return Err(WgslError::at(span, "array() requires at least one element"));
            }
            let elem = Box::new(arg_tys[0].clone());
            return Ok(Some(Type::Array { elem, len: Some(arg_tys.len() as u32), stride: 0 }));
        }
        if callee == "bitcast" {
            let target = match template_args.first() {
                Some(TemplateArg::Type(t)) => self.ctx.resolve_type(t, span)?,
                _ => Type::Scalar(Scalar::F32),
            };
            return Ok(Some(target));
        }

        // Standard WGSL builtins
        let first_ty = || arg_tys.first().cloned().unwrap_or(Type::Scalar(Scalar::F32));
        let vec_or_first = || {
            arg_tys.iter().find(|t| matches!(t, Type::Vec(..))).cloned().unwrap_or_else(first_ty)
        };
        let ty = match callee {
            "select" if arg_tys.len() == 3 => first_ty(),
            "any" | "all" if arg_tys.len() == 1 => Type::Scalar(Scalar::Bool),
            "dot" | "distance" if arg_tys.len() == 2 => Type::Scalar(Scalar::F32),
            "length" if arg_tys.len() == 1 => Type::Scalar(Scalar::F32),
            "determinant" if arg_tys.len() == 1 => match first_ty() {
                Type::Mat(c, r, s) if c == r => Type::Scalar(s),
                other => {
                    return Err(WgslError::at(
                        span,
                        format!("determinant() requires a square matrix, got {other:?}"),
                    ));
                }
            },
            "transpose" if arg_tys.len() == 1 => match first_ty() {
                Type::Mat(c, r, s) => Type::Mat(r, c, s),
                other => {
                    return Err(WgslError::at(
                        span,
                        format!("transpose() requires a matrix, got {other:?}"),
                    ));
                }
            },
            "sign" if arg_tys.len() == 1 => match first_ty() {
                ty @ (Type::Scalar(Scalar::F32 | Scalar::F16 | Scalar::I32)
                | Type::Vec(_, Scalar::F32 | Scalar::F16 | Scalar::I32)) => ty,
                other => {
                    return Err(WgslError::at(
                        span,
                        format!("sign() requires float or signed integer operand, got {other:?}"),
                    ));
                }
            },
            "abs" | "acos" | "acosh" | "asin" | "asinh" | "atan" | "atanh" | "ceil" | "cos"
            | "cosh" | "degrees" | "exp" | "exp2" | "floor" | "fract" | "inverseSqrt" | "log"
            | "log2" | "normalize" | "radians" | "round" | "saturate" | "sin" | "sinh"
            | "sqrt" | "tan" | "tanh" | "trunc" | "dpdx" | "dpdxCoarse" | "dpdxFine" | "dpdy"
            | "dpdyCoarse" | "dpdyFine" | "fwidth" | "fwidthCoarse" | "fwidthFine"
            | "countLeadingZeros" | "countOneBits" | "countTrailingZeros" | "firstLeadingBit"
            | "firstTrailingBit" | "reverseBits" | "quantizeToF16"
                if arg_tys.len() == 1 =>
            {
                first_ty()
            }
            "atan2" if arg_tys.len() == 2 => match (&arg_tys[0], &arg_tys[1]) {
                (Type::Vec(n, s), _) | (_, Type::Vec(n, s)) => {
                    let fs = if *s == Scalar::F16 { Scalar::F16 } else { Scalar::F32 };
                    Type::Vec(*n, fs)
                }
                (Type::Scalar(Scalar::F16), _) | (_, Type::Scalar(Scalar::F16)) => {
                    Type::Scalar(Scalar::F16)
                }
                _ => Type::Scalar(Scalar::F32),
            },
            "min" | "max" | "pow" | "step" if arg_tys.len() == 2 => vec_or_first(),
            "cross" | "ldexp" | "reflect" if arg_tys.len() == 2 => first_ty(),
            "clamp" | "fma" | "mix" | "smoothstep" if arg_tys.len() == 3 => vec_or_first(),
            "faceForward" | "refract" | "extractBits" if arg_tys.len() == 3 => first_ty(),
            "insertBits" if arg_tys.len() == 4 => first_ty(),
            "pack2x16float" | "pack2x16snorm" | "pack2x16unorm" | "pack4x8snorm"
            | "pack4x8unorm" | "arrayLength" | "textureNumLevels" | "textureNumLayers"
            | "textureNumSamples" | "atomicLoad" | "atomicAdd" | "atomicSub" | "atomicMax"
            | "atomicMin" | "atomicAnd" | "atomicOr" | "atomicXor" | "atomicExchange" => {
                Type::Scalar(Scalar::U32)
            }
            "unpack2x16float" | "unpack2x16snorm" | "unpack2x16unorm" => Type::Vec(2, Scalar::F32),
            "unpack4x8snorm" | "unpack4x8unorm" => Type::Vec(4, Scalar::F32),
            "textureDimensions" if matches!(arg_tys.len(), 1 | 2) => {
                match arg_tys.first() {
                    Some(Type::Texture3d(_)) => Type::Vec(3, Scalar::U32),
                    _ => Type::Vec(2, Scalar::U32),
                }
            }
            "textureSample" | "textureSampleBias" | "textureSampleCompare"
            | "textureSampleCompareLevel" | "textureSampleGrad" | "textureSampleLevel"
            | "textureSampleBaseClampToEdge" | "textureLoad" | "textureGather"
            | "textureGatherCompare" => Type::Vec(4, Scalar::F32),
            "textureStore" | "workgroupBarrier" | "storageBarrier" | "textureBarrier"
            | "atomicStore" => Type::Void,
            _ => return Ok(None),
        };
        Ok(Some(ty))
    }
}

fn scalar_of_ty(ty: &Type) -> Scalar {
    match ty {
        Type::Scalar(s) | Type::Vec(_, s) | Type::Mat(_, _, s) | Type::Atomic(s) => *s,
        _ => Scalar::F32,
    }
}

fn types_return_compatible(expected: &Type, got: &Type) -> bool {
    if expected == got {
        return true;
    }
    match (expected, got) {
        (Type::Scalar(Scalar::F32 | Scalar::F16), Type::Scalar(Scalar::F32 | Scalar::F16 | Scalar::I32)) => true,
        (Type::Scalar(Scalar::U32), Type::Scalar(Scalar::I32)) => true,
        (Type::Vec(n, Scalar::F32 | Scalar::F16), Type::Vec(m, Scalar::F32 | Scalar::F16)) if n == m => true,
        (Type::Array { elem: e1, len: l1, stride: s1 }, Type::Array { elem: e2, len: l2, stride: s2 })
            if e1 == e2 && l1 == l2 && (*s1 == 0 || *s2 == 0) => true,
        _ => false,
    }
}

pub(super) fn is_abstract_int_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(Literal::Int(_, None)) => true,
        Expr::Unary { op: UnOp::Neg | UnOp::BitNot, expr } => is_abstract_int_expr(expr),
        Expr::Binary {
            op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod
                | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr,
            left,
            right,
        } => is_abstract_int_expr(left) && is_abstract_int_expr(right),
        _ => false,
    }
}

pub(super) fn types_compatible_with_expr(expected: &Type, got: &Type, expr: &Expr) -> bool {
    if expected == got {
        return true;
    }
    if is_abstract_int_expr(expr)
        && matches!(expected, Type::Scalar(Scalar::I32 | Scalar::U32 | Scalar::F32 | Scalar::F16))
    {
        return true;
    }
    match (expected, got) {
        (Type::Scalar(Scalar::F32 | Scalar::F16), Type::Scalar(Scalar::F32 | Scalar::F16)) => true,
        (Type::Vec(n, Scalar::F32 | Scalar::F16), Type::Vec(m, Scalar::F32 | Scalar::F16)) if n == m => true,
        // `vec2(0)` with abstract int elements can widen to vec2<f32>/vec2<u32>/vec2<i32>
        (Type::Vec(n, Scalar::U32 | Scalar::F32 | Scalar::F16), Type::Vec(m, Scalar::I32))
            if n == m && matches!(expr, Expr::Call { callee, template_args, .. } if callee.starts_with("vec") && template_args.is_empty()) =>
        {
            true
        }
        (Type::Array { elem: e1, len: l1, stride: s1 }, Type::Array { elem: e2, len: l2, stride: s2 })
            if e1 == e2 && l1 == l2 && (*s1 == 0 || *s2 == 0) => true,
        _ => false,
    }
}