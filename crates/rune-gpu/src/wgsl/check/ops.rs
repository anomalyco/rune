//! Operator typing, constructor/builtin validation, layout helpers, and return-flow analysis.

#![forbid(unsafe_code)]

use super::matrix::{check_matrix_binary, contains_runtime_sized_array, validate_mat_ctor_args};
use super::{CheckCtx, ConstValue, Scalar, StructLayout, Type, parse_mat_alias, parse_mat_dims};
use crate::wgsl::WgslError;
use crate::wgsl::ast::{AccessMode, AddressSpace, BinOp, Expr, Literal, Stmt, TemplateArg, TypeExpr, UnOp};
use crate::wgsl::lexer::Span;

fn scalar_of_ty(ty: &Type) -> Scalar {
    match ty {
        Type::Scalar(s) | Type::Vec(_, s) | Type::Mat(_, _, s) | Type::Atomic(s) => *s,
        _ => Scalar::F32,
    }
}

pub(super) fn stmt_span(stmt: &Stmt) -> Span {
    match stmt {
        Stmt::Let { span, .. } | Stmt::Const { span, .. } | Stmt::Var { span, .. }
        | Stmt::Assign { span, .. } | Stmt::PhonyAssign { span, .. } | Stmt::IncrDecr { span, .. }
        | Stmt::Return { span, .. } | Stmt::If { span, .. } | Stmt::For { span, .. }
        | Stmt::While { span, .. } | Stmt::Loop { span, .. } | Stmt::Switch { span, .. }
        | Stmt::Break(span) | Stmt::Continue(span) | Stmt::Discard(span) => *span,
        Stmt::Block(_) | Stmt::Expr(_) => Span::default(),
    }
}

pub(super) fn is_abstract_int_expr_in(
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    expr: &Expr,
) -> bool {
    match expr {
        Expr::Lit(Literal::Int(_, None)) => true,
        Expr::Ident(name) => matches!(consts(name), Some(ConstValue::AbstractInt(_))),
        Expr::Unary { op: UnOp::Neg | UnOp::BitNot, expr } => is_abstract_int_expr_in(consts, expr),
        Expr::Binary {
            op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod
                | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr,
            left,
            right,
        } => is_abstract_int_expr_in(consts, left) && is_abstract_int_expr_in(consts, right),
        _ => false,
    }
}

pub(super) fn is_abstract_float_expr_in(
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    expr: &Expr,
) -> bool {
    match expr {
        Expr::Lit(Literal::Float(_, None) | Literal::Int(_, None)) => true,
        Expr::Ident(name) => {
            matches!(consts(name), Some(ConstValue::AbstractFloat(_) | ConstValue::AbstractInt(_)))
        }
        Expr::Unary { op: UnOp::Neg, expr } => is_abstract_float_expr_in(consts, expr),
        Expr::Unary { op: UnOp::BitNot, expr } => is_abstract_int_expr_in(consts, expr),
        Expr::Binary { op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod, left, right } => {
            is_abstract_float_expr_in(consts, left) && is_abstract_float_expr_in(consts, right)
        }
        Expr::Binary { op: BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr, left, right } => {
            is_abstract_int_expr_in(consts, left) && is_abstract_int_expr_in(consts, right)
        }
        _ => false,
    }
}

pub(super) fn vec_abstractness(
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    abs_vecs: &dyn Fn(&str) -> (bool, bool),
    expr: &Expr,
) -> (bool, bool) {
    match expr {
        Expr::Ident(name) => abs_vecs(name),
        Expr::Call { callee, template_args, args }
            if matches!(callee.as_str(), "vec2" | "vec3" | "vec4")
                && template_args.is_empty() && !args.is_empty() =>
        {
            args.iter().fold((true, true), |(ai, af), a| {
                let sai = is_abstract_int_expr_in(consts, a);
                let (vai, vaf) = vec_abstractness(consts, abs_vecs, a);
                (ai && (sai || vai), af && (sai || is_abstract_float_expr_in(consts, a) || vaf))
            })
        }
        _ => (false, false),
    }
}

pub(super) fn is_abstract_int_vec_expr_in(consts: &dyn Fn(&str) -> Option<ConstValue>, expr: &Expr) -> bool {
    vec_abstractness(consts, &|_| (false, false), expr).0
}

pub(super) fn operand_abstractness_with_vecs(
    ty: &Type, expr: &Expr, consts: &dyn Fn(&str) -> Option<ConstValue>, abs_vecs: &dyn Fn(&str) -> (bool, bool),
) -> (bool, bool) {
    match ty {
        Type::Scalar(_) => {
            let ai = is_abstract_int_expr_in(consts, expr);
            (ai, ai || is_abstract_float_expr_in(consts, expr))
        }
        Type::Vec(_, _) => vec_abstractness(consts, abs_vecs, expr),
        _ => (false, false),
    }
}

fn operand_abstractness(ty: &Type, expr: &Expr, consts: &dyn Fn(&str) -> Option<ConstValue>) -> (bool, bool) {
    operand_abstractness_with_vecs(ty, expr, consts, &|_| (false, false))
}

fn resolve_scalar_pair(
    ls: Scalar, l_ai: bool, l_af: bool,
    rs: Scalar, r_ai: bool, r_af: bool,
    allow_bool: bool,
) -> Option<Scalar> {
    if ls == Scalar::Bool || rs == Scalar::Bool {
        return (allow_bool && ls == rs).then_some(Scalar::Bool);
    }
    if ls == rs { return Some(ls); }
    if l_ai { return Some(rs); }
    if r_ai { return Some(ls); }
    if l_af && matches!(rs, Scalar::F32 | Scalar::F16) { return Some(rs); }
    if r_af && matches!(ls, Scalar::F32 | Scalar::F16) { return Some(ls); }
    None
}

fn eval_abstract_i64(expr: &Expr, consts: &dyn Fn(&str) -> Option<ConstValue>) -> Option<i64> {
    match expr {
        Expr::Lit(Literal::Int(v, None)) => Some(*v),
        Expr::Ident(name) => match consts(name)? { ConstValue::AbstractInt(v) => Some(v), _ => None },
        Expr::Unary { op: UnOp::Neg, expr } => eval_abstract_i64(expr, consts)?.checked_neg(),
        Expr::Unary { op: UnOp::BitNot, expr } => Some(!eval_abstract_i64(expr, consts)?),
        Expr::Binary { op, left, right } => {
            let (a, b) = (eval_abstract_i64(left, consts)?, eval_abstract_i64(right, consts)?);
            match op {
                BinOp::Add => a.checked_add(b),
                BinOp::Sub => a.checked_sub(b),
                BinOp::Mul => a.checked_mul(b),
                BinOp::Div => a.checked_div(b),
                BinOp::Mod => a.checked_rem(b),
                BinOp::BitAnd => Some(a & b),
                BinOp::BitOr => Some(a | b),
                BinOp::BitXor => Some(a ^ b),
                BinOp::Shl => u32::try_from(b).ok().and_then(|s| a.checked_shl(s)),
                BinOp::Shr => u32::try_from(b).ok().and_then(|s| a.checked_shr(s)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn has_negative_abstract_int(expr: &Expr, consts: &dyn Fn(&str) -> Option<ConstValue>) -> bool {
    if let Some(v) = eval_abstract_i64(expr, consts) {
        return v < 0;
    }
    matches!(
        expr,
        Expr::Call { callee, template_args, args }
            if matches!(callee.as_str(), "vec2" | "vec3" | "vec4") && template_args.is_empty()
                && args.iter().any(|a| has_negative_abstract_int(a, consts))
    )
}

fn types_eq_ignoring_zero_stride(a: &Type, b: &Type) -> bool {
    a == b || matches!(
        (a, b),
        (Type::Array { elem: e1, len: l1, stride: s1 }, Type::Array { elem: e2, len: l2, stride: s2 })
            if l1 == l2 && (*s1 == 0 || *s2 == 0) && types_eq_ignoring_zero_stride(e1, e2)
    )
}

pub(super) fn types_return_compatible(expected: &Type, got: &Type) -> bool {
    if expected == got { return true; }
    match (expected, got) {
        (Type::Scalar(Scalar::F32 | Scalar::F16), Type::Scalar(Scalar::F32 | Scalar::F16 | Scalar::I32)) => true,
        (Type::Scalar(Scalar::U32), Type::Scalar(Scalar::I32)) => true,
        (Type::Vec(n, Scalar::F32 | Scalar::F16), Type::Vec(m, Scalar::F32 | Scalar::F16)) if n == m => true,
        (Type::Array { .. }, Type::Array { .. }) => types_eq_ignoring_zero_stride(expected, got),
        _ => false,
    }
}

pub(super) fn types_compatible_with_expr_in(
    expected: &Type,
    got: &Type,
    expr: &Expr,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
) -> bool {
    if expected == got { return true; }
    if is_abstract_int_expr_in(consts, expr)
        && matches!(expected, Type::Scalar(Scalar::I32 | Scalar::U32 | Scalar::F32 | Scalar::F16))
    {
        return true;
    }
    match (expected, got) {
        (Type::Scalar(Scalar::F32 | Scalar::F16), Type::Scalar(Scalar::F32 | Scalar::F16)) => true,
        (Type::Vec(n, Scalar::F32 | Scalar::F16), Type::Vec(m, Scalar::F32 | Scalar::F16)) if n == m => true,
        (Type::Vec(n, Scalar::U32 | Scalar::F32 | Scalar::F16), Type::Vec(m, Scalar::I32))
            if n == m && is_abstract_int_vec_expr_in(consts, expr) => true,
        (Type::Array { .. }, Type::Array { .. }) => types_eq_ignoring_zero_stride(expected, got),
        _ => false,
    }
}

pub(super) fn check_unary_type(
    op: UnOp,
    inner: &Type,
    expr: &Expr,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<Type, WgslError> {
    match op {
        UnOp::Neg => match inner {
            Type::Scalar(Scalar::I32 | Scalar::F32 | Scalar::F16)
            | Type::Vec(_, Scalar::I32 | Scalar::F32 | Scalar::F16)
            | Type::Mat(_, _, Scalar::F32 | Scalar::F16) => Ok(inner.clone()),
            _ if is_abstract_int_expr_in(consts, expr) => Ok(inner.clone()),
            other => Err(WgslError::at(span, format!("unary '-' requires signed numeric scalar, vector, or float matrix, got {other:?}"))),
        },
        UnOp::Not => match inner {
            Type::Scalar(Scalar::Bool) | Type::Vec(_, Scalar::Bool) => Ok(inner.clone()),
            other => Err(WgslError::at(span, format!("unary '!' requires bool scalar or vector, got {other:?}"))),
        },
        UnOp::BitNot => match inner {
            Type::Scalar(Scalar::I32 | Scalar::U32) | Type::Vec(_, Scalar::I32 | Scalar::U32) => Ok(inner.clone()),
            other => Err(WgslError::at(span, format!("unary '~' requires integer scalar or vector, got {other:?}"))),
        },
        UnOp::AddrOf | UnOp::Deref => unreachable!("handled in BodyChecker"),
    }
}

pub(super) fn check_binary_type(
    op: BinOp,
    lt: &Type,
    rt: &Type,
    left: &Expr,
    right: &Expr,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<Type, WgslError> {
    if let Some(res) = check_matrix_binary(op, lt, rt, left, right, consts, span) {
        return res;
    }
    let (l_ai, l_af) = operand_abstractness(lt, left, consts);
    let (r_ai, r_af) = operand_abstractness(rt, right, consts);
    let mismatch = || WgslError::at(span, format!("incompatible operand types for {op:?}: {lt:?} and {rt:?}"));
    match op {
        BinOp::LogAnd | BinOp::LogOr => {
            if *lt == Type::Scalar(Scalar::Bool) && *rt == Type::Scalar(Scalar::Bool) {
                Ok(Type::Scalar(Scalar::Bool))
            } else {
                Err(mismatch())
            }
        }
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let allow_bool = matches!(op, BinOp::Eq | BinOp::Ne);
            match (lt, rt) {
                (Type::Scalar(ls), Type::Scalar(rs)) => {
                    resolve_scalar_pair(*ls, l_ai, l_af, *rs, r_ai, r_af, allow_bool)
                        .map(|_| Type::Scalar(Scalar::Bool)).ok_or_else(mismatch)
                }
                (Type::Vec(n, ls), Type::Vec(m, rs)) if n == m => {
                    resolve_scalar_pair(*ls, l_ai, l_af, *rs, r_ai, r_af, allow_bool)
                        .map(|_| Type::Vec(*n, Scalar::Bool)).ok_or_else(mismatch)
                }
                _ => Err(mismatch()),
            }
        }
        BinOp::Shl | BinOp::Shr => {
            let (ls, rs) = match (lt, rt) {
                (Type::Scalar(ls), Type::Scalar(rs)) => (*ls, *rs),
                (Type::Vec(n, ls), Type::Vec(m, rs)) if n == m => (*ls, *rs),
                _ => return Err(mismatch()),
            };
            if !matches!(ls, Scalar::I32 | Scalar::U32) { return Err(mismatch()); }
            if rs == Scalar::U32 { return Ok(lt.clone()); }
            if r_ai {
                if has_negative_abstract_int(right, consts) {
                    return Err(WgslError::at(span, "shift count cannot be negative"));
                }
                return Ok(lt.clone());
            }
            Err(WgslError::at(span, format!("shift count must be u32 or non-negative abstract integer, got {rt:?}")))
        }
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
            let allow_bool = matches!(op, BinOp::BitAnd | BinOp::BitOr);
            let (width, ls, rs) = match (lt, rt) {
                (Type::Scalar(ls), Type::Scalar(rs)) => (None, *ls, *rs),
                (Type::Vec(n, ls), Type::Vec(m, rs)) if n == m => (Some(*n), *ls, *rs),
                _ => return Err(mismatch()),
            };
            let s = resolve_scalar_pair(ls, l_ai, l_af, rs, r_ai, r_af, allow_bool).ok_or_else(mismatch)?;
            if !matches!(s, Scalar::I32 | Scalar::U32) && !(allow_bool && s == Scalar::Bool) {
                return Err(mismatch());
            }
            Ok(width.map_or(Type::Scalar(s), |n| Type::Vec(n, s)))
        }
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
            let (width, ls, rs) = match (lt, rt) {
                (Type::Scalar(ls), Type::Scalar(rs)) => (None, *ls, *rs),
                (Type::Vec(n, ls), Type::Vec(m, rs)) if n == m => (Some(*n), *ls, *rs),
                (Type::Vec(n, ls), Type::Scalar(rs)) => (Some(*n), *ls, *rs),
                (Type::Scalar(ls), Type::Vec(n, rs)) => (Some(*n), *ls, *rs),
                _ => return Err(mismatch()),
            };
            let s = resolve_scalar_pair(ls, l_ai, l_af, rs, r_ai, r_af, false).ok_or_else(mismatch)?;
            Ok(width.map_or(Type::Scalar(s), |n| Type::Vec(n, s)))
        }
    }
}

pub(super) fn validate_struct_ctor_args(
    name: &str,
    sl: &StructLayout,
    args: &[Expr],
    arg_tys: &[Type],
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<(), WgslError> {
    if args.is_empty() { return Ok(()); }
    if args.len() != sl.fields.len() {
        return Err(WgslError::at(span, format!("struct '{name}' expects {} fields, got {}", sl.fields.len(), args.len())));
    }
    for (field, (arg, got)) in sl.fields.iter().zip(args.iter().zip(arg_tys)) {
        if !types_compatible_with_expr_in(&field.ty, got, arg, consts) {
            return Err(WgslError::at(span, format!("struct '{name}' field '{}' type mismatch: expected {:?}, got {got:?}", field.name, field.ty)));
        }
    }
    Ok(())
}

pub(super) fn validate_vec_ctor_args(
    n: u8,
    hint: Scalar,
    has_explicit_type: bool,
    args: &[Expr],
    arg_tys: &[Type],
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<Scalar, WgslError> {
    if args.is_empty() { return Ok(hint); }
    if args.len() == 1 {
        return match &arg_tys[0] {
            Type::Scalar(as_) => {
                if has_explicit_type && !types_compatible_with_expr_in(&Type::Scalar(hint), &Type::Scalar(*as_), &args[0], consts) {
                    return Err(WgslError::at(span, format!("vec{n}<{hint:?}> splat argument mismatch: got {as_:?}")));
                }
                Ok(if has_explicit_type { hint } else { *as_ })
            }
            Type::Vec(m, vs) if *m == n => Ok(if has_explicit_type { hint } else { *vs }),
            Type::Vec(m, _) => Err(WgslError::at(span, format!("vec{n} constructor cannot convert from vec{m}"))),
            other => Err(WgslError::at(span, format!("vec{n} constructor expects scalar or vector argument, got {other:?}"))),
        };
    }
    let mut total = 0usize;
    for got in arg_tys {
        match got {
            Type::Scalar(_) => total += 1,
            Type::Vec(k, _) => total += usize::from(*k),
            other => return Err(WgslError::at(span, format!("vec{n} constructor expects scalar or vector arguments, got {other:?}"))),
        }
    }
    if total != usize::from(n) {
        return Err(WgslError::at(span, format!("vec{n} constructor expects {n} components, got {total}")));
    }
    if has_explicit_type {
        for (idx, (arg, got)) in args.iter().zip(arg_tys).enumerate() {
            let expected = match got {
                Type::Scalar(_) => Type::Scalar(hint),
                Type::Vec(k, _) => Type::Vec(*k, hint),
                _ => unreachable!(),
            };
            if !types_compatible_with_expr_in(&expected, got, arg, consts) {
                return Err(WgslError::at(span, format!("vec{n}<{hint:?}> argument {} mismatch: expected {expected:?}, got {got:?}", idx + 1)));
            }
        }
        return Ok(hint);
    }
    let mut cur: Option<(Scalar, bool, bool)> = None;
    for (idx, (arg, got)) in args.iter().zip(arg_tys).enumerate() {
        let s = match got { Type::Scalar(s) | Type::Vec(_, s) => *s, _ => unreachable!() };
        let (ai, af) = operand_abstractness(got, arg, consts);
        cur = match cur {
            None => Some((s, ai, af)),
            Some((cs, cai, caf)) => {
                let Some(next) = resolve_scalar_pair(cs, cai, caf, s, ai, af, true) else {
                    return Err(WgslError::at(span, format!("vec{n} argument {} scalar mismatch: {cs:?} and {s:?}", idx + 1)));
                };
                Some((next, cai && ai, caf && af))
            }
        };
    }
    Ok(cur.map_or(hint, |(s, _, _)| s))
}

pub(super) fn validate_array_ctor_args(
    elem: &Type,
    tpl_len: Option<u32>,
    args: &[Expr],
    arg_tys: &[Type],
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<u32, WgslError> {
    if args.is_empty() {
        return tpl_len.ok_or_else(|| WgslError::at(span, "zero-value array constructor requires an explicit length"));
    }
    if let Some(n) = tpl_len && args.len() != n as usize {
        return Err(WgslError::at(span, format!("array constructor expects {n} elements, got {}", args.len())));
    }
    for (idx, (arg, got)) in args.iter().zip(arg_tys).enumerate() {
        if !types_compatible_with_expr_in(elem, got, arg, consts) {
            return Err(WgslError::at(span, format!("array constructor element {} type mismatch: expected {elem:?}, got {got:?}", idx + 1)));
        }
    }
    Ok(args.len() as u32)
}

pub(super) fn infer_array_ctor_elem(
    args: &[Expr],
    arg_tys: &[Type],
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<Type, WgslError> {
    let Some((first_expr, first_ty)) = args.first().zip(arg_tys.first()) else {
        return Err(WgslError::at(span, "array() requires at least one element"));
    };
    let (mut elem, mut elem_expr) = (first_ty.clone(), first_expr);
    for (arg, got) in args.iter().zip(arg_tys).skip(1) {
        if types_compatible_with_expr_in(&elem, got, arg, consts) { continue; }
        if types_compatible_with_expr_in(got, &elem, elem_expr, consts) {
            elem = got.clone();
            elem_expr = arg;
            continue;
        }
        return Err(WgslError::at(span, format!("array() element type mismatch: expected {elem:?}, got {got:?}")));
    }
    for (idx, (arg, got)) in args.iter().zip(arg_tys).enumerate() {
        if !types_compatible_with_expr_in(&elem, got, arg, consts) {
            return Err(WgslError::at(span, format!("array() element {} type mismatch: expected {elem:?}, got {got:?}", idx + 1)));
        }
    }
    Ok(elem)
}

pub(super) fn validate_array_length_call(arg_tys: &[Type], span: Span) -> Result<(), WgslError> {
    if arg_tys.len() != 1 {
        return Err(WgslError::at(span, format!("arrayLength() expects 1 argument, got {}", arg_tys.len())));
    }
    match &arg_tys[0] {
        Type::Ptr { space: AddressSpace::Storage, inner, .. }
            if matches!(inner.as_ref(), Type::Array { len: None, .. }) => Ok(()),
        other => Err(WgslError::at(span, format!("arrayLength() requires a pointer to a storage runtime-sized array, got {other:?}"))),
    }
}

pub(super) fn resolve_std_builtin_return(
    callee: &str,
    args: &[Expr],
    arg_tys: &[Type],
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<Option<Type>, WgslError> {
    let first_ty = || arg_tys.first().cloned().unwrap_or(Type::Scalar(Scalar::F32));
    let vec_or_first = || arg_tys.iter().find(|t| matches!(t, Type::Vec(..))).cloned().unwrap_or_else(first_ty);
    let ty = match callee {
        "select" if arg_tys.len() == 3 => first_ty(),
        "any" | "all" if arg_tys.len() == 1 => Type::Scalar(Scalar::Bool),
        "dot" if args.len() == 2 && arg_tys.len() == 2 => match (&arg_tys[0], &arg_tys[1]) {
            (Type::Vec(n0, s0), Type::Vec(n1, s1)) if n0 == n1 => {
                let (l_ai, l_af) = operand_abstractness(&arg_tys[0], &args[0], consts);
                let (r_ai, r_af) = operand_abstractness(&arg_tys[1], &args[1], consts);
                let Some(s) = resolve_scalar_pair(*s0, l_ai, l_af, *s1, r_ai, r_af, false) else {
                    return Err(WgslError::at(
                        span,
                        format!("dot() requires matching numeric vector types, got {:?} and {:?}", arg_tys[0], arg_tys[1]),
                    ));
                };
                if s == Scalar::U32
                    && ((l_ai && has_negative_abstract_int(&args[0], consts))
                        || (r_ai && has_negative_abstract_int(&args[1], consts)))
                {
                    return Err(WgslError::at(span, "dot() cannot convert negative abstract integer to u32"));
                }
                Type::Scalar(s)
            }
            (a, b) => {
                return Err(WgslError::at(
                    span,
                    format!("dot() requires matching numeric vectors, got {a:?} and {b:?}"),
                ));
            }
        },
        "distance" if arg_tys.len() == 2 => Type::Scalar(Scalar::F32),
        "length" if arg_tys.len() == 1 => Type::Scalar(Scalar::F32),
        "determinant" if arg_tys.len() == 1 => match first_ty() {
            Type::Mat(c, r, s) if c == r => Type::Scalar(s),
            other => return Err(WgslError::at(span, format!("determinant() requires a square matrix, got {other:?}"))),
        },
        "transpose" if arg_tys.len() == 1 => match first_ty() {
            Type::Mat(c, r, s) => Type::Mat(r, c, s),
            other => return Err(WgslError::at(span, format!("transpose() requires a matrix, got {other:?}"))),
        },
        "sign" if arg_tys.len() == 1 => match first_ty() {
            ty @ (Type::Scalar(Scalar::F32 | Scalar::F16 | Scalar::I32)
            | Type::Vec(_, Scalar::F32 | Scalar::F16 | Scalar::I32)) => ty,
            other => return Err(WgslError::at(span, format!("sign() requires float or signed integer operand, got {other:?}"))),
        },
        "abs" | "acos" | "acosh" | "asin" | "asinh" | "atanh" | "ceil" | "cos" | "cosh"
        | "degrees" | "exp" | "exp2" | "floor" | "fract" | "inverseSqrt" | "log" | "log2"
        | "normalize" | "radians" | "round" | "saturate" | "sin" | "sqrt" | "tan" | "tanh"
        | "trunc" | "countLeadingZeros" | "countOneBits" | "countTrailingZeros"
        | "firstLeadingBit" | "firstTrailingBit" | "reverseBits" | "quantizeToF16"
            if arg_tys.len() == 1 => first_ty(),
        "atan2" if arg_tys.len() == 2 => match (&arg_tys[0], &arg_tys[1]) {
            (Type::Vec(n, s), _) | (_, Type::Vec(n, s)) => Type::Vec(*n, if *s == Scalar::F16 { Scalar::F16 } else { Scalar::F32 }),
            (Type::Scalar(Scalar::F16), _) | (_, Type::Scalar(Scalar::F16)) => Type::Scalar(Scalar::F16),
            _ => Type::Scalar(Scalar::F32),
        },
        "min" | "max" | "pow" | "step" if arg_tys.len() == 2 => vec_or_first(),
        "ldexp" | "reflect" if arg_tys.len() == 2 => first_ty(),
        "clamp" | "fma" | "mix" | "smoothstep" if arg_tys.len() == 3 => vec_or_first(),
        "faceForward" | "refract" | "extractBits" if arg_tys.len() == 3 => first_ty(),
        "insertBits" if arg_tys.len() == 4 => first_ty(),
        "arrayLength" => {
            validate_array_length_call(arg_tys, span)?;
            Type::Scalar(Scalar::U32)
        }
        "pack2x16float" | "pack2x16snorm" | "pack2x16unorm" | "pack4x8snorm" | "pack4x8unorm"
        | "textureNumLevels" | "textureNumLayers" | "textureNumSamples" | "atomicLoad"
        | "atomicAdd" | "atomicSub" | "atomicMax" | "atomicMin" | "atomicAnd" | "atomicOr"
        | "atomicXor" | "atomicExchange" => Type::Scalar(Scalar::U32),
        "atomicCompareExchangeWeak" => {
            if args.len() != 3 || arg_tys.len() != 3 {
                return Err(WgslError::at(
                    span,
                    format!("atomicCompareExchangeWeak() expects 3 arguments, got {}", arg_tys.len()),
                ));
            }
            let bad_ptr = || {
                WgslError::at(
                    span,
                    format!(
                        "atomicCompareExchangeWeak() requires a writable pointer to atomic<i32> or atomic<u32>, got {:?}",
                        arg_tys[0]
                    ),
                )
            };
            let Type::Ptr {
                space: AddressSpace::Workgroup | AddressSpace::Storage,
                inner,
                access: AccessMode::ReadWrite,
            } = &arg_tys[0]
            else {
                return Err(bad_ptr());
            };
            let Type::Atomic(scalar @ (Scalar::I32 | Scalar::U32)) = inner.as_ref() else {
                return Err(bad_ptr());
            };
            let expected = Type::Scalar(*scalar);
            for (label, (expr, got)) in
                [("compare", (&args[1], &arg_tys[1])), ("value", (&args[2], &arg_tys[2]))]
            {
                if !types_compatible_with_expr_in(&expected, got, expr, consts) {
                    return Err(WgslError::at(
                        span,
                        format!(
                            "atomicCompareExchangeWeak() {label} argument type mismatch: expected {expected:?}, got {got:?}"
                        ),
                    ));
                }
                if is_abstract_int_expr_in(consts, expr)
                    && eval_abstract_i64(expr, consts).is_none_or(|v| match *scalar {
                        Scalar::I32 => i32::try_from(v).is_err(),
                        Scalar::U32 => u32::try_from(v).is_err(),
                        _ => true,
                    })
                {
                    return Err(WgslError::at(
                        span,
                        format!(
                            "atomicCompareExchangeWeak() {label} argument out of {scalar:?} range"
                        ),
                    ));
                }
            }
            Type::Struct(
                if *scalar == Scalar::I32 {
                    "__atomic_compare_exchange_result<i32>"
                } else {
                    "__atomic_compare_exchange_result<u32>"
                }
                .to_owned(),
            )
        }
        "unpack2x16float" | "unpack2x16snorm" | "unpack2x16unorm" => Type::Vec(2, Scalar::F32),
        "unpack4x8snorm" | "unpack4x8unorm" => Type::Vec(4, Scalar::F32),
        "textureDimensions" if matches!(arg_tys.len(), 1 | 2) => match arg_tys.first() {
            Some(Type::Texture3d(_)) => Type::Vec(3, Scalar::U32),
            _ => Type::Vec(2, Scalar::U32),
        },
        "textureStore" | "workgroupBarrier" | "storageBarrier" | "textureBarrier" | "atomicStore" => Type::Void,
        _ => return Ok(None),
    };
    Ok(Some(ty))
}

pub(super) fn resolve_type_ctor(
    ctx: &CheckCtx,
    callee: &str,
    template_args: &[TemplateArg],
    args: &[Expr],
    arg_tys: &[Type],
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<Option<Type>, WgslError> {
    if let Some(s) = match callee {
        "bool" => Some(Scalar::Bool),
        "i32" => Some(Scalar::I32),
        "u32" => Some(Scalar::U32),
        "f16" => Some(Scalar::F16),
        "f32" => Some(Scalar::F32),
        _ => None,
    } {
        if args.len() > 1 {
            return Err(WgslError::at(
                span,
                format!("scalar constructor '{callee}' expects 0 or 1 arguments, got {}", args.len()),
            ));
        }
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
        match ty {
            Type::Mat(c, r, s) => validate_mat_ctor_args(c, r, s, args, arg_tys, consts, span)?,
            Type::Vec(n, s) => { let _ = validate_vec_ctor_args(n, s, true, args, arg_tys, consts, span)?; }
            _ => {}
        }
        return Ok(Some(ty));
    }
    if matches!(callee, "vec2" | "vec3" | "vec4") {
        let n = callee.as_bytes()[3] - b'0';
        let (has_explicit, hint) = match template_args.first() {
            Some(TemplateArg::Type(t)) => match ctx.resolve_type(t, span)? {
                Type::Scalar(s) => (true, s),
                other => return Err(WgslError::at(span, format!("vector element type must be scalar, got {other:?}"))),
            },
            _ => (false, arg_tys.first().map_or(Scalar::F32, scalar_of_ty)),
        };
        let s = validate_vec_ctor_args(n, hint, has_explicit, args, arg_tys, consts, span)?;
        return Ok(Some(Type::Vec(n, s)));
    }
    if let Some((c, r)) = parse_mat_dims(callee) {
        let s = match template_args.first() {
            Some(TemplateArg::Type(t)) => match ctx.resolve_type(t, span)? {
                Type::Scalar(s) => s,
                other => return Err(WgslError::at(span, format!("matrix element type must be floating-point, got {other:?}"))),
            },
            _ => match arg_tys.first().map(scalar_of_ty) {
                Some(Scalar::F16) => Scalar::F16,
                Some(Scalar::F32) | None => Scalar::F32,
                Some(_) if args.first().is_some_and(|a| is_abstract_int_expr_in(consts, a)) => Scalar::F32,
                Some(other) => return Err(WgslError::at(span, format!("matrix element type must be floating-point, got {other:?}"))),
            },
        };
        if !matches!(s, Scalar::F32 | Scalar::F16) {
            return Err(WgslError::at(span, format!("matrix element type must be floating-point, got {s:?}")));
        }
        validate_mat_ctor_args(c, r, s, args, arg_tys, consts, span)?;
        return Ok(Some(Type::Mat(c, r, s)));
    }
    if let Some(ty) = ctx.aliases.get(callee) {
        match ty {
            Type::Scalar(_) if args.len() > 1 => {
                return Err(WgslError::at(
                    span,
                    format!("scalar constructor '{callee}' expects 0 or 1 arguments, got {}", args.len()),
                ));
            }
            Type::Mat(c, r, s) => validate_mat_ctor_args(*c, *r, *s, args, arg_tys, consts, span)?,
            Type::Vec(n, s) => { let _ = validate_vec_ctor_args(*n, *s, true, args, arg_tys, consts, span)?; }
            Type::Struct(sn) => {
                if let Some(sl) = ctx.structs.get(sn) {
                    validate_struct_ctor_args(callee, sl, args, arg_tys, consts, span)?;
                }
            }
            Type::Array { elem, len, .. } => {
                let _ = validate_array_ctor_args(elem, *len, args, arg_tys, consts, span)?;
            }
            _ => {}
        }
        return Ok(Some(ty.clone()));
    }
    if callee == "array" {
        if !template_args.is_empty() {
            let Type::Array { elem, len: tpl_len, .. } = ctx.resolve_type(
                &TypeExpr::Template { name: callee.to_owned(), args: template_args.to_vec() },
                span,
            )? else { unreachable!() };
            let len = validate_array_ctor_args(&elem, tpl_len, args, arg_tys, consts, span)?;
            return Ok(Some(Type::Array { elem, len: Some(len), stride: 0 }));
        }
        let elem = infer_array_ctor_elem(args, arg_tys, consts, span)?;
        if contains_runtime_sized_array(&ctx.structs, &elem) {
            return Err(WgslError::at(span, "array element type cannot contain a runtime-sized array"));
        }
        return Ok(Some(Type::Array { elem: Box::new(elem), len: Some(arg_tys.len() as u32), stride: 0 }));
    }
    if callee == "bitcast" {
        let target = match template_args.first() {
            Some(TemplateArg::Type(t)) => ctx.resolve_type(t, span)?,
            _ => Type::Scalar(Scalar::F32),
        };
        return Ok(Some(target));
    }
    Ok(None)
}

#[derive(Clone, Copy)]
struct Flow {
    may_fall: bool,
    may_break: bool,
}

fn flow_of_block(stmts: &[Stmt]) -> Flow {
    let mut may_break = false;
    for s in stmts {
        let f = flow_of_stmt(s);
        may_break |= f.may_break;
        if !f.may_fall { return Flow { may_fall: false, may_break }; }
    }
    Flow { may_fall: true, may_break }
}

fn flow_of_stmt(stmt: &Stmt) -> Flow {
    match stmt {
        Stmt::Return { .. } | Stmt::Continue(_) => Flow { may_fall: false, may_break: false },
        Stmt::Break(_) => Flow { may_fall: false, may_break: true },
        Stmt::Block(inner) => flow_of_block(inner),
        Stmt::If { then_body, else_body, .. } => {
            let tf = flow_of_block(then_body);
            match else_body {
                Some(eb) => {
                    let ef = flow_of_block(eb);
                    Flow { may_fall: tf.may_fall || ef.may_fall, may_break: tf.may_break || ef.may_break }
                }
                None => Flow { may_fall: true, may_break: tf.may_break },
            }
        }
        Stmt::Switch { cases, .. } => {
            let mut may_fall = !cases.iter().any(|c| c.is_default);
            for c in cases {
                let f = flow_of_block(&c.body);
                may_fall |= f.may_fall || f.may_break;
            }
            Flow { may_fall, may_break: false }
        }
        Stmt::Loop { body, continuing, .. } => {
            let bf = flow_of_block(body);
            let cf_break = continuing.as_deref().is_some_and(|c| flow_of_block(c).may_break);
            Flow { may_fall: bf.may_break || cf_break, may_break: false }
        }
        Stmt::For { .. } | Stmt::While { .. } | Stmt::Discard(_) | Stmt::Let { .. }
        | Stmt::Const { .. } | Stmt::Var { .. } | Stmt::Assign { .. } | Stmt::PhonyAssign { .. }
        | Stmt::IncrDecr { .. } | Stmt::Expr(_) => Flow { may_fall: true, may_break: false },
    }
}

pub(super) fn block_always_returns(stmts: &[Stmt]) -> bool {
    !flow_of_block(stmts).may_fall
}
