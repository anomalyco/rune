//! Return-type resolution and validation for WGSL texture, math, and derivative builtins.

#![forbid(unsafe_code)]

use crate::wgsl::WgslError;
use crate::wgsl::ast::Expr;
use crate::wgsl::check::ops::operand_abstractness;
use crate::wgsl::check::{ConstValue, Scalar, Type};
use crate::wgsl::lexer::Span;

fn sampled_scalar(ty: &Type) -> Option<Scalar> {
    match ty {
        Type::Texture2d(s)
        | Type::Texture3d(s)
        | Type::Texture2dArray(s)
        | Type::TextureCube(s) => Some(*s),
        _ => None,
    }
}

fn storage_format_scalar(format: &str) -> Scalar {
    if format.ends_with("uint") {
        Scalar::U32
    } else if format.ends_with("sint") {
        Scalar::I32
    } else {
        Scalar::F32
    }
}

pub(super) fn resolve_texture_builtin_return(callee: &str, arg_tys: &[Type]) -> Option<Type> {
    let ty = match callee {
        "textureSampleCompare" | "textureSampleCompareLevel" => Type::Scalar(Scalar::F32),
        "textureGatherCompare" | "textureSampleBaseClampToEdge" => Type::Vec(4, Scalar::F32),
        "textureSample" | "textureSampleBias" | "textureSampleLevel" | "textureSampleGrad" => {
            match arg_tys.first() {
                Some(Type::TextureDepth2d) => Type::Scalar(Scalar::F32),
                Some(t) => Type::Vec(4, sampled_scalar(t).unwrap_or(Scalar::F32)),
                None => Type::Vec(4, Scalar::F32),
            }
        }
        "textureLoad" => match arg_tys.first() {
            Some(Type::TextureDepth2d) => Type::Scalar(Scalar::F32),
            Some(Type::TextureStorage2d { format, .. }) => {
                Type::Vec(4, storage_format_scalar(format))
            }
            Some(t) => Type::Vec(4, sampled_scalar(t).unwrap_or(Scalar::F32)),
            None => Type::Vec(4, Scalar::F32),
        },
        "textureGather" => {
            let scalar = match arg_tys.get(1) {
                Some(Type::Texture2d(s) | Type::Texture2dArray(s) | Type::TextureCube(s)) => *s,
                _ => Scalar::F32,
            };
            Type::Vec(4, scalar)
        }
        _ => return None,
    };
    Some(ty)
}

pub(super) fn is_derivative_builtin(callee: &str) -> bool {
    matches!(
        callee,
        "dpdx"
            | "dpdy"
            | "fwidth"
            | "dpdxFine"
            | "dpdyFine"
            | "fwidthFine"
            | "dpdxCoarse"
            | "dpdyCoarse"
            | "fwidthCoarse"
    )
}

/// Classifies `ty`/`expr` as a floating-point scalar or vector (or an abstract numeric expression
/// convertible to float). Returns `(width, concrete_scalar)` with `concrete_scalar == None` when
/// the operand is abstract.
fn classify_float_operand(
    ty: &Type,
    expr: &Expr,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    allow_f16: bool,
) -> Option<(Option<u8>, Option<Scalar>)> {
    let (width, s) = match *ty {
        Type::Scalar(s) => (None, s),
        Type::Vec(n, s) => (Some(n), s),
        _ => return None,
    };
    let (_, is_abs_float) = operand_abstractness(ty, expr, consts);
    if is_abs_float {
        return Some((width, None));
    }
    match s {
        Scalar::F32 => Some((width, Some(Scalar::F32))),
        Scalar::F16 if allow_f16 => Some((width, Some(Scalar::F16))),
        _ => None,
    }
}

pub(super) fn resolve_math_or_derivative_builtin(
    callee: &str,
    args: &[Expr],
    arg_tys: &[Type],
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<Option<Type>, WgslError> {
    match callee {
        "atan" | "sinh" => {
            if args.len() != 1 || arg_tys.len() != 1 {
                return Err(WgslError::at(
                    span,
                    format!("{callee}() expects 1 argument, got {}", arg_tys.len()),
                ));
            }
            let Some((width, concrete)) = classify_float_operand(&arg_tys[0], &args[0], consts, true) else {
                return Err(WgslError::at(
                    span,
                    format!(
                        "{callee}() requires a floating-point scalar or vector, got {:?}",
                        arg_tys[0]
                    ),
                ));
            };
            let s = concrete.unwrap_or(Scalar::F32);
            Ok(Some(width.map_or(Type::Scalar(s), |n| Type::Vec(n, s))))
        }
        "cross" => {
            if args.len() != 2 || arg_tys.len() != 2 {
                return Err(WgslError::at(
                    span,
                    format!("cross() expects 2 arguments, got {}", arg_tys.len()),
                ));
            }
            let (Some((Some(3), c0)), Some((Some(3), c1))) = (
                classify_float_operand(&arg_tys[0], &args[0], consts, true),
                classify_float_operand(&arg_tys[1], &args[1], consts, true),
            ) else {
                return Err(WgslError::at(
                    span,
                    format!(
                        "cross() requires matching vec3<f32> or vec3<f16> operands, got {:?} and {:?}",
                        arg_tys[0], arg_tys[1]
                    ),
                ));
            };
            let s = match (c0, c1) {
                (Some(s0), Some(s1)) if s0 != s1 => {
                    return Err(WgslError::at(
                        span,
                        format!(
                            "cross() requires matching float element types, got {:?} and {:?}",
                            arg_tys[0], arg_tys[1]
                        ),
                    ));
                }
                (Some(s), _) | (_, Some(s)) => s,
                (None, None) => Scalar::F32,
            };
            Ok(Some(Type::Vec(3, s)))
        }
        _ if is_derivative_builtin(callee) => {
            if args.len() != 1 || arg_tys.len() != 1 {
                return Err(WgslError::at(
                    span,
                    format!("{callee}() expects 1 argument, got {}", arg_tys.len()),
                ));
            }
            let Some((width, _)) = classify_float_operand(&arg_tys[0], &args[0], consts, false) else {
                return Err(WgslError::at(
                    span,
                    format!("{callee}() requires an f32 scalar or vector, got {:?}", arg_tys[0]),
                ));
            };
            Ok(Some(width.map_or(Type::Scalar(Scalar::F32), |n| Type::Vec(n, Scalar::F32))))
        }
        _ => Ok(None),
    }
}
