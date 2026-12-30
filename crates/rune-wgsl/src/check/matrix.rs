//! Top-level constant cycle detection / fixed-point typing and strict matrix binary validation.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};

use super::body::{Binding, BodyChecker, FnSig};
use super::ops::{
    is_abstract_float_expr_in, is_abstract_int_expr_in, is_abstract_int_vec_expr_in,
    types_compatible_with_expr_in,
};
use super::{CheckCtx, ConstValue, Scalar, StructLayout, Type, checked_round_up};
use crate::WgslError;
use crate::ast::*;
use crate::lexer::Span;

pub(super) fn contains_runtime_sized_array(
    structs: &BTreeMap<String, StructLayout>,
    ty: &Type,
) -> bool {
    let mut cur = ty;
    loop {
        match cur {
            Type::Array { len: None, .. } => return true,
            Type::Array { elem, .. } => cur = elem,
            Type::Struct(name) => match structs.get(name).and_then(|s| s.fields.last()) {
                Some(last) => cur = &last.ty,
                None => return false,
            },
            _ => return false,
        }
    }
}

pub(super) fn resolve_field_align_size(
    base_size: u32,
    base_align: u32,
    explicit_align: Option<u32>,
    explicit_size: Option<u32>,
    is_runtime_array: bool,
    span: Span,
) -> Result<(u32, u32), WgslError> {
    let align = match explicit_align {
        Some(a) if a == 0 || !a.is_power_of_two() => {
            return Err(WgslError::at(span, format!("@align({a}) must be a positive power of two")));
        }
        Some(a) if a < base_align => {
            return Err(WgslError::at(
                span,
                format!("@align({a}) is smaller than required alignment {base_align}"),
            ));
        }
        Some(a) => a,
        None => base_align,
    };
    let size = match explicit_size {
        Some(_) if is_runtime_array => {
            return Err(WgslError::at(span, "@size cannot be applied to a runtime-sized array"));
        }
        Some(s) if s < base_size => {
            return Err(WgslError::at(
                span,
                format!("@size({s}) is smaller than required size {base_size}"),
            ));
        }
        Some(s) => s,
        None => base_size,
    };
    Ok((size, align))
}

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
            if let Some(elem) = match sn.as_str() {
                "__atomic_compare_exchange_result<u32>" => Some(Scalar::U32),
                "__atomic_compare_exchange_result<i32>" => Some(Scalar::I32),
                _ => None,
            } {
                return match field {
                    "old_value" => Ok(Type::Scalar(elem)),
                    "exchanged" => Ok(Type::Scalar(Scalar::Bool)),
                    _ => Err(WgslError::at(span, format!("unknown field '{field}' on struct '{sn}'"))),
                };
            }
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
        Type::Array { elem, .. } | Type::BindingArray { elem, .. } => *elem,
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

enum CallItem<'a> {
    Stmt(&'a Stmt),
    Expr(&'a Expr),
}

fn collect_calls_in_stmts<'a>(stmts: &'a [Stmt], out: &mut Vec<&'a str>) {
    let mut stack: Vec<CallItem<'a>> = stmts.iter().rev().map(CallItem::Stmt).collect();
    while let Some(item) = stack.pop() {
        match item {
            CallItem::Stmt(stmt) => match stmt {
                Stmt::Block(body) => stack.extend(body.iter().rev().map(CallItem::Stmt)),
                Stmt::Let { init, .. }
                | Stmt::Const { init, .. }
                | Stmt::PhonyAssign { rhs: init, .. }
                | Stmt::Expr(init)
                | Stmt::IncrDecr { lhs: init, .. } => stack.push(CallItem::Expr(init)),
                Stmt::Var { init, .. } | Stmt::Return { value: init, .. } => {
                    if let Some(e) = init { stack.push(CallItem::Expr(e)); }
                }
                Stmt::Assign { lhs, rhs, .. } => {
                    stack.push(CallItem::Expr(rhs));
                    stack.push(CallItem::Expr(lhs));
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    if let Some(eb) = else_body {
                        stack.extend(eb.iter().rev().map(CallItem::Stmt));
                    }
                    stack.extend(then_body.iter().rev().map(CallItem::Stmt));
                    stack.push(CallItem::Expr(cond));
                }
                Stmt::For { init, cond, update, body, .. } => {
                    stack.extend(body.iter().rev().map(CallItem::Stmt));
                    if let Some(u) = update { stack.push(CallItem::Stmt(u)); }
                    if let Some(c) = cond { stack.push(CallItem::Expr(c)); }
                    if let Some(i) = init { stack.push(CallItem::Stmt(i)); }
                }
                Stmt::While { cond, body, .. } => {
                    stack.extend(body.iter().rev().map(CallItem::Stmt));
                    stack.push(CallItem::Expr(cond));
                }
                Stmt::Loop { body, continuing, .. } => {
                    if let Some(cont) = continuing {
                        stack.extend(cont.iter().rev().map(CallItem::Stmt));
                    }
                    stack.extend(body.iter().rev().map(CallItem::Stmt));
                }
                Stmt::Switch { selector, cases, .. } => {
                    for case in cases.iter().rev() {
                        stack.extend(case.body.iter().rev().map(CallItem::Stmt));
                        stack.extend(case.selectors.iter().rev().map(CallItem::Expr));
                    }
                    stack.push(CallItem::Expr(selector));
                }
                Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
            },
            CallItem::Expr(expr) => match expr {
                Expr::Lit(_) | Expr::Ident(_) => {}
                Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
                    stack.push(CallItem::Expr(expr));
                }
                Expr::Binary { left, right, .. } => {
                    stack.push(CallItem::Expr(right));
                    stack.push(CallItem::Expr(left));
                }
                Expr::Index { base, index } => {
                    stack.push(CallItem::Expr(index));
                    stack.push(CallItem::Expr(base));
                }
                Expr::Call { callee, args, .. } => {
                    out.push(callee.as_str());
                    stack.extend(args.iter().rev().map(CallItem::Expr));
                }
            },
        }
    }
}

pub(super) fn validate_call_graph(functions: &[FnDecl]) -> Result<(), WgslError> {
    let by_name: HashMap<&str, usize> =
        functions.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
    let mut state = vec![0u8; functions.len()];
    let mut calls_arena: Vec<&str> = Vec::new();
    let mut stack: Vec<(usize, usize, usize)> = Vec::new();
    for start in functions {
        let start_idx = by_name[start.name.as_str()];
        if state[start_idx] != 0 {
            continue;
        }
        state[start_idx] = 1;
        calls_arena.clear();
        collect_calls_in_stmts(&start.body, &mut calls_arena);
        stack.push((start_idx, 0, 0));
        while !stack.is_empty() {
            let top = stack.len() - 1;
            let (caller_idx, arena_start, next_idx) = stack[top];
            if next_idx >= calls_arena.len() {
                state[caller_idx] = 2;
                calls_arena.truncate(arena_start);
                stack.pop();
                continue;
            }
            let callee = calls_arena[next_idx];
            stack[top].2 = next_idx + 1;
            let Some(&target_idx) = by_name.get(callee) else {
                continue;
            };
            let caller_decl = &functions[caller_idx];
            let caller = caller_decl.name.as_str();
            if is_entry_point_fn(&functions[target_idx]) {
                return Err(WgslError::at(
                    caller_decl.span,
                    format!("cannot call entry point '{callee}' from '{caller}'"),
                ));
            }
            match state[target_idx] {
                1 => {
                    return Err(WgslError::at(
                        caller_decl.span,
                        format!("recursive function call involving '{caller}'"),
                    ));
                }
                0 => {
                    state[target_idx] = 1;
                    let child_start = calls_arena.len();
                    collect_calls_in_stmts(&functions[target_idx].body, &mut calls_arena);
                    stack.push((target_idx, child_start, child_start));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

pub(super) fn validate_mat_ctor_args(
    c: u8,
    r: u8,
    s: Scalar,
    args: &[Expr],
    arg_tys: &[Type],
    consts: &dyn Fn(&str) -> Option<ConstValue>,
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
                matches!(got, Type::Vec(_, Scalar::I32)) && !is_abstract_int_vec_expr_in(consts, arg);
            if explicit_int_vec || !types_compatible_with_expr_in(&col_ty, got, arg, consts) {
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
            if !types_compatible_with_expr_in(&scalar_ty, got, arg, consts) {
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
) -> Result<HashMap<&'a str, Type>, WgslError> {
    detect_const_cycles(&ast.consts)?;
    let empty_fns: HashMap<&str, FnSig> = HashMap::new();
    let empty_globals: HashMap<&str, (usize, Binding)> = HashMap::new();
    let const_lookup = |n: &str| ctx.consts.get(n).copied();
    let mut const_only: HashMap<&'a str, Type> = HashMap::new();
    for c in &ast.consts {
        if let Some(t) = &c.ty {
            const_only.insert(&c.name, ctx.resolve_type(t, c.span)?);
        }
    }
    // `ast.consts` is already in topological order from `order::resolve_module_declarations`.
    for c in &ast.consts {
        let init_ty = {
            let mut probe = BodyChecker::new_probe(ctx, &empty_fns, &empty_globals, &const_only);
            probe.check_expr(&c.init, c.span)?
        };
        if let Some(declared) = const_only.get(c.name.as_str()) {
            if !types_compatible_with_expr_in(declared, &init_ty, &c.init, &const_lookup) {
                return Err(WgslError::at(
                    c.span,
                    format!(
                        "const '{}' initializer type mismatch: expected {declared:?}, got {init_ty:?}",
                        c.name
                    ),
                ));
            }
        } else {
            const_only.insert(&c.name, init_ty);
        }
    }
    let mut all_types = const_only;
    for o in &ast.overrides {
        let declared = match &o.ty {
            Some(t) => Some(ctx.resolve_type(t, o.span)?),
            None => None,
        };
        let init_ty = match &o.init {
            Some(init) => {
                let mut probe = BodyChecker::new_probe(ctx, &empty_fns, &empty_globals, &all_types);
                Some(probe.check_expr(init, o.span)?)
            }
            None => None,
        };
        let final_ty = match (declared, init_ty, &o.init) {
            (Some(d), Some(it), Some(init)) => {
                if !types_compatible_with_expr_in(&d, &it, init, &const_lookup) {
                    return Err(WgslError::at(
                        o.span,
                        format!(
                            "override '{}' initializer type mismatch: expected {d:?}, got {it:?}",
                            o.name
                        ),
                    ));
                }
                d
            }
            (Some(d), _, _) => d,
            (None, Some(it), _) => it,
            (None, None, _) => Type::Scalar(Scalar::F32),
        };
        all_types.insert(&o.name, final_ty);
    }
    // WGSL §7.3: private global initializers must be const-expressions or override-expressions.
    let mut probe = BodyChecker::new_probe(ctx, &empty_fns, &empty_globals, &all_types);
    for g in &ast.globals {
        if g.space == AddressSpace::Private
            && let Some(init) = &g.init
        {
            let init_ty = probe.check_expr(init, g.span)?;
            if let Some(t) = &g.ty {
                let declared = ctx.resolve_type(t, g.span)?;
                if !types_compatible_with_expr_in(&declared, &init_ty, init, &const_lookup) {
                    return Err(WgslError::at(
                        g.span,
                        format!(
                            "private global '{}' initializer type mismatch: expected {declared:?}, got {init_ty:?}",
                            g.name
                        ),
                    ));
                }
            }
        }
    }
    Ok(all_types)
}

fn scalar_compat_for_mat(
    mat_s: Scalar,
    sc_s: Scalar,
    expr: &Expr,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
) -> bool {
    mat_s == sc_s
        || (sc_s == Scalar::I32 && is_abstract_int_expr_in(consts, expr))
        || (mat_s == Scalar::F16 && sc_s == Scalar::F32 && is_abstract_float_expr_in(consts, expr))
}

pub(super) fn check_matrix_binary(
    op: BinOp,
    lt: &Type,
    rt: &Type,
    left: &Expr,
    right: &Expr,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Option<Result<Type, WgslError>> {
    match (lt, rt) {
        (Type::Mat(k1, r, s1), Type::Mat(c, k2, s2)) => Some(if s1 != s2 {
            Err(WgslError::at(span, format!("matrix scalar type mismatch: {s1:?} and {s2:?}")))
        } else {
            match op {
                BinOp::Mul if k1 == k2 => Ok(Type::Mat(*c, *r, *s1)),
                BinOp::Add | BinOp::Sub if k1 == c && r == k2 => Ok(Type::Mat(*c, *r, *s1)),
                _ => Err(WgslError::at(
                    span,
                    format!("matrix {op:?} dimension mismatch: mat{k1}x{r} and mat{c}x{k2}"),
                )),
            }
        }),
        (Type::Mat(c, r, s1), Type::Vec(n, s2)) => Some(if op != BinOp::Mul || c != n {
            Err(WgslError::at(span, format!("matrix-vector {op:?} mismatch: mat{c}x{r} and vec{n}")))
        } else if s1 != s2 {
            Err(WgslError::at(
                span,
                format!("matrix-vector scalar mismatch: mat{c}x{r}<{s1:?}> and vec{n}<{s2:?}>"),
            ))
        } else {
            Ok(Type::Vec(*r, *s1))
        }),
        (Type::Vec(n, s1), Type::Mat(c, r, s2)) => Some(if op != BinOp::Mul || n != r {
            Err(WgslError::at(span, format!("vector-matrix {op:?} mismatch: vec{n} and mat{c}x{r}")))
        } else if s1 != s2 {
            Err(WgslError::at(
                span,
                format!("vector-matrix scalar mismatch: vec{n}<{s1:?}> and mat{c}x{r}<{s2:?}>"),
            ))
        } else {
            Ok(Type::Vec(*c, *s2))
        }),
        (Type::Mat(c, r, s1), Type::Scalar(s2)) => Some(if op != BinOp::Mul {
            Err(WgslError::at(span, format!("unsupported matrix-scalar operator {op:?}")))
        } else if !scalar_compat_for_mat(*s1, *s2, right, consts) {
            Err(WgslError::at(
                span,
                format!("matrix-scalar type mismatch: mat{c}x{r}<{s1:?}> and {s2:?}"),
            ))
        } else {
            Ok(Type::Mat(*c, *r, *s1))
        }),
        (Type::Scalar(s1), Type::Mat(c, r, s2)) => Some(if op != BinOp::Mul {
            Err(WgslError::at(span, format!("unsupported matrix-scalar operator {op:?}")))
        } else if !scalar_compat_for_mat(*s2, *s1, left, consts) {
            Err(WgslError::at(
                span,
                format!("scalar-matrix type mismatch: {s1:?} and mat{c}x{r}<{s2:?}>"),
            ))
        } else {
            Ok(Type::Mat(*c, *r, *s2))
        }),
        _ => None,
    }
}
