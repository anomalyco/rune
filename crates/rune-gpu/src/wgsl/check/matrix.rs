//! Top-level constant cycle detection / fixed-point typing and strict matrix binary validation.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::body::{Binding, BodyChecker, FnSig, is_abstract_int_expr, types_compatible_with_expr};
use super::{CheckCtx, Scalar, Type, checked_round_up};
use crate::wgsl::WgslError;
use crate::wgsl::ast::*;
use crate::wgsl::lexer::Span;

pub(super) fn collect_space_structs(ast: &Module, space: AddressSpace) -> HashSet<String> {
    let structs: HashMap<&str, &StructDecl> =
        ast.structs.iter().map(|s| (s.name.as_str(), s)).collect();
    let aliases: HashMap<&str, &TypeExpr> =
        ast.aliases.iter().map(|a| (a.name.as_str(), &a.ty)).collect();
    let mut visited_aliases: HashSet<&str> = HashSet::new();
    let mut visited_structs: HashSet<&str> = HashSet::new();
    let mut out = HashSet::new();
    let mut work: Vec<&TypeExpr> = Vec::new();
    for g in &ast.globals {
        if g.space == space
            && let Some(te) = &g.ty
        {
            work.push(te);
        }
    }
    while let Some(te) = work.pop() {
        match te {
            TypeExpr::Named(name) => {
                if let Some(&aliased) = aliases.get(name.as_str()) {
                    if visited_aliases.insert(name.as_str()) {
                        work.push(aliased);
                    }
                } else if let Some(&decl) = structs.get(name.as_str())
                    && visited_structs.insert(name.as_str())
                {
                    out.insert(name.clone());
                    for f in &decl.fields {
                        work.push(&f.ty);
                    }
                }
            }
            TypeExpr::Template { args, .. } => {
                for arg in args {
                    if let TemplateArg::Type(inner) = arg {
                        work.push(inner);
                    }
                }
            }
        }
    }
    out
}

pub(super) fn resolve_ptr_type(
    ctx: &CheckCtx,
    args: &[TemplateArg],
    span: Span,
    depth: usize,
) -> Result<(Type, usize), WgslError> {
    if !matches!(args.len(), 2 | 3) {
        return Err(WgslError::at(span, "ptr expects 2 or 3 template arguments"));
    }
    let space = match args.first() {
        Some(TemplateArg::Type(TypeExpr::Named(s))) => match s.as_str() {
            "function" => AddressSpace::Function,
            "private" => AddressSpace::Private,
            "workgroup" => AddressSpace::Workgroup,
            "uniform" => AddressSpace::Uniform,
            "storage" => AddressSpace::Storage,
            other => return Err(WgslError::at(span, format!("invalid ptr address space '{other}'"))),
        },
        _ => return Err(WgslError::at(span, "ptr requires an address space")),
    };
    let explicit = match args.get(2) {
        Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "read" => Some(AccessMode::Read),
        Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "read_write" => {
            Some(AccessMode::ReadWrite)
        }
        Some(_) => return Err(WgslError::at(span, "invalid ptr access mode")),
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
        _ => return Err(WgslError::at(span, "invalid ptr access mode for address space")),
    };
    let Some(TemplateArg::Type(t)) = args.get(1) else {
        return Err(WgslError::at(span, "ptr requires a pointee type"));
    };
    let (inner, inner_depth) =
        ctx.resolve_type_at_depth(t, span, space == AddressSpace::Uniform, depth + 1)?;
    if matches!(inner, Type::Ptr { .. }) {
        return Err(WgslError::at(span, "pointer-to-pointer types are not allowed"));
    }
    Ok((Type::Ptr { space, inner: Box::new(inner), access }, inner_depth + 1))
}

pub(super) fn check_member_ty(
    ctx: &CheckCtx,
    base_ty: &Type,
    field: &str,
    span: Span,
) -> Result<Type, WgslError> {
    let mut cur = base_ty;
    while let Type::Ptr { inner, .. } = cur {
        cur = inner;
    }
    match cur {
        Type::Struct(sn) => {
            let sl = ctx.structs.get(sn).ok_or_else(|| {
                WgslError::at(span, format!("unknown struct '{sn}'"))
            })?;
            sl.fields
                .iter()
                .find(|f| f.name == field)
                .map(|f| f.ty.clone())
                .ok_or_else(|| {
                    WgslError::at(span, format!("unknown field '{field}' on struct '{sn}'"))
                })
        }
        Type::Vec(vec_len, s) => {
            let n = field.len();
            let valid_xyzw = field.bytes().all(|c| matches!(c, b'x' | b'y' | b'z' | b'w'));
            let valid_rgba = field.bytes().all(|c| matches!(c, b'r' | b'g' | b'b' | b'a'));
            if n == 0 || n > 4 || (!valid_xyzw && !valid_rgba) {
                return Err(WgslError::at(span, format!("invalid vector swizzle '.{field}'")));
            }
            for c in field.bytes() {
                let idx = match c {
                    b'x' | b'r' => 0u8,
                    b'y' | b'g' => 1,
                    b'z' | b'b' => 2,
                    _ => 3,
                };
                if idx >= *vec_len {
                    return Err(WgslError::at(
                        span,
                        format!("swizzle '.{field}' component out of range for vec{vec_len}"),
                    ));
                }
            }
            Ok(if n == 1 { Type::Scalar(*s) } else { Type::Vec(n as u8, *s) })
        }
        other => Err(WgslError::at(
            span,
            format!("cannot access member '.{field}' on {other:?}"),
        )),
    }
}

pub(super) fn index_result_ty(bt: Type) -> Type {
    let inner = match bt {
        Type::Ptr { inner, .. } => *inner,
        other => other,
    };
    match inner {
        Type::Array { elem, .. } => *elem,
        Type::Vec(_, s) => Type::Scalar(s),
        Type::Mat(_, r, s) => Type::Vec(r, s),
        _ => Type::Scalar(Scalar::F32),
    }
}

pub(super) fn apply_uniform_array_stride(
    ctx: &CheckCtx,
    ty: Type,
) -> Result<Type, WgslError> {
    let mut dims = Vec::new();
    let mut cur = ty;
    while let Type::Array { elem, len, .. } = cur {
        dims.push(len);
        cur = *elem;
    }
    if dims.is_empty() {
        return Ok(cur);
    }
    let (mut cur_size, cur_align) = ctx.size_and_align_for(&cur, true)?;
    for len in dims.into_iter().rev() {
        let raw_stride = checked_round_up(cur_size, cur_align)?;
        let stride = checked_round_up(raw_stride, 16)?;
        cur_size = match len {
            Some(n) => stride
                .checked_mul(n)
                .ok_or_else(|| WgslError::msg("array byte size overflowed u32"))?,
            None => stride,
        };
        cur = Type::Array { elem: Box::new(cur), len, stride };
    }
    Ok(cur)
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

enum RefItem<'a> {
    Expr(&'a Expr),
    Type(&'a TypeExpr),
    Ident(&'a str),
}

fn push_template_args<'a>(args: &'a [TemplateArg], stack: &mut Vec<RefItem<'a>>) {
    for arg in args.iter().rev() {
        match arg {
            TemplateArg::Type(te) => stack.push(RefItem::Type(te)),
            TemplateArg::Expr(e) => stack.push(RefItem::Expr(e)),
        }
    }
}

fn drain_ref_items<'a>(stack: &mut Vec<RefItem<'a>>, out: &mut Vec<&'a str>) {
    while let Some(item) = stack.pop() {
        match item {
            RefItem::Ident(n) => out.push(n),
            RefItem::Type(te) => match te {
                TypeExpr::Named(n) => out.push(n.as_str()),
                TypeExpr::Template { args, .. } => push_template_args(args, stack),
            },
            RefItem::Expr(expr) => match expr {
                Expr::Ident(n) => out.push(n.as_str()),
                Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
                    stack.push(RefItem::Expr(expr));
                }
                Expr::Binary { left, right, .. } => {
                    stack.push(RefItem::Expr(right));
                    stack.push(RefItem::Expr(left));
                }
                Expr::Index { base, index } => {
                    stack.push(RefItem::Expr(index));
                    stack.push(RefItem::Expr(base));
                }
                Expr::Call { callee, template_args, args } => {
                    for a in args.iter().rev() {
                        stack.push(RefItem::Expr(a));
                    }
                    push_template_args(template_args, stack);
                    stack.push(RefItem::Ident(callee.as_str()));
                }
                Expr::Lit(_) => {}
            },
        }
    }
}

pub(super) fn collect_type_idents<'a>(te: &'a TypeExpr, out: &mut Vec<&'a str>) {
    let mut stack = vec![RefItem::Type(te)];
    drain_ref_items(&mut stack, out);
}

pub(super) fn collect_expr_idents<'a>(expr: &'a Expr, out: &mut Vec<&'a str>) {
    let mut stack = vec![RefItem::Expr(expr)];
    drain_ref_items(&mut stack, out);
}

pub(super) fn detect_const_cycles(consts: &[ConstDecl]) -> Result<(), WgslError> {
    let mut map: HashMap<&str, usize> = HashMap::with_capacity(consts.len());
    for (i, c) in consts.iter().enumerate() {
        if map.insert(c.name.as_str(), i).is_some() {
            return Err(WgslError::at(c.span, format!("duplicate const '{}'", c.name)));
        }
    }
    let mut state = vec![0u8; consts.len()];
    let mut stack: Vec<(usize, bool)> = Vec::new();
    let mut refs: Vec<&str> = Vec::new();
    for start in 0..consts.len() {
        if state[start] != 0 {
            continue;
        }
        stack.push((start, false));
        while let Some((idx, done)) = stack.pop() {
            if done {
                state[idx] = 2;
                continue;
            }
            if state[idx] != 0 {
                continue;
            }
            state[idx] = 1;
            stack.push((idx, true));
            refs.clear();
            if let Some(ty) = &consts[idx].ty {
                collect_type_idents(ty, &mut refs);
            }
            collect_expr_idents(&consts[idx].init, &mut refs);
            for &name in refs.iter().rev() {
                if let Some(&dep) = map.get(name) {
                    if state[dep] == 1 {
                        return Err(WgslError::at(
                            consts[idx].span,
                            format!("cyclic constant declaration involving '{}'", consts[idx].name),
                        ));
                    }
                    if state[dep] == 0 {
                        stack.push((dep, false));
                    }
                }
            }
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
