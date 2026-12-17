//! WGSL compile-time constant expression evaluator and validator.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{CheckCtx, ConstValue, Scalar, StructLayout, Type, parse_mat_alias, parse_mat_dims};
use crate::wgsl::WgslError;
use crate::wgsl::ast::*;
use crate::wgsl::lexer::Span;

pub(super) const MAX_CHECK_DEPTH: u32 = 256;

impl CheckCtx {
    pub(super) fn infer_const_type(&self, expr: &Expr) -> Type {
        match expr {
            Expr::Lit(Literal::Bool(_)) => Type::Scalar(Scalar::Bool),
            Expr::Lit(Literal::Int(_, Some('u'))) => Type::Scalar(Scalar::U32),
            Expr::Lit(Literal::Int(_, _)) => Type::Scalar(Scalar::I32),
            Expr::Lit(Literal::Float(_, Some('h'))) => Type::Scalar(Scalar::F16),
            Expr::Lit(Literal::Float(_, _)) => Type::Scalar(Scalar::F32),
            Expr::Call { callee, template_args, .. } => {
                let te = if template_args.is_empty() {
                    TypeExpr::Named(callee.clone())
                } else {
                    TypeExpr::Template { name: callee.clone(), args: template_args.clone() }
                };
                self.resolve_type(&te, Span::default()).unwrap_or(Type::Scalar(Scalar::F32))
            }
            _ => Type::Scalar(Scalar::F32),
        }
    }

    pub(super) fn eval_const(
        &self,
        expr: &Expr,
        hint: Option<&TypeExpr>,
    ) -> Result<ConstValue, WgslError> {
        eval_const_in(&self.consts, expr, hint, Span::default(), 0)
    }
}

pub(super) fn eval_const_in(
    consts: &BTreeMap<String, ConstValue>,
    expr: &Expr,
    hint: Option<&TypeExpr>,
    span: Span,
    depth: u32,
) -> Result<ConstValue, WgslError> {
    if depth > MAX_CHECK_DEPTH {
        return Err(WgslError::at(span, "expression exceeds maximum validation depth"));
    }
    let val = match expr {
        Expr::Lit(Literal::Bool(b)) => ConstValue::Bool(*b),
        Expr::Lit(Literal::Int(v, Some('u'))) => ConstValue::U32(*v as u32),
        Expr::Lit(Literal::Int(v, Some('i'))) => ConstValue::I32(*v as i32),
        Expr::Lit(Literal::Int(v, _)) => ConstValue::AbstractInt(*v),
        Expr::Lit(Literal::Float(v, Some('f' | 'h'))) => ConstValue::F32(*v as f32),
        Expr::Lit(Literal::Float(v, _)) => ConstValue::AbstractFloat(*v),
        Expr::Ident(name) => *consts.get(name).ok_or_else(|| {
            WgslError::at(span, format!("non-constant identifier '{name}' in const expression"))
        })?,
        Expr::Unary { op, expr } => {
            eval_unary_const(*op, eval_const_in(consts, expr, None, span, depth + 1)?, span)?
        }
        Expr::Binary { op, left, right } => {
            let l = eval_const_in(consts, left, None, span, depth + 1)?;
            let r = eval_const_in(consts, right, None, span, depth + 1)?;
            eval_bin_const(*op, l, r, span)?
        }
        Expr::Call { callee, args, .. } if is_scalar_ctor(callee) && args.is_empty() => {
            eval_scalar_zero(callee)
        }
        Expr::Call { callee, args, .. } if is_scalar_ctor(callee) && args.len() == 1 => {
            eval_scalar_cast(callee, eval_const_in(consts, &args[0], None, span, depth + 1)?, span)?
        }
        Expr::Call { callee, .. } => {
            return Err(WgslError::at(span, format!("non-scalar const call '{callee}'")));
        }
        _ => return Err(WgslError::at(span, "non-scalar const initializer")),
    };
    apply_hint(val, hint, span)
}

pub(super) struct ConstEnv<'a> {
    pub(super) consts: &'a BTreeMap<String, ConstValue>,
    pub(super) composite_consts: &'a HashSet<String>,
    pub(super) overrides: Option<&'a HashSet<&'a str>>,
    pub(super) structs: &'a BTreeMap<String, StructLayout>,
    pub(super) aliases: &'a HashMap<String, Type>,
    pub(super) span: Span,
}

impl ConstEnv<'_> {
    pub(super) fn check(
        &self,
        expr: &Expr,
        hint: Option<&TypeExpr>,
        depth: u32,
    ) -> Result<Option<ConstValue>, WgslError> {
        if depth > MAX_CHECK_DEPTH {
            return Err(WgslError::at(self.span, "expression exceeds maximum validation depth"));
        }
        match expr {
            Expr::Lit(_) => eval_const_in(self.consts, expr, hint, self.span, depth).map(Some),
            Expr::Ident(name) => {
                if let Some(&v) = self.consts.get(name) {
                    Ok(Some(apply_hint(v, hint, self.span)?))
                } else if self.composite_consts.contains(name) {
                    Ok(None)
                } else if self.overrides.is_some_and(|o| o.contains(name.as_str())) {
                    Err(WgslError::at(
                        self.span,
                        format!("override identifier '{name}' cannot be used in const expression"),
                    ))
                } else {
                    Err(WgslError::at(
                        self.span,
                        format!("non-constant identifier '{name}' in const expression"),
                    ))
                }
            }
            Expr::Unary { op, expr } => {
                if matches!(op, UnOp::AddrOf | UnOp::Deref) {
                    return Err(WgslError::at(
                        self.span,
                        "pointer operation is not allowed in const expression",
                    ));
                }
                match self.check(expr, None, depth + 1)? {
                    Some(v) => {
                        Ok(Some(apply_hint(eval_unary_const(*op, v, self.span)?, hint, self.span)?))
                    }
                    None => Ok(None),
                }
            }
            Expr::Binary { op, left, right } => {
                let lv = self.check(left, None, depth + 1)?;
                let rv = self.check(right, None, depth + 1)?;
                match (lv, rv) {
                    (Some(l), Some(r)) => Ok(Some(apply_hint(
                        eval_bin_const(*op, l, r, self.span)?,
                        hint,
                        self.span,
                    )?)),
                    _ => {
                        if matches!(op, BinOp::Div | BinOp::Mod)
                            && matches!(
                                rv,
                                Some(
                                    ConstValue::U32(0)
                                        | ConstValue::I32(0)
                                        | ConstValue::AbstractInt(0)
                                )
                            )
                        {
                            return Err(WgslError::at(
                                self.span,
                                "integer const division or remainder by zero",
                            ));
                        }
                        Ok(None)
                    }
                }
            }
            Expr::Member { base, .. } => {
                let _ = self.check(base, None, depth + 1)?;
                Ok(None)
            }
            Expr::Index { base, index } => {
                let _ = self.check(base, None, depth + 1)?;
                let _ = self.check(index, None, depth + 1)?;
                Ok(None)
            }
            Expr::Call { callee, template_args, args } => {
                for arg in template_args {
                    if let TemplateArg::Expr(te) = arg {
                        let _ = self.check(te, None, depth + 1)?;
                    }
                }
                let mut arg_vals = Vec::with_capacity(args.len());
                for a in args {
                    arg_vals.push(self.check(a, None, depth + 1)?);
                }
                if is_scalar_ctor(callee) {
                    return match args.len() {
                        0 => Ok(Some(apply_hint(eval_scalar_zero(callee), hint, self.span)?)),
                        1 => arg_vals[0]
                            .map(|v| {
                                apply_hint(eval_scalar_cast(callee, v, self.span)?, hint, self.span)
                            })
                            .transpose(),
                        n => Err(WgslError::at(
                            self.span,
                            format!(
                                "scalar constructor '{callee}' expects 0 or 1 arguments, got {n}"
                            ),
                        )),
                    };
                }
                if is_const_callable(callee, self.structs, self.aliases) {
                    Ok(None)
                } else {
                    Err(WgslError::at(
                        self.span,
                        format!("call to non-const function '{callee}' in const expression"),
                    ))
                }
            }
        }
    }
}

pub(super) fn validate_const_expr(
    consts: &BTreeMap<String, ConstValue>,
    composite_consts: &HashSet<String>,
    structs: &BTreeMap<String, StructLayout>,
    aliases: &HashMap<String, Type>,
    expr: &Expr,
    hint: Option<&TypeExpr>,
    span: Span,
    depth: u32,
) -> Result<Option<ConstValue>, WgslError> {
    ConstEnv { consts, composite_consts, overrides: None, structs, aliases, span }
        .check(expr, hint, depth)
}

fn is_scalar_ctor(callee: &str) -> bool {
    matches!(callee, "bool" | "i32" | "u32" | "f32" | "f16")
}

fn eval_scalar_zero(callee: &str) -> ConstValue {
    match callee {
        "u32" => ConstValue::U32(0),
        "i32" => ConstValue::I32(0),
        "f32" | "f16" => ConstValue::F32(0.0),
        _ => ConstValue::Bool(false),
    }
}

const F16_MAX: f64 = 65_504.0;

fn checked_const_float(v: f64, ty: &str, span: Span) -> Result<ConstValue, WgslError> {
    if !v.is_finite() || !(v as f32).is_finite() || (ty == "f16" && v.abs() > F16_MAX) {
        return Err(WgslError::at(span, format!("const {ty} value out of range or non-finite")));
    }
    Ok(ConstValue::F32(v as f32))
}

fn eval_scalar_cast(callee: &str, v: ConstValue, span: Span) -> Result<ConstValue, WgslError> {
    match callee {
        "u32" => match v {
            ConstValue::U32(x) => Ok(ConstValue::U32(x)),
            ConstValue::I32(x) => Ok(ConstValue::U32(x as u32)),
            ConstValue::Bool(b) => Ok(ConstValue::U32(u32::from(b))),
            ConstValue::F32(x) if x.is_finite() => Ok(ConstValue::U32(x as u32)),
            ConstValue::AbstractFloat(x) if x.is_finite() => Ok(ConstValue::U32(x as u32)),
            ConstValue::AbstractInt(x) => u32::try_from(x)
                .map(ConstValue::U32)
                .map_err(|_| WgslError::at(span, format!("const u32({x}) out of range"))),
            _ => Err(WgslError::at(span, "const u32() conversion from non-finite float")),
        },
        "i32" => match v {
            ConstValue::I32(x) => Ok(ConstValue::I32(x)),
            ConstValue::U32(x) => Ok(ConstValue::I32(x as i32)),
            ConstValue::Bool(b) => Ok(ConstValue::I32(i32::from(b))),
            ConstValue::F32(x) if x.is_finite() => Ok(ConstValue::I32(x as i32)),
            ConstValue::AbstractFloat(x) if x.is_finite() => Ok(ConstValue::I32(x as i32)),
            ConstValue::AbstractInt(x) => i32::try_from(x)
                .map(ConstValue::I32)
                .map_err(|_| WgslError::at(span, format!("const i32({x}) out of range"))),
            _ => Err(WgslError::at(span, "const i32() conversion from non-finite float")),
        },
        "f32" | "f16" => {
            let x = match v {
                ConstValue::Bool(b) => {
                    if b {
                        1.0
                    } else {
                        0.0
                    }
                }
                ConstValue::U32(n) => f64::from(n),
                ConstValue::I32(n) => f64::from(n),
                ConstValue::F32(n) => f64::from(n),
                ConstValue::AbstractInt(n) => n as f64,
                ConstValue::AbstractFloat(n) => n,
            };
            checked_const_float(x, callee, span)
        }
        _ => Ok(ConstValue::Bool(match v {
            ConstValue::Bool(b) => b,
            ConstValue::U32(x) => x != 0,
            ConstValue::I32(x) => x != 0,
            ConstValue::F32(x) => !x.is_nan() && x != 0.0,
            ConstValue::AbstractInt(x) => x != 0,
            ConstValue::AbstractFloat(x) => !x.is_nan() && x != 0.0,
        })),
    }
}

fn apply_hint(
    val: ConstValue,
    hint: Option<&TypeExpr>,
    span: Span,
) -> Result<ConstValue, WgslError> {
    match hint {
        Some(TypeExpr::Named(n)) if n == "u32" => match val {
            ConstValue::U32(v) => Ok(ConstValue::U32(v)),
            ConstValue::AbstractInt(v) => u32::try_from(v)
                .map(ConstValue::U32)
                .map_err(|_| WgslError::at(span, format!("const value {v} out of u32 range"))),
            _ => Err(WgslError::at(span, "const initializer type mismatch: expected u32")),
        },
        Some(TypeExpr::Named(n)) if n == "i32" => match val {
            ConstValue::I32(v) => Ok(ConstValue::I32(v)),
            ConstValue::AbstractInt(v) => i32::try_from(v)
                .map(ConstValue::I32)
                .map_err(|_| WgslError::at(span, format!("const value {v} out of i32 range"))),
            _ => Err(WgslError::at(span, "const initializer type mismatch: expected i32")),
        },
        Some(TypeExpr::Named(n)) if matches!(n.as_str(), "f32" | "f16") => match val {
            ConstValue::F32(v) => checked_const_float(f64::from(v), n, span),
            ConstValue::AbstractFloat(v) => checked_const_float(v, n, span),
            ConstValue::AbstractInt(v) => checked_const_float(v as f64, n, span),
            _ => Err(WgslError::at(span, format!("const initializer type mismatch: expected {n}"))),
        },
        _ => Ok(val),
    }
}

fn is_const_callable(
    callee: &str,
    structs: &BTreeMap<String, StructLayout>,
    aliases: &HashMap<String, Type>,
) -> bool {
    structs.contains_key(callee)
        || aliases.contains_key(callee)
        || parse_mat_dims(callee).is_some()
        || parse_mat_alias(callee).is_some()
        || matches!(
            callee,
            "array" | "bitcast" | "vec2" | "vec3" | "vec4" | "vec2f" | "vec3f" | "vec4f"
                | "vec2u" | "vec3u" | "vec4u" | "vec2i" | "vec3i" | "vec4i" | "vec2h" | "vec3h"
                | "vec4h" | "select" | "any" | "all" | "dot" | "distance" | "length"
                | "determinant" | "transpose" | "cross" | "reflect" | "refract" | "faceForward"
                | "abs" | "acos" | "acosh" | "asin" | "asinh" | "atan" | "atan2" | "atanh"
                | "ceil" | "clamp" | "cos" | "cosh" | "degrees" | "exp" | "exp2" | "floor"
                | "fma" | "fract" | "inverseSqrt" | "ldexp" | "log" | "log2" | "max" | "min"
                | "mix" | "normalize" | "pow" | "quantizeToF16" | "radians" | "round"
                | "saturate" | "sign" | "sin" | "sinh" | "smoothstep" | "sqrt" | "step" | "tan"
                | "tanh" | "trunc" | "countLeadingZeros" | "countOneBits"
                | "countTrailingZeros" | "extractBits" | "firstLeadingBit" | "firstTrailingBit"
                | "insertBits" | "reverseBits" | "pack2x16float" | "pack2x16snorm"
                | "pack2x16unorm" | "pack4x8snorm" | "pack4x8unorm" | "unpack2x16float"
                | "unpack2x16snorm" | "unpack2x16unorm" | "unpack4x8snorm" | "unpack4x8unorm"
        )
}

fn eval_unary_const(op: UnOp, v: ConstValue, span: Span) -> Result<ConstValue, WgslError> {
    match (op, v) {
        (UnOp::Neg, ConstValue::F32(x)) => Ok(ConstValue::F32(-x)),
        (UnOp::Neg, ConstValue::AbstractFloat(x)) => Ok(ConstValue::AbstractFloat(-x)),
        (UnOp::Neg, ConstValue::I32(x)) => x
            .checked_neg()
            .map(ConstValue::I32)
            .ok_or_else(|| WgslError::at(span, "i32 const negation overflow")),
        (UnOp::Neg, ConstValue::AbstractInt(x)) => x
            .checked_neg()
            .map(ConstValue::AbstractInt)
            .ok_or_else(|| WgslError::at(span, "integer const negation overflow")),
        (UnOp::Not, ConstValue::Bool(b)) => Ok(ConstValue::Bool(!b)),
        (UnOp::BitNot, ConstValue::U32(x)) => Ok(ConstValue::U32(!x)),
        (UnOp::BitNot, ConstValue::I32(x)) => Ok(ConstValue::I32(!x)),
        (UnOp::BitNot, ConstValue::AbstractInt(x)) => Ok(ConstValue::AbstractInt(!x)),
        _ => Err(WgslError::at(span, "unsupported unary const op")),
    }
}

fn eval_bin_const(
    op: BinOp,
    l: ConstValue,
    r: ConstValue,
    span: Span,
) -> Result<ConstValue, WgslError> {
    if matches!(l, ConstValue::Bool(_)) || matches!(r, ConstValue::Bool(_)) {
        let (ConstValue::Bool(a), ConstValue::Bool(b)) = (l, r) else {
            return Err(WgslError::at(span, "cannot mix bool with non-bool in const expression"));
        };
        return match op {
            BinOp::LogAnd | BinOp::BitAnd => Ok(ConstValue::Bool(a && b)),
            BinOp::LogOr | BinOp::BitOr => Ok(ConstValue::Bool(a || b)),
            BinOp::Eq => Ok(ConstValue::Bool(a == b)),
            BinOp::Ne => Ok(ConstValue::Bool(a != b)),
            _ => Err(WgslError::at(span, "unsupported bool const binary op")),
        };
    }
    if matches!(l, ConstValue::F32(_) | ConstValue::AbstractFloat(_))
        || matches!(r, ConstValue::F32(_) | ConstValue::AbstractFloat(_))
    {
        let to_f64 = |v| match v {
            ConstValue::F32(x) => Ok(f64::from(x)),
            ConstValue::AbstractFloat(x) => Ok(x),
            ConstValue::AbstractInt(x) => Ok(x as f64),
            _ => Err(WgslError::at(span, "unsupported float const operand")),
        };
        let (a, b) = (to_f64(l)?, to_f64(r)?);
        let out = match op {
            BinOp::Add => a + b,
            BinOp::Sub => a - b,
            BinOp::Mul => a * b,
            BinOp::Div => a / b,
            BinOp::Mod => a % b,
            BinOp::Eq => return Ok(ConstValue::Bool(a == b)),
            BinOp::Ne => return Ok(ConstValue::Bool(a != b)),
            BinOp::Lt => return Ok(ConstValue::Bool(a < b)),
            BinOp::Le => return Ok(ConstValue::Bool(a <= b)),
            BinOp::Gt => return Ok(ConstValue::Bool(a > b)),
            BinOp::Ge => return Ok(ConstValue::Bool(a >= b)),
            _ => return Err(WgslError::at(span, "unsupported float const binary op")),
        };
        if matches!(l, ConstValue::F32(_)) || matches!(r, ConstValue::F32(_)) {
            let f = out as f32;
            if !f.is_finite() {
                return Err(WgslError::at(span, "floating-point const arithmetic overflow or NaN"));
            }
            return Ok(ConstValue::F32(f));
        }
        if !out.is_finite() {
            return Err(WgslError::at(span, "floating-point const arithmetic overflow or NaN"));
        }
        return Ok(ConstValue::AbstractFloat(out));
    }
    let to_i64 = |v| match v {
        ConstValue::U32(x) => Ok(i64::from(x)),
        ConstValue::I32(x) => Ok(i64::from(x)),
        ConstValue::AbstractInt(x) => Ok(x),
        _ => Err(WgslError::at(span, "unsupported const operand")),
    };
    let (a, b) = (to_i64(l)?, to_i64(r)?);
    let is_shift = matches!(op, BinOp::Shl | BinOp::Shr);
    if !is_shift
        && matches!(
            (l, r),
            (ConstValue::U32(_), ConstValue::I32(_)) | (ConstValue::I32(_), ConstValue::U32(_))
        )
    {
        return Err(WgslError::at(span, "cannot mix i32 and u32 in const expression"));
    }
    if is_shift && matches!(r, ConstValue::I32(_)) {
        return Err(WgslError::at(
            span,
            "shift count in const expression must be u32 or non-negative abstract integer",
        ));
    }
    match op {
        BinOp::Eq => return Ok(ConstValue::Bool(a == b)),
        BinOp::Ne => return Ok(ConstValue::Bool(a != b)),
        BinOp::Lt => return Ok(ConstValue::Bool(a < b)),
        BinOp::Le => return Ok(ConstValue::Bool(a <= b)),
        BinOp::Gt => return Ok(ConstValue::Bool(a > b)),
        BinOp::Ge => return Ok(ConstValue::Bool(a >= b)),
        _ => {}
    }
    let is_u32 = matches!(l, ConstValue::U32(_)) || (!is_shift && matches!(r, ConstValue::U32(_)));
    let is_i32 = !is_u32
        && (matches!(l, ConstValue::I32(_)) || (!is_shift && matches!(r, ConstValue::I32(_))));
    let max_shift: u32 = if is_u32 || is_i32 { 32 } else { 64 };
    let out = match op {
        BinOp::Add => a.checked_add(b),
        BinOp::Sub => a.checked_sub(b),
        BinOp::Mul => a.checked_mul(b),
        BinOp::Div => a.checked_div(b),
        BinOp::Mod => {
            if is_i32 && a == i64::from(i32::MIN) && b == -1 { None } else { a.checked_rem(b) }
        }
        BinOp::Shl => u32::try_from(b)
            .ok()
            .filter(|&s| s < max_shift)
            .and_then(|s| a.checked_shl(s).filter(|&v| v.checked_shr(s) == Some(a))),
        BinOp::Shr => {
            u32::try_from(b).ok().filter(|&s| s < max_shift).and_then(|s| a.checked_shr(s))
        }
        BinOp::BitAnd => Some(a & b),
        BinOp::BitOr => Some(a | b),
        BinOp::BitXor => Some(a ^ b),
        _ => return Err(WgslError::at(span, "unsupported integer const binary op")),
    }
    .ok_or_else(|| WgslError::at(span, "integer const arithmetic overflow or division by zero"))?;
    if is_u32 {
        u32::try_from(out)
            .map(ConstValue::U32)
            .map_err(|_| WgslError::at(span, "u32 const arithmetic overflow"))
    } else if is_i32 {
        i32::try_from(out)
            .map(ConstValue::I32)
            .map_err(|_| WgslError::at(span, "i32 const arithmetic overflow"))
    } else {
        Ok(ConstValue::AbstractInt(out))
    }
}

pub(super) fn scalar_type_hint(ty: &Type) -> Option<TypeExpr> {
    match ty {
        Type::Scalar(Scalar::U32) => Some(TypeExpr::Named("u32".to_owned())),
        Type::Scalar(Scalar::I32) => Some(TypeExpr::Named("i32".to_owned())),
        Type::Scalar(Scalar::F32) => Some(TypeExpr::Named("f32".to_owned())),
        Type::Scalar(Scalar::F16) => Some(TypeExpr::Named("f16".to_owned())),
        _ => None,
    }
}

fn insert_unique_case<T: Copy + Eq + std::hash::Hash + std::fmt::Display>(
    seen: &mut HashSet<T>,
    val: T,
    span: Span,
) -> Result<(), WgslError> {
    if !seen.insert(val) {
        return Err(WgslError::at(span, format!("duplicate switch case selector {val}")));
    }
    Ok(())
}

pub(super) fn record_switch_case_value(
    val: ConstValue,
    inferred: &mut Option<Scalar>,
    seen_i32: &mut HashSet<i32>,
    seen_u32: &mut HashSet<u32>,
    seen_ai: &mut Vec<i64>,
    span: Span,
) -> Result<(), WgslError> {
    match val {
        ConstValue::I32(v) => {
            if *inferred == Some(Scalar::U32) {
                return Err(WgslError::at(span, "switch case selector type mismatch: expected u32, got i32"));
            }
            if inferred.is_none() {
                *inferred = Some(Scalar::I32);
                for prev in seen_ai.drain(..) {
                    let pv = i32::try_from(prev).map_err(|_| WgslError::at(span, format!("switch case selector {prev} out of i32 range")))?;
                    insert_unique_case(seen_i32, pv, span)?;
                }
            }
            insert_unique_case(seen_i32, v, span)
        }
        ConstValue::U32(v) => {
            if *inferred == Some(Scalar::I32) {
                return Err(WgslError::at(span, "switch case selector type mismatch: expected i32, got u32"));
            }
            if inferred.is_none() {
                *inferred = Some(Scalar::U32);
                for prev in seen_ai.drain(..) {
                    let pv = u32::try_from(prev).map_err(|_| WgslError::at(span, format!("switch case selector {prev} out of u32 range")))?;
                    insert_unique_case(seen_u32, pv, span)?;
                }
            }
            insert_unique_case(seen_u32, v, span)
        }
        ConstValue::AbstractInt(v) => match *inferred {
            Some(Scalar::I32) => {
                let iv = i32::try_from(v).map_err(|_| WgslError::at(span, format!("switch case selector {v} out of i32 range")))?;
                insert_unique_case(seen_i32, iv, span)
            }
            Some(Scalar::U32) => {
                let uv = u32::try_from(v).map_err(|_| WgslError::at(span, format!("switch case selector {v} out of u32 range")))?;
                insert_unique_case(seen_u32, uv, span)
            }
            _ => {
                if seen_ai.contains(&v) {
                    return Err(WgslError::at(span, format!("duplicate switch case selector {v}")));
                }
                seen_ai.push(v);
                Ok(())
            }
        },
        _ => Err(WgslError::at(span, "switch case selector must be an integer constant")),
    }
}
