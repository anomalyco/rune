//! SkSL/AGSL type-constructor and builtin-function lowering to WGSL.

#![forbid(unsafe_code)]

use super::emit::{TypedExpr, coerce_to, to_float_code};
use super::prelude::HelperFlags;
use super::{SkslError, SkslScalar, SkslType};
use crate::lexer::Span;

fn cast_scalar_or_vec(arg: &TypedExpr, target: SkslScalar, span: Span) -> Result<String, SkslError> {
    match arg.ty {
        SkslType::Scalar(s) => {
            if s == target {
                Ok(arg.code.clone())
            } else if arg.int_lit && target == SkslScalar::Float {
                Ok(to_float_code(&arg.code))
            } else {
                Ok(format!("{}({})", target.wgsl_name(), arg.code))
            }
        }
        SkslType::Vec(n, s) => {
            if s == target {
                Ok(arg.code.clone())
            } else {
                Ok(format!("{}({})", SkslType::Vec(n, target).wgsl_name(), arg.code))
            }
        }
        other => Err(SkslError::at(span, format!("cannot convert {other} to {}", target.wgsl_name()))),
    }
}

pub(super) fn emit_type_ctor(
    ty: SkslType,
    args: &[TypedExpr],
    helpers: &mut HelperFlags,
    span: Span,
) -> Result<TypedExpr, SkslError> {
    match ty {
        SkslType::Void => Err(SkslError::at(span, "cannot construct 'void'")),
        SkslType::Scalar(s) => {
            if args.len() != 1 {
                return Err(SkslError::at(
                    span,
                    format!("{ty}() expects 1 argument, got {}", args.len()),
                ));
            }
            let a = &args[0];
            if !matches!(a.ty, SkslType::Scalar(_)) {
                return Err(SkslError::at(span, format!("{ty}() requires a scalar argument, got {}", a.ty)));
            }
            let code = cast_scalar_or_vec(a, s, span)?;
            Ok(TypedExpr::new(code, ty))
        }
        SkslType::Vec(n, s) => {
            if args.is_empty() {
                return Err(SkslError::at(span, format!("{ty}() requires at least 1 argument")));
            }
            if args.len() == 1 {
                let a = &args[0];
                return match a.ty {
                    SkslType::Scalar(_) => {
                        let inner = cast_scalar_or_vec(a, s, span)?;
                        Ok(TypedExpr::new(format!("{}({inner})", ty.wgsl_name()), ty))
                    }
                    SkslType::Vec(m, ms) if m == n => {
                        if ms == s {
                            Ok(TypedExpr::new(a.code.clone(), ty))
                        } else {
                            Ok(TypedExpr::new(format!("{}({})", ty.wgsl_name(), a.code), ty))
                        }
                    }
                    SkslType::Vec(m, ms) if m > n => {
                        let sw = match n {
                            2 => "xy",
                            3 => "xyz",
                            _ => "xyzw",
                        };
                        let trunc = format!("({}).{sw}", a.code);
                        let code = if ms == s {
                            trunc
                        } else {
                            format!("{}({trunc})", ty.wgsl_name())
                        };
                        Ok(TypedExpr::new(code, ty))
                    }
                    other => Err(SkslError::at(span, format!("cannot construct {ty} from {other}"))),
                };
            }
            let mut total = 0usize;
            let mut parts = Vec::with_capacity(args.len());
            for a in args {
                match a.ty {
                    SkslType::Scalar(_) => total += 1,
                    SkslType::Vec(k, _) => total += k as usize,
                    other => {
                        return Err(SkslError::at(
                            span,
                            format!("{ty}() expects scalar or vector arguments, got {other}"),
                        ));
                    }
                }
                parts.push(cast_scalar_or_vec(a, s, span)?);
            }
            if total != n as usize {
                return Err(SkslError::at(
                    span,
                    format!("{ty}() expects {n} components, got {total}"),
                ));
            }
            Ok(TypedExpr::new(format!("{}({})", ty.wgsl_name(), parts.join(", ")), ty))
        }
        SkslType::Mat(c, r) => {
            if args.len() == 1 {
                let a = &args[0];
                if a.ty == ty {
                    return Ok(TypedExpr::new(a.code.clone(), ty));
                }
                if c == r && matches!(a.ty, SkslType::Scalar(SkslScalar::Float | SkslScalar::Int)) {
                    let s = cast_scalar_or_vec(a, SkslScalar::Float, span)?;
                    let fn_name = match c {
                        2 => { helpers.diag_mat2 = true; "sksl_diag_mat2" }
                        3 => { helpers.diag_mat3 = true; "sksl_diag_mat3" }
                        _ => { helpers.diag_mat4 = true; "sksl_diag_mat4" }
                    };
                    return Ok(TypedExpr::new(format!("{fn_name}({s})"), ty));
                }
                return Err(SkslError::at(span, format!("cannot construct {ty} from {}", a.ty)));
            }
            let cols = c as usize;
            let total = cols * (r as usize);
            if args.len() == cols && args.iter().all(|a| matches!(a.ty, SkslType::Vec(k, _) if k == r)) {
                let mut parts = Vec::with_capacity(cols);
                for a in args {
                    parts.push(cast_scalar_or_vec(a, SkslScalar::Float, span)?);
                }
                return Ok(TypedExpr::new(format!("{}({})", ty.wgsl_name(), parts.join(", ")), ty));
            }
            if args.len() == total && args.iter().all(|a| matches!(a.ty, SkslType::Scalar(_))) {
                let mut parts = Vec::with_capacity(total);
                for a in args {
                    parts.push(cast_scalar_or_vec(a, SkslScalar::Float, span)?);
                }
                return Ok(TypedExpr::new(format!("{}({})", ty.wgsl_name(), parts.join(", ")), ty));
            }
            Err(SkslError::at(
                span,
                format!("{ty}() expects 1, {cols} column, or {total} scalar arguments, got {}", args.len()),
            ))
        }
    }
}

fn expect_arity(name: &str, args: &[TypedExpr], want: usize, span: Span) -> Result<(), SkslError> {
    if args.len() != want {
        Err(SkslError::at(span, format!("{name}() expects {want} argument(s), got {}", args.len())))
    } else {
        Ok(())
    }
}

fn as_float_like(a: &TypedExpr, name: &str, span: Span) -> Result<(String, SkslType), SkslError> {
    if a.ty.is_float_scalar_or_vec() {
        Ok((a.code.clone(), a.ty))
    } else if a.int_lit {
        Ok((to_float_code(&a.code), SkslType::FLOAT))
    } else {
        Err(SkslError::at(span, format!("{name}() requires float scalar or vector, got {}", a.ty)))
    }
}

fn splat_to(a: &TypedExpr, target: SkslType, name: &str, span: Span) -> Result<String, SkslError> {
    if a.ty == target {
        return Ok(a.code.clone());
    }
    match target {
        SkslType::Scalar(SkslScalar::Float) if a.int_lit => Ok(to_float_code(&a.code)),
        SkslType::Vec(_, s) => match a.ty {
            SkslType::Scalar(as_) if as_ == s => Ok(format!("{}({})", target.wgsl_name(), a.code)),
            SkslType::Scalar(SkslScalar::Int) if a.int_lit && s == SkslScalar::Float => {
                Ok(format!("{}({})", target.wgsl_name(), to_float_code(&a.code)))
            }
            _ => Err(SkslError::at(span, format!("{name}() cannot match {} with {target}", a.ty))),
        },
        _ => Err(SkslError::at(span, format!("{name}() cannot match {} with {target}", a.ty))),
    }
}

fn common_float_target(args: &[TypedExpr], name: &str, span: Span) -> Result<SkslType, SkslError> {
    let mut width: Option<u8> = None;
    for a in args {
        let (_, ty) = as_float_like(a, name, span)?;
        if let SkslType::Vec(n, _) = ty {
            if let Some(w) = width {
                if w != n {
                    return Err(SkslError::at(span, format!("{name}() mismatched vector widths {w} and {n}")));
                }
            } else {
                width = Some(n);
            }
        }
    }
    Ok(match width {
        Some(n) => SkslType::Vec(n, SkslScalar::Float),
        None => SkslType::FLOAT,
    })
}

fn common_numeric_target(args: &[TypedExpr], name: &str, span: Span) -> Result<SkslType, SkslError> {
    let mut width: Option<u8> = None;
    let mut has_float = false;
    let mut has_nonlit_int = false;
    for a in args {
        if !a.ty.is_numeric_scalar_or_vec() {
            return Err(SkslError::at(span, format!("{name}() requires numeric scalar or vector, got {}", a.ty)));
        }
        match a.ty.scalar() {
            Some(SkslScalar::Float) => has_float = true,
            Some(SkslScalar::Int) if !a.int_lit => has_nonlit_int = true,
            _ => {}
        }
        if let SkslType::Vec(n, _) = a.ty {
            if let Some(w) = width {
                if w != n {
                    return Err(SkslError::at(span, format!("{name}() mismatched vector widths {w} and {n}")));
                }
            } else {
                width = Some(n);
            }
        }
    }
    if has_float && has_nonlit_int {
        return Err(SkslError::at(span, format!("{name}() cannot mix float and int arguments")));
    }
    let s = if has_float { SkslScalar::Float } else { SkslScalar::Int };
    Ok(match width {
        Some(n) => SkslType::Vec(n, s),
        None => SkslType::Scalar(s),
    })
}

pub(super) fn emit_builtin(
    name: &str,
    args: &[TypedExpr],
    helpers: &mut HelperFlags,
    span: Span,
) -> Result<Option<TypedExpr>, SkslError> {
    let unary_float = match name {
        "radians" | "degrees" | "sin" | "cos" | "tan" | "asin" | "acos" | "sinh" | "cosh"
        | "tanh" | "asinh" | "acosh" | "atanh" | "exp" | "log" | "exp2" | "log2" | "sqrt"
        | "floor" | "ceil" | "fract" | "round" | "trunc" | "saturate" | "fwidth" => Some(name),
        "inversesqrt" => Some("inverseSqrt"),
        "dFdx" => Some("dpdx"),
        "dFdy" => Some("dpdy"),
        _ => None,
    };
    if let Some(wgsl_fn) = unary_float {
        expect_arity(name, args, 1, span)?;
        let (c, ty) = as_float_like(&args[0], name, span)?;
        return Ok(Some(TypedExpr::new(format!("{wgsl_fn}({c})"), ty)));
    }

    let out = match name {
        "abs" | "sign" => {
            expect_arity(name, args, 1, span)?;
            if !args[0].ty.is_numeric_scalar_or_vec() {
                return Err(SkslError::at(span, format!("{name}() requires numeric argument, got {}", args[0].ty)));
            }
            TypedExpr::new(format!("{name}({})", args[0].code), args[0].ty)
        }
        "atan" => match args.len() {
            1 => {
                let (c, ty) = as_float_like(&args[0], name, span)?;
                TypedExpr::new(format!("atan({c})"), ty)
            }
            2 => {
                let target = common_float_target(args, name, span)?;
                let y = splat_to(&args[0], target, name, span)?;
                let x = splat_to(&args[1], target, name, span)?;
                TypedExpr::new(format!("atan2({y}, {x})"), target)
            }
            n => return Err(SkslError::at(span, format!("atan() expects 1 or 2 arguments, got {n}"))),
        },
        "pow" | "step" => {
            expect_arity(name, args, 2, span)?;
            let target = common_float_target(args, name, span)?;
            let a = splat_to(&args[0], target, name, span)?;
            let b = splat_to(&args[1], target, name, span)?;
            TypedExpr::new(format!("{name}({a}, {b})"), target)
        }
        "mod" => {
            expect_arity(name, args, 2, span)?;
            let target = common_float_target(args, name, span)?;
            let a = splat_to(&args[0], target, name, span)?;
            let b = splat_to(&args[1], target, name, span)?;
            let fn_name = match target {
                SkslType::Vec(2, _) => { helpers.mod_v2 = true; "sksl_mod_v2" }
                SkslType::Vec(3, _) => { helpers.mod_v3 = true; "sksl_mod_v3" }
                SkslType::Vec(4, _) => { helpers.mod_v4 = true; "sksl_mod_v4" }
                _ => { helpers.mod_f = true; "sksl_mod_f" }
            };
            TypedExpr::new(format!("{fn_name}({a}, {b})"), target)
        }
        "min" | "max" => {
            expect_arity(name, args, 2, span)?;
            let target = common_numeric_target(args, name, span)?;
            let a = splat_to(&args[0], target, name, span)?;
            let b = splat_to(&args[1], target, name, span)?;
            TypedExpr::new(format!("{name}({a}, {b})"), target)
        }
        "clamp" => {
            expect_arity(name, args, 3, span)?;
            let target = common_numeric_target(args, name, span)?;
            let x = splat_to(&args[0], target, name, span)?;
            let lo = splat_to(&args[1], target, name, span)?;
            let hi = splat_to(&args[2], target, name, span)?;
            TypedExpr::new(format!("clamp({x}, {lo}, {hi})"), target)
        }
        "smoothstep" | "fma" => {
            expect_arity(name, args, 3, span)?;
            let target = common_float_target(args, name, span)?;
            let a = splat_to(&args[0], target, name, span)?;
            let b = splat_to(&args[1], target, name, span)?;
            let c = splat_to(&args[2], target, name, span)?;
            TypedExpr::new(format!("{name}({a}, {b}, {c})"), target)
        }
        "mix" => {
            expect_arity(name, args, 3, span)?;
            if args[2].ty.scalar() == Some(SkslScalar::Bool) {
                let target = common_float_target(&args[..2], name, span)
                    .or_else(|_| common_numeric_target(&args[..2], name, span))?;
                let x = coerce_to(&args[0], target, span)?;
                let y = coerce_to(&args[1], target, span)?;
                TypedExpr::new(format!("select({x}, {y}, {})", args[2].code), target)
            } else {
                let target = common_float_target(&args[..2], name, span)?;
                let x = splat_to(&args[0], target, name, span)?;
                let y = splat_to(&args[1], target, name, span)?;
                let (t_code, t_ty) = as_float_like(&args[2], name, span)?;
                if t_ty != SkslType::FLOAT && t_ty != target {
                    return Err(SkslError::at(span, format!("mix() selector type {t_ty} does not match {target}")));
                }
                TypedExpr::new(format!("mix({x}, {y}, {t_code})"), target)
            }
        }
        "length" => {
            expect_arity(name, args, 1, span)?;
            let (c, ty) = as_float_like(&args[0], name, span)?;
            let code = if ty == SkslType::FLOAT { format!("abs({c})") } else { format!("length({c})") };
            TypedExpr::new(code, SkslType::FLOAT)
        }
        "distance" => {
            expect_arity(name, args, 2, span)?;
            let target = common_float_target(args, name, span)?;
            let a = coerce_to(&args[0], target, span)?;
            let b = coerce_to(&args[1], target, span)?;
            let code = if target == SkslType::FLOAT {
                format!("abs(({a}) - ({b}))")
            } else {
                format!("distance({a}, {b})")
            };
            TypedExpr::new(code, SkslType::FLOAT)
        }
        "dot" => {
            expect_arity(name, args, 2, span)?;
            let target = common_float_target(args, name, span)?;
            let a = coerce_to(&args[0], target, span)?;
            let b = coerce_to(&args[1], target, span)?;
            let code = if target == SkslType::FLOAT {
                format!("(({a}) * ({b}))")
            } else {
                format!("dot({a}, {b})")
            };
            TypedExpr::new(code, SkslType::FLOAT)
        }
        "normalize" => {
            expect_arity(name, args, 1, span)?;
            let (c, ty) = as_float_like(&args[0], name, span)?;
            let code = if ty == SkslType::FLOAT { format!("sign({c})") } else { format!("normalize({c})") };
            TypedExpr::new(code, ty)
        }
        "cross" => {
            expect_arity(name, args, 2, span)?;
            let a = coerce_to(&args[0], SkslType::FLOAT3, span)?;
            let b = coerce_to(&args[1], SkslType::FLOAT3, span)?;
            TypedExpr::new(format!("cross({a}, {b})"), SkslType::FLOAT3)
        }
        "reflect" => {
            expect_arity(name, args, 2, span)?;
            let target = common_float_target(args, name, span)?;
            let i = coerce_to(&args[0], target, span)?;
            let n = coerce_to(&args[1], target, span)?;
            TypedExpr::new(format!("reflect({i}, {n})"), target)
        }
        "refract" => {
            expect_arity(name, args, 3, span)?;
            let target = common_float_target(&args[..2], name, span)?;
            let i = coerce_to(&args[0], target, span)?;
            let n = coerce_to(&args[1], target, span)?;
            let eta = coerce_to(&args[2], SkslType::FLOAT, span)?;
            TypedExpr::new(format!("refract({i}, {n}, {eta})"), target)
        }
        "faceforward" => {
            expect_arity(name, args, 3, span)?;
            let target = common_float_target(args, name, span)?;
            let n = coerce_to(&args[0], target, span)?;
            let i = coerce_to(&args[1], target, span)?;
            let nref = coerce_to(&args[2], target, span)?;
            TypedExpr::new(format!("faceForward({n}, {i}, {nref})"), target)
        }
        "transpose" => {
            expect_arity(name, args, 1, span)?;
            let SkslType::Mat(c, r) = args[0].ty else {
                return Err(SkslError::at(span, format!("transpose() requires a matrix, got {}", args[0].ty)));
            };
            TypedExpr::new(format!("transpose({})", args[0].code), SkslType::Mat(r, c))
        }
        "determinant" => {
            expect_arity(name, args, 1, span)?;
            let SkslType::Mat(c, r) = args[0].ty else {
                return Err(SkslError::at(span, format!("determinant() requires a square matrix, got {}", args[0].ty)));
            };
            if c != r {
                return Err(SkslError::at(span, format!("determinant() requires a square matrix, got {}", args[0].ty)));
            }
            TypedExpr::new(format!("determinant({})", args[0].code), SkslType::FLOAT)
        }
        "matrixCompMult" => {
            expect_arity(name, args, 2, span)?;
            let SkslType::Mat(c, r) = args[0].ty else {
                return Err(SkslError::at(span, format!("matrixCompMult() requires matrices, got {}", args[0].ty)));
            };
            if args[1].ty != args[0].ty {
                return Err(SkslError::at(span, "matrixCompMult() requires matching matrix types"));
            }
            helpers.mark_mat_comp_mult(c, r);
            TypedExpr::new(format!("sksl_mcm_{c}x{r}({}, {})", args[0].code, args[1].code), args[0].ty)
        }
        "any" | "all" => {
            expect_arity(name, args, 1, span)?;
            if !matches!(args[0].ty, SkslType::Vec(_, SkslScalar::Bool) | SkslType::Scalar(SkslScalar::Bool)) {
                return Err(SkslError::at(span, format!("{name}() requires bool vector, got {}", args[0].ty)));
            }
            TypedExpr::new(format!("{name}({})", args[0].code), SkslType::BOOL)
        }
        "not" => {
            expect_arity(name, args, 1, span)?;
            if !matches!(args[0].ty, SkslType::Vec(_, SkslScalar::Bool) | SkslType::Scalar(SkslScalar::Bool)) {
                return Err(SkslError::at(span, format!("not() requires bool vector, got {}", args[0].ty)));
            }
            TypedExpr::new(format!("(!({}))", args[0].code), args[0].ty)
        }
        "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "equal" | "notEqual" => {
            expect_arity(name, args, 2, span)?;
            let SkslType::Vec(n, _) = args[0].ty else {
                return Err(SkslError::at(span, format!("{name}() requires vector arguments")));
            };
            if args[1].ty != args[0].ty {
                return Err(SkslError::at(span, format!("{name}() requires matching vector types")));
            }
            let op = match name {
                "lessThan" => "<",
                "lessThanEqual" => "<=",
                "greaterThan" => ">",
                "greaterThanEqual" => ">=",
                "equal" => "==",
                _ => "!=",
            };
            TypedExpr::new(
                format!("(({}) {op} ({}))", args[0].code, args[1].code),
                SkslType::Vec(n, SkslScalar::Bool),
            )
        }
        "unpremul" => {
            expect_arity(name, args, 1, span)?;
            let c = coerce_to(&args[0], SkslType::FLOAT4, span)?;
            helpers.unpremul = true;
            TypedExpr::new(format!("sksl_unpremul({c})"), SkslType::FLOAT4)
        }
        "toLinearSrgb" => {
            expect_arity(name, args, 1, span)?;
            let c = coerce_to(&args[0], SkslType::FLOAT3, span)?;
            helpers.to_linear_srgb = true;
            TypedExpr::new(format!("sksl_to_linear_srgb({c})"), SkslType::FLOAT3)
        }
        "fromLinearSrgb" => {
            expect_arity(name, args, 1, span)?;
            let c = coerce_to(&args[0], SkslType::FLOAT3, span)?;
            helpers.from_linear_srgb = true;
            TypedExpr::new(format!("sksl_from_linear_srgb({c})"), SkslType::FLOAT3)
        }
        _ => return Ok(None),
    };
    Ok(Some(out))
}
