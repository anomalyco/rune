//! Top-level constant cycle detection / fixed-point typing and strict matrix binary validation.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::body::{Binding, BodyChecker, FnSig, is_abstract_int_expr, types_compatible_with_expr};
use super::{CheckCtx, Scalar, Type, checked_round_up};
use crate::wgsl::WgslError;
use crate::wgsl::ast::*;
use crate::wgsl::lexer::Span;

fn mark_resolved_structs(ty: &Type, structs: &HashMap<&str, &StructDecl>, aliases: &HashMap<String, Type>, out: &mut HashSet<String>) {
    match ty {
        Type::Struct(name) => {
            if out.insert(name.clone()) && let Some(decl) = structs.get(name.as_str()) {
                for f in &decl.fields {
                    mark_type_expr_structs(&f.ty, structs, aliases, out);
                }
            }
        }
        Type::Array { elem, .. } => mark_resolved_structs(elem, structs, aliases, out),
        _ => {}
    }
}

fn mark_type_expr_structs(te: &TypeExpr, structs: &HashMap<&str, &StructDecl>, aliases: &HashMap<String, Type>, out: &mut HashSet<String>) {
    match te {
        TypeExpr::Named(name) => {
            if let Some(aliased) = aliases.get(name) {
                mark_resolved_structs(aliased, structs, aliases, out);
            } else if out.insert(name.clone()) && let Some(decl) = structs.get(name.as_str()) {
                for f in &decl.fields {
                    mark_type_expr_structs(&f.ty, structs, aliases, out);
                }
            }
        }
        TypeExpr::Template { name, args } if name == "array" => {
            if let Some(TemplateArg::Type(elem)) = args.first() {
                mark_type_expr_structs(elem, structs, aliases, out);
            }
        }
        TypeExpr::Template { .. } => {}
    }
}

pub(super) fn collect_space_structs(
    ast: &Module,
    aliases: &HashMap<String, Type>,
    space: AddressSpace,
) -> HashSet<String> {
    let structs: HashMap<&str, &StructDecl> = ast.structs.iter().map(|s| (s.name.as_str(), s)).collect();
    let mut out = HashSet::new();
    for g in &ast.globals {
        if g.space == space && let Some(te) = &g.ty {
            mark_type_expr_structs(te, &structs, aliases, &mut out);
        }
    }
    out
}

pub(super) fn apply_uniform_array_stride(ty: Type) -> Result<Type, WgslError> {
    match ty {
        Type::Array { elem, len, stride } => Ok(Type::Array {
            elem: Box::new(apply_uniform_array_stride(*elem)?),
            len,
            stride: checked_round_up(stride, 16)?,
        }),
        other => Ok(other),
    }
}

pub(super) fn assign_to_bin(op: AssignOp) -> BinOp {
    match op {
        AssignOp::Add => BinOp::Add,
        AssignOp::Sub => BinOp::Sub,
        AssignOp::Mul => BinOp::Mul,
        AssignOp::Div => BinOp::Div,
        AssignOp::Mod => BinOp::Mod,
        AssignOp::BitAnd => BinOp::BitAnd,
        AssignOp::BitOr => BinOp::BitOr,
        AssignOp::BitXor => BinOp::BitXor,
        AssignOp::Shl => BinOp::Shl,
        AssignOp::Shr => BinOp::Shr,
        AssignOp::Assign => unreachable!(),
    }
}

fn collect_expr_idents<'a>(expr: &'a Expr, out: &mut Vec<&'a str>) {
    match expr {
        Expr::Ident(n) => out.push(n.as_str()),
        Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => collect_expr_idents(expr, out),
        Expr::Binary { left, right, .. } => {
            collect_expr_idents(left, out);
            collect_expr_idents(right, out);
        }
        Expr::Index { base, index } => {
            collect_expr_idents(base, out);
            collect_expr_idents(index, out);
        }
        Expr::Call { args, .. } => {
            for a in args {
                collect_expr_idents(a, out);
            }
        }
        Expr::Lit(_) => {}
    }
}

fn visit_const<'a>(
    decl: &'a ConstDecl,
    map: &HashMap<&'a str, &'a ConstDecl>,
    state: &mut HashMap<&'a str, u8>,
) -> Result<(), WgslError> {
    state.insert(decl.name.as_str(), 1);
    let mut refs = Vec::new();
    collect_expr_idents(&decl.init, &mut refs);
    for name in refs {
        if let Some(&dep) = map.get(name) {
            match state.get(name).copied().unwrap_or(0) {
                1 => {
                    return Err(WgslError::at(
                        decl.span,
                        format!("cyclic constant declaration involving '{}'", decl.name),
                    ));
                }
                0 => visit_const(dep, map, state)?,
                _ => {}
            }
        }
    }
    state.insert(decl.name.as_str(), 2);
    Ok(())
}

pub(super) fn detect_const_cycles(consts: &[ConstDecl]) -> Result<(), WgslError> {
    let map: HashMap<&str, &ConstDecl> = consts.iter().map(|c| (c.name.as_str(), c)).collect();
    let mut state: HashMap<&str, u8> = HashMap::with_capacity(consts.len());
    for c in consts {
        if state.get(c.name.as_str()).copied().unwrap_or(0) == 0 {
            visit_const(c, &map, &mut state)?;
        }
    }
    Ok(())
}

fn visit_fn_calls<'a>(
    decl: &'a FnDecl,
    by_name: &HashMap<&'a str, &'a FnDecl>,
    state: &mut HashMap<&'a str, u8>,
) -> Result<(), WgslError> {
    state.insert(decl.name.as_str(), 1);
    let mut calls = Vec::new();
    collect_fn_calls(&decl.body, &mut calls);
    for callee in calls {
        if let Some(&target) = by_name.get(callee) {
            if is_entry_point_fn(target) {
                return Err(WgslError::at(
                    decl.span,
                    format!("cannot call entry point '{callee}' from '{}'", decl.name),
                ));
            }
            match state.get(callee).copied().unwrap_or(0) {
                1 => {
                    return Err(WgslError::at(
                        decl.span,
                        format!("recursive function call involving '{}'", decl.name),
                    ));
                }
                0 => visit_fn_calls(target, by_name, state)?,
                _ => {}
            }
        }
    }
    state.insert(decl.name.as_str(), 2);
    Ok(())
}

pub(super) fn validate_call_graph(functions: &[FnDecl]) -> Result<(), WgslError> {
    let by_name: HashMap<&str, &FnDecl> = functions.iter().map(|f| (f.name.as_str(), f)).collect();
    let mut state: HashMap<&str, u8> = HashMap::with_capacity(functions.len());
    for f in functions {
        if state.get(f.name.as_str()).copied().unwrap_or(0) == 0 {
            visit_fn_calls(f, &by_name, &mut state)?;
        }
    }
    Ok(())
}

fn is_abstract_int_vec_expr(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Call { callee, template_args, args }
            if matches!(callee.as_str(), "vec2" | "vec3" | "vec4")
                && template_args.is_empty()
                && !args.is_empty()
                && args.iter().all(is_abstract_int_expr)
    )
}

pub(super) fn validate_mat_ctor_args(
    c: u8,
    r: u8,
    s: Scalar,
    args: &[Expr],
    arg_tys: &[Type],
    span: Span,
) -> Result<(), WgslError> {
    if args.is_empty() {
        return Ok(());
    }
    if args.len() == 1 {
        if matches!(arg_tys[0], Type::Mat(ac, ar, Scalar::F32 | Scalar::F16) if ac == c && ar == r) {
            return Ok(());
        }
        return Err(WgslError::at(
            span,
            format!(
                "mat{c}x{r} single-argument constructor requires mat{c}x{r}<f32|f16>, got {:?}",
                arg_tys[0]
            ),
        ));
    }
    let cols = usize::from(c);
    let total = cols * usize::from(r);
    if args.len() == cols {
        let col_ty = Type::Vec(r, s);
        for (idx, (arg, got)) in args.iter().zip(arg_tys).enumerate() {
            let explicit_int_vec =
                matches!(got, Type::Vec(_, Scalar::I32)) && !is_abstract_int_vec_expr(arg);
            if explicit_int_vec || !types_compatible_with_expr(&col_ty, got, arg) {
                return Err(WgslError::at(
                    span,
                    format!(
                        "mat{c}x{r} column {} mismatch: expected {col_ty:?}, got {got:?}",
                        idx + 1
                    ),
                ));
            }
        }
        return Ok(());
    }
    if args.len() == total {
        let scalar_ty = Type::Scalar(s);
        for (idx, (arg, got)) in args.iter().zip(arg_tys).enumerate() {
            if !types_compatible_with_expr(&scalar_ty, got, arg) {
                return Err(WgslError::at(
                    span,
                    format!(
                        "mat{c}x{r} component {} mismatch: expected {scalar_ty:?}, got {got:?}",
                        idx + 1
                    ),
                ));
            }
        }
        return Ok(());
    }
    Err(WgslError::at(
        span,
        format!(
            "mat{c}x{r} constructor expects 0, 1, {cols}, or {total} arguments, got {}",
            args.len()
        ),
    ))
}

pub(super) fn resolve_const_types<'a>(
    ast: &'a Module,
    ctx: &'a CheckCtx,
    fn_sigs: &'a HashMap<&'a str, FnSig>,
    globals: &'a HashMap<&'a str, Binding>,
) -> Result<HashMap<&'a str, Type>, WgslError> {
    detect_const_cycles(&ast.consts)?;
    let mut const_types: HashMap<&'a str, Type> = HashMap::new();
    for o in &ast.overrides {
        if o.ty.is_some() || o.init.is_none() {
            let ty = ctx.overrides.get(&o.name).map(|(t, _)| t.clone());
            const_types.insert(&o.name, ty.unwrap_or(Type::Scalar(Scalar::F32)));
        }
    }
    for c in &ast.consts {
        if let Some(t) = &c.ty {
            const_types.insert(&c.name, ctx.resolve_type(t, c.span)?);
        }
    }
    for _ in 0..=(ast.consts.len() + ast.overrides.len()) {
        let mut resolved = Vec::new();
        let probe = BodyChecker::new_probe(ctx, fn_sigs, globals, &const_types);
        for c in &ast.consts {
            if !const_types.contains_key(c.name.as_str())
                && let Ok(ty) = probe.check_expr(&c.init, c.span)
            {
                resolved.push((c.name.as_str(), ty));
            }
        }
        for o in &ast.overrides {
            if !const_types.contains_key(o.name.as_str())
                && let Some(init) = &o.init
                && let Ok(ty) = probe.check_expr(init, o.span)
            {
                resolved.push((o.name.as_str(), ty));
            }
        }
        if resolved.is_empty() {
            break;
        }
        for (k, v) in resolved {
            const_types.insert(k, v);
        }
    }
    for o in &ast.overrides {
        if !const_types.contains_key(o.name.as_str()) {
            let ty = ctx.overrides.get(&o.name).map(|(t, _)| t.clone());
            const_types.insert(&o.name, ty.unwrap_or(Type::Scalar(Scalar::F32)));
        }
    }
    let probe = BodyChecker::new_probe(ctx, fn_sigs, globals, &const_types);
    for c in &ast.consts {
        let init_ty = probe.check_expr(&c.init, c.span)?;
        if c.ty.is_some()
            && let Some(declared) = const_types.get(c.name.as_str())
            && !types_compatible_with_expr(declared, &init_ty, &c.init)
        {
            return Err(WgslError::at(
                c.span,
                format!(
                    "const '{}' initializer type mismatch: expected {declared:?}, got {init_ty:?}",
                    c.name
                ),
            ));
        }
    }
    Ok(const_types)
}

fn is_abstract_float_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(Literal::Float(_, None) | Literal::Int(_, None)) => true,
        Expr::Unary { expr, .. } => is_abstract_float_expr(expr),
        Expr::Binary { left, right, .. } => {
            is_abstract_float_expr(left) && is_abstract_float_expr(right)
        }
        _ => false,
    }
}

fn scalar_compat_for_mat(mat_s: Scalar, sc_s: Scalar, expr: &Expr) -> bool {
    mat_s == sc_s
        || (sc_s == Scalar::I32 && is_abstract_int_expr(expr))
        || (mat_s == Scalar::F16 && sc_s == Scalar::F32 && is_abstract_float_expr(expr))
}

pub(super) fn check_binary_type(
    op: BinOp,
    lt: &Type,
    rt: &Type,
    left: &Expr,
    right: &Expr,
    span: Span,
) -> Result<Type, WgslError> {
    if matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
        return Ok(match (lt, rt) {
            (Type::Vec(n, _), _) | (_, Type::Vec(n, _)) => Type::Vec(*n, Scalar::Bool),
            _ => Type::Scalar(Scalar::Bool),
        });
    }
    if matches!(op, BinOp::LogAnd | BinOp::LogOr) {
        return Ok(Type::Scalar(Scalar::Bool));
    }
    match (lt, rt) {
        (Type::Mat(k1, r, s1), Type::Mat(c, k2, s2)) => {
            if s1 != s2 {
                return Err(WgslError::at(
                    span,
                    format!("matrix scalar type mismatch: {s1:?} and {s2:?}"),
                ));
            }
            match op {
                BinOp::Mul if k1 == k2 => Ok(Type::Mat(*c, *r, *s1)),
                BinOp::Add | BinOp::Sub if k1 == c && r == k2 => Ok(Type::Mat(*c, *r, *s1)),
                _ => Err(WgslError::at(
                    span,
                    format!("matrix {op:?} dimension mismatch: mat{k1}x{r} and mat{c}x{k2}"),
                )),
            }
        }
        (Type::Mat(c, r, s1), Type::Vec(n, s2)) => {
            if op != BinOp::Mul || c != n {
                return Err(WgslError::at(
                    span,
                    format!("matrix-vector {op:?} mismatch: mat{c}x{r} and vec{n}"),
                ));
            }
            if s1 != s2 {
                return Err(WgslError::at(
                    span,
                    format!("matrix-vector scalar mismatch: mat{c}x{r}<{s1:?}> and vec{n}<{s2:?}>"),
                ));
            }
            Ok(Type::Vec(*r, *s1))
        }
        (Type::Vec(n, s1), Type::Mat(c, r, s2)) => {
            if op != BinOp::Mul || n != r {
                return Err(WgslError::at(
                    span,
                    format!("vector-matrix {op:?} mismatch: vec{n} and mat{c}x{r}"),
                ));
            }
            if s1 != s2 {
                return Err(WgslError::at(
                    span,
                    format!("vector-matrix scalar mismatch: vec{n}<{s1:?}> and mat{c}x{r}<{s2:?}>"),
                ));
            }
            Ok(Type::Vec(*c, *s2))
        }
        (Type::Mat(c, r, s1), Type::Scalar(s2)) => {
            if op != BinOp::Mul {
                return Err(WgslError::at(span, format!("unsupported matrix-scalar operator {op:?}")));
            }
            if !scalar_compat_for_mat(*s1, *s2, right) {
                return Err(WgslError::at(
                    span,
                    format!("matrix-scalar type mismatch: mat{c}x{r}<{s1:?}> and {s2:?}"),
                ));
            }
            Ok(Type::Mat(*c, *r, *s1))
        }
        (Type::Scalar(s1), Type::Mat(c, r, s2)) => {
            if op != BinOp::Mul {
                return Err(WgslError::at(span, format!("unsupported matrix-scalar operator {op:?}")));
            }
            if !scalar_compat_for_mat(*s2, *s1, left) {
                return Err(WgslError::at(
                    span,
                    format!("scalar-matrix type mismatch: {s1:?} and mat{c}x{r}<{s2:?}>"),
                ));
            }
            Ok(Type::Mat(*c, *r, *s2))
        }
        (Type::Scalar(Scalar::F32), Type::Scalar(Scalar::F16)) if is_abstract_float_expr(left) => {
            Ok(Type::Scalar(Scalar::F16))
        }
        (Type::Vec(..), _) => Ok(lt.clone()),
        (_, Type::Vec(..)) => Ok(rt.clone()),
        _ => Ok(lt.clone()),
    }
}
