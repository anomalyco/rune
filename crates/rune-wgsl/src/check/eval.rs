//! WGSL compile-time constant expression evaluator and validator.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};

use super::body::Binding;
use super::{CheckCtx, ConstValue, Scalar, StructLayout, Type, parse_mat_alias, parse_mat_dims};
use crate::WgslError;
use crate::ast::*;
use crate::lexer::Span;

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

#[derive(Clone, Copy)]
pub(super) enum F16Lookup<'a> {
    Empty,
    Set(&'a HashSet<String>),
    Types(&'a HashMap<&'a str, Type>),
}

impl F16Lookup<'_> {
    fn contains(self, name: &str) -> bool {
        match self {
            Self::Empty => false,
            Self::Set(set) => set.contains(name),
            Self::Types(types) => matches!(types.get(name), Some(Type::Scalar(Scalar::F16))),
        }
    }
}

#[derive(Clone, Copy)]
struct ScalarLookup<'a> {
    consts: &'a BTreeMap<String, ConstValue>,
    locals: &'a [(&'a str, Binding)],
    f16_names: F16Lookup<'a>,
}

fn find_local<'a>(locals: &'a [(&str, Binding)], name: &str) -> Option<&'a Binding> {
    locals.iter().rev().find_map(|(k, b)| (*k == name).then_some(b))
}

impl ScalarLookup<'_> {
    fn get(self, name: &str) -> Option<(ConstValue, bool)> {
        if let Some(b) = find_local(self.locals, name) {
            return b.const_val.flatten().map(|v| (v, b.ty == Type::Scalar(Scalar::F16)));
        }
        self.consts.get(name).map(|&v| (v, self.f16_names.contains(name)))
    }
}

pub(super) fn eval_const_in(
    consts: &BTreeMap<String, ConstValue>,
    expr: &Expr,
    hint: Option<&TypeExpr>,
    span: Span,
    depth: u32,
) -> Result<ConstValue, WgslError> {
    let env = ScalarLookup { consts, locals: &[], f16_names: F16Lookup::Empty };
    eval_const_typed(env, expr, hint, span, depth).map(|(v, _)| v)
}

fn eval_const_typed(
    env: ScalarLookup<'_>,
    expr: &Expr,
    hint: Option<&TypeExpr>,
    span: Span,
    depth: u32,
) -> Result<(ConstValue, bool), WgslError> {
    if depth > MAX_CHECK_DEPTH {
        return Err(WgslError::at(span, "expression exceeds maximum validation depth"));
    }
    let (val, is_f16) = match expr {
        Expr::Lit(Literal::Bool(b)) => (ConstValue::Bool(*b), false),
        Expr::Lit(Literal::Int(v, Some('u'))) => (ConstValue::U32(*v as u32), false),
        Expr::Lit(Literal::Int(v, Some('i'))) => (ConstValue::I32(*v as i32), false),
        Expr::Lit(Literal::Int(v, _)) => (ConstValue::AbstractInt(*v), false),
        Expr::Lit(Literal::Float(v, Some('h'))) => (checked_const_float(*v, "f16", span)?, true),
        Expr::Lit(Literal::Float(v, Some('f'))) => (ConstValue::F32(*v as f32), false),
        Expr::Lit(Literal::Float(v, _)) => (ConstValue::AbstractFloat(*v), false),
        Expr::Ident(name) => env.get(name).ok_or_else(|| {
            WgslError::at(span, format!("non-constant identifier '{name}' in const expression"))
        })?,
        Expr::Unary { op, expr } => {
            let (v, vf) = eval_const_typed(env, expr, None, span, depth + 1)?;
            let out = eval_unary_const(*op, v, vf, span)?;
            (out, vf && matches!(out, ConstValue::F32(_)))
        }
        Expr::Binary { op, left, right } => {
            let (l, lf) = eval_const_typed(env, left, None, span, depth + 1)?;
            let (r, rf) = eval_const_typed(env, right, None, span, depth + 1)?;
            let out = eval_bin_const(*op, l, r, lf || rf, span)?;
            (out, (lf || rf) && matches!(out, ConstValue::F32(_)))
        }
        Expr::Call { callee, args, .. } if is_scalar_ctor(callee) && args.is_empty() => {
            (eval_scalar_zero(callee), callee == "f16")
        }
        Expr::Call { callee, args, .. } if is_scalar_ctor(callee) && args.len() == 1 => {
            let (v, _) = eval_const_typed(env, &args[0], None, span, depth + 1)?;
            (eval_scalar_cast(callee, v, span)?, callee == "f16")
        }
        Expr::Call { callee, .. } => {
            return Err(WgslError::at(span, format!("non-scalar const call '{callee}'")));
        }
        _ => return Err(WgslError::at(span, "non-scalar const initializer")),
    };
    apply_hint_typed(val, is_f16, hint, span)
}

pub(super) struct ConstEnv<'a> {
    pub(super) consts: &'a BTreeMap<String, ConstValue>,
    pub(super) composite_consts: &'a HashSet<String>,
    pub(super) f16_names: F16Lookup<'a>,
    pub(super) locals: &'a [(&'a str, Binding)],
    pub(super) overrides: Option<&'a HashSet<&'a str>>,
    pub(super) structs: &'a BTreeMap<String, StructLayout>,
    pub(super) aliases: &'a HashMap<String, Type>,
    pub(super) span: Span,
}

impl ConstEnv<'_> {
    fn scalars(&self) -> ScalarLookup<'_> {
        ScalarLookup { consts: self.consts, locals: self.locals, f16_names: self.f16_names }
    }

    pub(super) fn eval_scalar(&self, expr: &Expr, depth: u32) -> Result<ConstValue, WgslError> {
        eval_const_typed(self.scalars(), expr, None, self.span, depth).map(|(v, _)| v)
    }

    pub(super) fn check(
        &self,
        expr: &Expr,
        hint: Option<&TypeExpr>,
        depth: u32,
    ) -> Result<Option<(ConstValue, bool)>, WgslError> {
        if depth > MAX_CHECK_DEPTH {
            return Err(WgslError::at(self.span, "expression exceeds maximum validation depth"));
        }
        match expr {
            Expr::Lit(_) => eval_const_typed(self.scalars(), expr, hint, self.span, depth).map(Some),
            Expr::Ident(name) => {
                if let Some(b) = find_local(self.locals, name) {
                    return match b.const_val {
                        Some(Some(v)) => Ok(Some(apply_hint_typed(
                            v,
                            b.ty == Type::Scalar(Scalar::F16),
                            hint,
                            self.span,
                        )?)),
                        Some(None) => Ok(None),
                        None => Err(WgslError::at(
                            self.span,
                            format!("non-constant identifier '{name}' in const expression"),
                        )),
                    };
                }
                if let Some(&v) = self.consts.get(name) {
                    let is_f16 = self.f16_names.contains(name.as_str());
                    Ok(Some(apply_hint_typed(v, is_f16, hint, self.span)?))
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
                    Some((v, vf)) => {
                        let out = eval_unary_const(*op, v, vf, self.span)?;
                        Ok(Some(apply_hint_typed(
                            out,
                            vf && matches!(out, ConstValue::F32(_)),
                            hint,
                            self.span,
                        )?))
                    }
                    None => Ok(None),
                }
            }
            Expr::Binary { op, left, right } => {
                let lv = self.check(left, None, depth + 1)?;
                let rv = self.check(right, None, depth + 1)?;
                match (lv, rv) {
                    (Some((l, lf)), Some((r, rf))) => {
                        let out = eval_bin_const(*op, l, r, lf || rf, self.span)?;
                        Ok(Some(apply_hint_typed(
                            out,
                            (lf || rf) && matches!(out, ConstValue::F32(_)),
                            hint,
                            self.span,
                        )?))
                    }
                    _ => {
                        if matches!(op, BinOp::Div | BinOp::Mod)
                            && matches!(
                                rv,
                                Some((
                                    ConstValue::U32(0)
                                        | ConstValue::I32(0)
                                        | ConstValue::AbstractInt(0),
                                    _,
                                ))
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
                        0 => Ok(Some(apply_hint_typed(
                            eval_scalar_zero(callee),
                            callee == "f16",
                            hint,
                            self.span,
                        )?)),
                        1 => arg_vals[0]
                            .map(|(v, _)| {
                                apply_hint_typed(
                                    eval_scalar_cast(callee, v, self.span)?,
                                    callee == "f16",
                                    hint,
                                    self.span,
                                )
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

pub(super) fn materialize_abstract(v: ConstValue, span: Span) -> Result<ConstValue, WgslError> {
    match v {
        ConstValue::AbstractInt(x) => i32::try_from(x)
            .map(ConstValue::I32)
            .map_err(|_| WgslError::at(span, format!("override value {x} out of i32 range"))),
        ConstValue::AbstractFloat(x) => checked_const_float(x, "f32", span),
        other => Ok(other),
    }
}

pub(super) fn const_value_type(v: ConstValue, is_f16: bool) -> Type {
    Type::Scalar(match v {
        ConstValue::Bool(_) => Scalar::Bool,
        ConstValue::U32(_) => Scalar::U32,
        ConstValue::I32(_) | ConstValue::AbstractInt(_) => Scalar::I32,
        ConstValue::F32(_) if is_f16 => Scalar::F16,
        ConstValue::F32(_) | ConstValue::AbstractFloat(_) => Scalar::F32,
    })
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

/// Converts `v` directly to IEEE-754 binary16 bits (round-to-nearest, ties-to-even), avoiding
/// double rounding through `f32` and preserving the sign bit of `-0.0` (`0x8000`).
pub(crate) fn f64_to_f16_bits(v: f64) -> u16 {
    let b = v.to_bits();
    let sign = ((b >> 48) as u16) & 0x8000;
    let exp = ((b >> 52) & 0x7ff) as i32;
    let mant = b & 0x000f_ffff_ffff_ffff;
    if exp == 0x7ff {
        return sign | if mant == 0 { 0x7c00 } else { 0x7e00 };
    }
    let rne = |sig: u64, sh: u32| -> u32 {
        let q = (sig >> sh) as u32;
        let r = sig & ((1u64 << sh) - 1);
        let half = 1u64 << (sh - 1);
        q + u32::from(r > half || (r == half && (q & 1) != 0))
    };
    let e = exp - 1008; // rebias binary64 (1023) to binary16 (15)
    let (h_exp, h_mant) = if e >= 31 {
        (31u32, 0u32)
    } else if e > 0 {
        let m = rne(mant, 42);
        (e as u32 + (m >> 10), m & 0x3ff)
    } else if e >= -10 {
        let m = rne(mant | (1u64 << 52), (43 - e) as u32);
        (m >> 10, m & 0x3ff)
    } else {
        (0u32, 0u32)
    };
    if h_exp >= 31 {
        sign | 0x7c00
    } else {
        sign | ((h_exp as u16) << 10) | (h_mant as u16)
    }
}

/// Losslessly widens an IEEE-754 binary16 bit pattern to `f32`.
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let h_exp = u32::from((bits >> 10) & 0x1f);
    let h_mant = u32::from(bits & 0x3ff);
    f32::from_bits(if h_exp == 31 {
        sign | if h_mant == 0 { 0x7f80_0000 } else { 0x7fc0_0000 }
    } else if h_exp == 0 && h_mant == 0 {
        sign
    } else if h_exp == 0 {
        let sh = h_mant.leading_zeros() - 21;
        sign | ((113 - sh) << 23) | (((h_mant << sh) & 0x3ff) << 13)
    } else {
        sign | ((h_exp + 112) << 23) | (h_mant << 13)
    })
}

/// Rounds `v` directly to IEEE-754 binary16 (round-to-nearest, ties-to-even) and widens to `f32`.
#[inline]
pub(crate) fn round_to_f16(v: f64) -> f32 {
    f16_bits_to_f32(f64_to_f16_bits(v))
}

fn checked_const_float(v: f64, ty: &str, span: Span) -> Result<ConstValue, WgslError> {
    if !v.is_finite() || !(v as f32).is_finite() || (ty == "f16" && v.abs() > F16_MAX) {
        return Err(WgslError::at(span, format!("const {ty} value out of range or non-finite")));
    }
    // Round f16 once directly from f64 -> binary16 and widen losslessly to f32 so downstream
    // emitters never double-round through f32.
    Ok(ConstValue::F32(if ty == "f16" { round_to_f16(v) } else { v as f32 }))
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

fn apply_hint_typed(
    val: ConstValue,
    is_f16: bool,
    hint: Option<&TypeExpr>,
    span: Span,
) -> Result<(ConstValue, bool), WgslError> {
    let out = apply_hint(val, hint, span)?;
    let out_f16 = match hint {
        Some(TypeExpr::Named(n)) if n == "f16" => true,
        Some(TypeExpr::Named(n)) if matches!(n.as_str(), "u32" | "i32" | "f32") => false,
        _ => is_f16 && matches!(out, ConstValue::F32(_)),
    };
    Ok((out, out_f16))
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

fn eval_unary_const(
    op: UnOp,
    v: ConstValue,
    is_f16: bool,
    span: Span,
) -> Result<ConstValue, WgslError> {
    match (op, v) {
        (UnOp::Neg, ConstValue::F32(x)) if is_f16 => {
            checked_const_float(-f64::from(x), "f16", span)
        }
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
    is_f16: bool,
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
            if !out.is_finite() || !(out as f32).is_finite() || (is_f16 && out.abs() > F16_MAX) {
                return Err(WgslError::at(span, "floating-point const arithmetic overflow or NaN"));
            }
            return Ok(ConstValue::F32(if is_f16 { round_to_f16(out) } else { out as f32 }));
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
