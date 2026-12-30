//! Semantic validation for WGSL `enable subgroups;` built-in functions (W3C WGSL subgroup and quad
//! built-ins).

#![forbid(unsafe_code)]

use crate::WgslError;
use crate::ast::{BinOp, Expr, Literal, UnOp};
use crate::lexer::Span;

use super::{ConstValue, Scalar, Type};

const MAX_LANE_CONST_DEPTH: u32 = 32;

/// Returns `true` when `name` is one of the 25 WGSL `subgroups` built-in functions.
pub(crate) fn is_subgroup_builtin(name: &str) -> bool {
    matches!(
        name,
        "subgroupElect"
            | "subgroupAll"
            | "subgroupAny"
            | "subgroupBallot"
            | "subgroupAdd"
            | "subgroupExclusiveAdd"
            | "subgroupInclusiveAdd"
            | "subgroupMul"
            | "subgroupExclusiveMul"
            | "subgroupInclusiveMul"
            | "subgroupMin"
            | "subgroupMax"
            | "subgroupAnd"
            | "subgroupOr"
            | "subgroupXor"
            | "subgroupBroadcast"
            | "subgroupBroadcastFirst"
            | "subgroupShuffle"
            | "subgroupShuffleXor"
            | "subgroupShuffleUp"
            | "subgroupShuffleDown"
            | "quadBroadcast"
            | "quadSwapX"
            | "quadSwapY"
            | "quadSwapDiagonal"
    )
}

/// Returns `true` when `name` is a WGSL `subgroups` `@builtin(...)` input value.
#[inline]
pub(crate) fn is_subgroup_builtin_value(name: &str) -> bool {
    matches!(name, "subgroup_size" | "subgroup_invocation_id")
}

fn check_arity(callee: &str, got: usize, expected: usize, span: Span) -> Result<(), WgslError> {
    if got != expected {
        return Err(WgslError::at(
            span,
            format!("`{callee}` expects {expected} argument(s), got {got}"),
        ));
    }
    Ok(())
}

fn check_bool(callee: &str, ty: &Type, span: Span) -> Result<(), WgslError> {
    if *ty != Type::Scalar(Scalar::Bool) {
        return Err(WgslError::at(span, format!("`{callee}` expects a bool argument, got {ty:?}")));
    }
    Ok(())
}

fn check_numeric(
    callee: &str,
    ty: &Type,
    f16_enabled: bool,
    span: Span,
) -> Result<Type, WgslError> {
    let scalar = match ty {
        Type::Scalar(s) | Type::Vec(_, s) => *s,
        _ => {
            return Err(WgslError::at(
                span,
                format!("`{callee}` expects a numeric scalar or vector, got {ty:?}"),
            ));
        }
    };
    match scalar {
        Scalar::I32 | Scalar::U32 | Scalar::F32 => Ok(ty.clone()),
        Scalar::F16 if f16_enabled => Ok(ty.clone()),
        Scalar::F16 => Err(WgslError::at(
            span,
            format!("`{callee}` with f16 operands requires `enable f16;`"),
        )),
        Scalar::Bool => Err(WgslError::at(
            span,
            format!("`{callee}` expects a numeric scalar or vector, got {ty:?}"),
        )),
    }
}

fn check_integer(callee: &str, ty: &Type, span: Span) -> Result<Type, WgslError> {
    match ty {
        Type::Scalar(Scalar::I32 | Scalar::U32) | Type::Vec(_, Scalar::I32 | Scalar::U32) => {
            Ok(ty.clone())
        }
        _ => Err(WgslError::at(
            span,
            format!("`{callee}` expects an integer scalar or vector, got {ty:?}"),
        )),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IntKind {
    Abstract,
    I32,
    U32,
}

fn eval_const_int(
    expr: &Expr,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    depth: u32,
) -> Option<(i64, IntKind)> {
    if depth > MAX_LANE_CONST_DEPTH {
        return None;
    }
    match expr {
        Expr::Lit(Literal::Int(v, Some('u'))) => Some((*v, IntKind::U32)),
        Expr::Lit(Literal::Int(v, Some('i'))) => Some((*v, IntKind::I32)),
        Expr::Lit(Literal::Int(v, None)) => Some((*v, IntKind::Abstract)),
        Expr::Ident(name) => match consts(name)? {
            ConstValue::U32(v) => Some((i64::from(v), IntKind::U32)),
            ConstValue::I32(v) => Some((i64::from(v), IntKind::I32)),
            ConstValue::AbstractInt(v) => Some((v, IntKind::Abstract)),
            _ => None,
        },
        Expr::Unary { op: UnOp::Neg, expr } => {
            let (v, kind) = eval_const_int(expr, consts, depth + 1)?;
            (kind != IntKind::U32).then_some((v.checked_neg()?, kind))
        }
        Expr::Call { callee, template_args, args }
            if template_args.is_empty() && args.len() == 1 =>
        {
            let (v, _) = eval_const_int(&args[0], consts, depth + 1)?;
            match callee.as_str() {
                "u32" => Some((i64::from(v as u32), IntKind::U32)),
                "i32" => Some((i64::from(v as i32), IntKind::I32)),
                _ => None,
            }
        }
        Expr::Binary { op, left, right } => {
            let (lv, lk) = eval_const_int(left, consts, depth + 1)?;
            let (rv, rk) = eval_const_int(right, consts, depth + 1)?;
            let kind = match (lk, rk) {
                (IntKind::Abstract, k) | (k, IntKind::Abstract) => k,
                (a, b) if a == b => a,
                _ => return None,
            };
            let val = match op {
                BinOp::Add => lv.checked_add(rv)?,
                BinOp::Sub => lv.checked_sub(rv)?,
                BinOp::Mul => lv.checked_mul(rv)?,
                BinOp::Div if rv != 0 => lv.checked_div(rv)?,
                BinOp::Mod if rv != 0 => lv.checked_rem(rv)?,
                BinOp::BitAnd => lv & rv,
                BinOp::BitOr => lv | rv,
                BinOp::BitXor => lv ^ rv,
                BinOp::Shl if (0..32).contains(&rv) => lv.checked_shl(rv as u32)?,
                BinOp::Shr if (0..32).contains(&rv) => lv.checked_shr(rv as u32)?,
                _ => return None,
            };
            Some((val, kind))
        }
        _ => None,
    }
}

fn check_u32_lane(
    callee: &str,
    expr: &Expr,
    ty: &Type,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<(), WgslError> {
    if *ty == Type::Scalar(Scalar::U32) {
        return Ok(());
    }
    if let Some((v, IntKind::Abstract)) = eval_const_int(expr, consts, 0)
        && u32::try_from(v).is_ok()
    {
        return Ok(());
    }
    Err(WgslError::at(
        span,
        format!("`{callee}` second argument must be u32, got {ty:?}"),
    ))
}

fn check_const_lane(
    callee: &str,
    expr: &Expr,
    allow_i32: bool,
    upper_exclusive: Option<u32>,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<(), WgslError> {
    let Some((raw, kind)) = eval_const_int(expr, consts, 0) else {
        return Err(WgslError::at(
            span,
            format!("`{callee}` lane index must be a constant integer expression"),
        ));
    };
    if kind == IntKind::I32 && !allow_i32 {
        return Err(WgslError::at(
            span,
            format!("`{callee}` lane index must be a u32 constant expression"),
        ));
    }
    let Ok(idx) = u32::try_from(raw) else {
        return Err(WgslError::at(
            span,
            format!("`{callee}` lane index must be a non-negative u32 constant, got {raw}"),
        ));
    };
    if let Some(limit) = upper_exclusive
        && idx >= limit
    {
        return Err(WgslError::at(
            span,
            format!("`{callee}` lane index must be in 0..{limit}, got {idx}"),
        ));
    }
    Ok(())
}

/// Validates and returns the result type of a WGSL `subgroups` built-in function call, or
/// `Ok(None)` when `callee` is not a subgroup built-in.
pub(super) fn resolve_subgroup_builtin(
    callee: &str,
    args: &[Expr],
    arg_tys: &[Type],
    subgroups_enabled: bool,
    f16_enabled: bool,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<Option<Type>, WgslError> {
    if !is_subgroup_builtin(callee) {
        return Ok(None);
    }
    if !subgroups_enabled {
        return Err(WgslError::at(span, format!("`{callee}` requires `enable subgroups;`")));
    }
    let ty = match callee {
        "subgroupElect" => {
            check_arity(callee, arg_tys.len(), 0, span)?;
            Type::Scalar(Scalar::Bool)
        }
        "subgroupAll" | "subgroupAny" => {
            check_arity(callee, arg_tys.len(), 1, span)?;
            check_bool(callee, &arg_tys[0], span)?;
            Type::Scalar(Scalar::Bool)
        }
        "subgroupBallot" => {
            check_arity(callee, arg_tys.len(), 1, span)?;
            check_bool(callee, &arg_tys[0], span)?;
            Type::Vec(4, Scalar::U32)
        }
        "subgroupAdd"
        | "subgroupExclusiveAdd"
        | "subgroupInclusiveAdd"
        | "subgroupMul"
        | "subgroupExclusiveMul"
        | "subgroupInclusiveMul"
        | "subgroupMin"
        | "subgroupMax"
        | "subgroupBroadcastFirst"
        | "quadSwapX"
        | "quadSwapY"
        | "quadSwapDiagonal" => {
            check_arity(callee, arg_tys.len(), 1, span)?;
            check_numeric(callee, &arg_tys[0], f16_enabled, span)?
        }
        "subgroupAnd" | "subgroupOr" | "subgroupXor" => {
            check_arity(callee, arg_tys.len(), 1, span)?;
            check_integer(callee, &arg_tys[0], span)?
        }
        "subgroupBroadcast" => {
            check_arity(callee, arg_tys.len(), 2, span)?;
            let out = check_numeric(callee, &arg_tys[0], f16_enabled, span)?;
            check_const_lane(callee, &args[1], false, None, consts, span)?;
            out
        }
        "quadBroadcast" => {
            check_arity(callee, arg_tys.len(), 2, span)?;
            let out = check_numeric(callee, &arg_tys[0], f16_enabled, span)?;
            check_const_lane(callee, &args[1], true, Some(4), consts, span)?;
            out
        }
        "subgroupShuffle" | "subgroupShuffleXor" | "subgroupShuffleUp" | "subgroupShuffleDown" => {
            check_arity(callee, arg_tys.len(), 2, span)?;
            let out = check_numeric(callee, &arg_tys[0], f16_enabled, span)?;
            check_u32_lane(callee, &args[1], &arg_tys[1], consts, span)?;
            out
        }
        _ => return Ok(None),
    };
    Ok(Some(ty))
}
