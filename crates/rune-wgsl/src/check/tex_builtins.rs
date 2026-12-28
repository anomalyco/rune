//! Return-type resolution and validation for WGSL texture, atomic, math, and derivative builtins.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;

use crate::WgslError;
use crate::ast::{AccessMode, AddressSpace, Expr, Module, TypeExpr};
use crate::check::ops::{
    eval_abstract_i64, is_abstract_int_expr_in, operand_abstractness_with_vecs,
    types_compatible_with_expr_in, vec_abstractness,
};
use crate::check::{CheckCtx, ConstValue, Scalar, Type};
use crate::lexer::Span;

thread_local! {
    static PROBE_ABS_VECS: RefCell<Option<HashMap<String, (bool, bool)>>> = const { RefCell::new(None) };
}

struct ProbeGuard(Option<HashMap<String, (bool, bool)>>);

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        PROBE_ABS_VECS.with(|cell| *cell.borrow_mut() = self.0.take());
    }
}

/// Collects untyped module-level abstract vector `const` flags and exposes them to
/// `BodyChecker::new_probe` while `f` (typically `resolve_const_types`) runs.
pub(super) fn with_probe_abs_vecs<R>(
    ast: &Module,
    ctx: &CheckCtx,
    f: impl FnOnce() -> R,
) -> (HashMap<String, (bool, bool)>, R) {
    let consts = |n: &str| ctx.consts.get(n).copied();
    let mut map = HashMap::new();
    for c in &ast.consts {
        if c.ty.is_none() {
            let flags = vec_abstractness(&consts, &|n| map.get(n).copied().unwrap_or((false, false)), &c.init);
            if flags.0 || flags.1 {
                map.insert(c.name.clone(), flags);
            }
        }
    }
    let prev = PROBE_ABS_VECS.with(|cell| cell.borrow_mut().replace(map));
    let _guard = ProbeGuard(prev);
    let res = f();
    let map = PROBE_ABS_VECS.with(|cell| cell.borrow_mut().take()).unwrap_or_default();
    (map, res)
}

pub(super) fn lookup_probe_abs_vec(name: &str) -> (bool, bool) {
    PROBE_ABS_VECS.with(|cell| {
        cell.borrow().as_ref().and_then(|m| m.get(name).copied()).unwrap_or((false, false))
    })
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum AstTexTag {
    #[default]
    Other,
    Multisampled,
    Storage3d,
}

pub(super) fn ast_tex_tag<'a>(ast: &'a Module, mut ty: &'a TypeExpr) -> AstTexTag {
    for _ in 0..=ast.aliases.len() {
        match ty {
            TypeExpr::Template { name, .. } if name == "texture_multisampled_2d" => {
                return AstTexTag::Multisampled;
            }
            TypeExpr::Template { name, .. } if name == "texture_storage_3d" => {
                return AstTexTag::Storage3d;
            }
            TypeExpr::Template { .. } => return AstTexTag::Other,
            TypeExpr::Named(n) if n == "texture_depth_multisampled_2d" => {
                return AstTexTag::Multisampled;
            }
            TypeExpr::Named(n) => {
                let Some(a) = ast.aliases.iter().find(|a| a.name == *n) else {
                    return AstTexTag::Other;
                };
                ty = &a.ty;
            }
        }
    }
    AstTexTag::Other
}

fn reject_ms_tex(callee: &str, is_ms: bool, span: Span) -> Result<(), WgslError> {
    if is_ms {
        return Err(WgslError::at(
            span,
            format!("{callee}() does not support multisampled textures"),
        ));
    }
    Ok(())
}

pub(super) fn resolve_texture_builtin_return(
    callee: &str,
    args: &[Expr],
    arg_tys: &[Type],
    tex_tag: &dyn Fn(&Expr) -> AstTexTag,
    span: Span,
) -> Result<Option<Type>, WgslError> {
    let tex_is_ms =
        |idx: usize| args.get(idx).is_some_and(|e| tex_tag(e) == AstTexTag::Multisampled);
    let ty = match callee {
        "textureSampleCompare" | "textureSampleCompareLevel" => {
            reject_ms_tex(callee, tex_is_ms(0), span)?;
            Type::Scalar(Scalar::F32)
        }
        "textureGatherCompare" | "textureSampleBaseClampToEdge" => {
            reject_ms_tex(callee, tex_is_ms(0), span)?;
            Type::Vec(4, Scalar::F32)
        }
        "textureSample" | "textureSampleBias" | "textureSampleLevel" | "textureSampleGrad" => {
            reject_ms_tex(callee, tex_is_ms(0), span)?;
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
            reject_ms_tex(callee, tex_is_ms(0) || tex_is_ms(1), span)?;
            let scalar = match arg_tys.get(1) {
                Some(Type::Texture2d(s) | Type::Texture2dArray(s) | Type::TextureCube(s)) => *s,
                _ => Scalar::F32,
            };
            Type::Vec(4, scalar)
        }
        "textureDimensions" => {
            if arg_tys.len() == 2 && tex_is_ms(0) {
                return Err(WgslError::at(
                    span,
                    "textureDimensions() does not accept a level argument for multisampled textures",
                ));
            }
            if arg_tys.len() == 1
                && args.first().is_some_and(|e| tex_tag(e) == AstTexTag::Storage3d)
            {
                return Ok(Some(Type::Vec(3, Scalar::U32)));
            }
            return Ok(None);
        }
        "textureNumSamples" => {
            if args.len() != 1 || arg_tys.len() != 1 {
                return Err(WgslError::at(
                    span,
                    format!("textureNumSamples() expects 1 argument, got {}", arg_tys.len()),
                ));
            }
            if !tex_is_ms(0) {
                return Err(WgslError::at(
                    span,
                    format!(
                        "textureNumSamples() requires a multisampled texture, got {:?}",
                        arg_tys[0]
                    ),
                ));
            }
            Type::Scalar(Scalar::U32)
        }
        _ => return Ok(None),
    };
    Ok(Some(ty))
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
    abs_vecs: &dyn Fn(&str) -> (bool, bool),
    allow_f16: bool,
) -> Option<(Option<u8>, Option<Scalar>)> {
    let (width, s) = match *ty {
        Type::Scalar(s) => (None, s),
        Type::Vec(n, s) => (Some(n), s),
        _ => return None,
    };
    let (_, is_abs_float) = operand_abstractness_with_vecs(ty, expr, consts, abs_vecs);
    if is_abs_float {
        return Some((width, None));
    }
    match s {
        Scalar::F32 => Some((width, Some(Scalar::F32))),
        Scalar::F16 if allow_f16 => Some((width, Some(Scalar::F16))),
        _ => None,
    }
}

fn check_atomic_int_arg(
    callee: &str,
    label: &str,
    scalar: Scalar,
    expr: &Expr,
    got: &Type,
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<(), WgslError> {
    let expected = Type::Scalar(scalar);
    if !types_compatible_with_expr_in(&expected, got, expr, consts) {
        return Err(WgslError::at(
            span,
            format!(
                "{callee}() {label} argument type mismatch: expected {expected:?}, got {got:?}"
            ),
        ));
    }
    if is_abstract_int_expr_in(consts, expr)
        && eval_abstract_i64(expr, consts).is_none_or(|v| match scalar {
            Scalar::I32 => i32::try_from(v).is_err(),
            Scalar::U32 => u32::try_from(v).is_err(),
            _ => true,
        })
    {
        return Err(WgslError::at(
            span,
            format!("{callee}() {label} argument out of {scalar:?} range"),
        ));
    }
    Ok(())
}

pub(super) fn resolve_atomic_builtin_return(
    callee: &str,
    args: &[Expr],
    arg_tys: &[Type],
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    span: Span,
) -> Result<Option<Type>, WgslError> {
    let (expected_args, allow_read) = match callee {
        "atomicLoad" => (1, true),
        "atomicStore" | "atomicAdd" | "atomicSub" | "atomicMax" | "atomicMin" | "atomicAnd"
        | "atomicOr" | "atomicXor" | "atomicExchange" => (2, false),
        "atomicCompareExchangeWeak" => (3, false),
        _ => return Ok(None),
    };
    if args.len() != expected_args || arg_tys.len() != expected_args {
        let noun = if expected_args == 1 { "argument" } else { "arguments" };
        return Err(WgslError::at(
            span,
            format!("{callee}() expects {expected_args} {noun}, got {}", arg_tys.len()),
        ));
    }
    let bad_ptr = || {
        let qual = if allow_read { "readable" } else { "writable" };
        WgslError::at(
            span,
            format!(
                "{callee}() requires a {qual} pointer to atomic<i32> or atomic<u32>, got {:?}",
                arg_tys[0]
            ),
        )
    };
    let Type::Ptr {
        space: AddressSpace::Workgroup | AddressSpace::Storage,
        inner,
        access,
    } = &arg_tys[0]
    else {
        return Err(bad_ptr());
    };
    let access_ok =
        matches!((access, allow_read), (AccessMode::ReadWrite, _) | (AccessMode::Read, true));
    if !access_ok {
        return Err(bad_ptr());
    }
    let Type::Atomic(scalar @ (Scalar::I32 | Scalar::U32)) = inner.as_ref() else {
        return Err(bad_ptr());
    };
    match callee {
        "atomicLoad" => Ok(Some(Type::Scalar(*scalar))),
        "atomicStore" => {
            check_atomic_int_arg(callee, "value", *scalar, &args[1], &arg_tys[1], consts, span)?;
            Ok(Some(Type::Void))
        }
        "atomicCompareExchangeWeak" => {
            check_atomic_int_arg(callee, "compare", *scalar, &args[1], &arg_tys[1], consts, span)?;
            check_atomic_int_arg(callee, "value", *scalar, &args[2], &arg_tys[2], consts, span)?;
            Ok(Some(Type::Struct(
                if *scalar == Scalar::I32 {
                    "__atomic_compare_exchange_result<i32>"
                } else {
                    "__atomic_compare_exchange_result<u32>"
                }
                .to_owned(),
            )))
        }
        _ => {
            check_atomic_int_arg(callee, "value", *scalar, &args[1], &arg_tys[1], consts, span)?;
            Ok(Some(Type::Scalar(*scalar)))
        }
    }
}

pub(super) fn resolve_math_or_derivative_builtin(
    callee: &str,
    args: &[Expr],
    arg_tys: &[Type],
    consts: &dyn Fn(&str) -> Option<ConstValue>,
    abs_vecs: &dyn Fn(&str) -> (bool, bool),
    span: Span,
) -> Result<Option<Type>, WgslError> {
    if let Some(ty) = resolve_atomic_builtin_return(callee, args, arg_tys, consts, span)? {
        return Ok(Some(ty));
    }
    match callee {
        "atan" | "sinh" | "saturate" => {
            if args.len() != 1 || arg_tys.len() != 1 {
                return Err(WgslError::at(
                    span,
                    format!("{callee}() expects 1 argument, got {}", arg_tys.len()),
                ));
            }
            let Some((width, concrete)) = classify_float_operand(&arg_tys[0], &args[0], consts, abs_vecs, true) else {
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
                classify_float_operand(&arg_tys[0], &args[0], consts, abs_vecs, true),
                classify_float_operand(&arg_tys[1], &args[1], consts, abs_vecs, true),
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
        _ if callee == "quantizeToF16" || is_derivative_builtin(callee) => {
            if args.len() != 1 || arg_tys.len() != 1 {
                return Err(WgslError::at(
                    span,
                    format!("{callee}() expects 1 argument, got {}", arg_tys.len()),
                ));
            }
            let Some((width, _)) = classify_float_operand(&arg_tys[0], &args[0], consts, abs_vecs, false) else {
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
