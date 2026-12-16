//! SPIR-V 1.3 storage image format metadata, AST type resolution, runtime-array struct detection,
//! entry-point I/O variable emission, and constant initializers for `var<private>` globals.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use super::calls::parse_vec_ctor;
use super::layout::MAX_COMPOSITE_CONSTITUENTS;
use super::matrix::{OP_CONSTANT_NULL, resolve_array_len};
use super::{
    BI_FRAG_COORD, BI_FRONT_FACING, BI_GLOBAL_INVOCATION_ID, BI_INSTANCE_INDEX, BI_LOCAL_INVOCATION_ID,
    BI_LOCAL_INVOCATION_INDEX, BI_POSITION, BI_VERTEX_INDEX, BI_WORKGROUP_ID, DEC_BUILTIN,
    DEC_FLAT, DEC_INDEX, DEC_LOCATION, OP_CONSTANT_COMPOSITE, OP_DECORATE, OP_TYPE_IMAGE,
    OP_VARIABLE, SC_INPUT, SC_OUTPUT, SpvBuilder, SpvType, push_inst,
};
use crate::wgsl::ast::{AccessMode, BinOp, Expr, Literal, TemplateArg, TypeExpr, UnOp};
use crate::wgsl::check::{
    ConstValue, FieldBinding, Scalar, Type, ValidatedModule, parse_mat_alias, parse_mat_dims,
};
use crate::wgsl::{WgslError, WgslStage};

const MAX_TYPE_DEPTH: usize = 64;
const PRIV_INIT_ERR: &str = "SPIR-V: private variable initializer must be a constant expression";

/// Maps a WGSL storage texture texel format to `(sampled_scalar, spv_image_format, is_extended)`.
///
/// Covers all 13 core SPIR-V `Shader` formats, all extended `StorageImageExtendedFormats`
/// formats (`OpCapability 49`), and `bgra8unorm` (`Unknown = 0`, requiring formatless
/// read/write capabilities based on access mode).
pub(crate) fn storage_format_info(format: &str) -> Result<(Scalar, u32, bool), WgslError> {
    let info = match format {
        // 13 core Shader formats
        "rgba32float" => (Scalar::F32, 1, false),
        "rgba16float" => (Scalar::F32, 2, false),
        "r32float" => (Scalar::F32, 3, false),
        "rgba8unorm" => (Scalar::F32, 4, false),
        "rgba8snorm" => (Scalar::F32, 5, false),
        "rgba32sint" => (Scalar::I32, 21, false),
        "rgba16sint" => (Scalar::I32, 22, false),
        "rgba8sint" => (Scalar::I32, 23, false),
        "r32sint" => (Scalar::I32, 24, false),
        "rgba32uint" => (Scalar::U32, 30, false),
        "rgba16uint" => (Scalar::U32, 31, false),
        "rgba8uint" => (Scalar::U32, 32, false),
        "r32uint" => (Scalar::U32, 33, false),
        // Extended formats requiring StorageImageExtendedFormats (49)
        "rg32float" => (Scalar::F32, 6, true),
        "rg16float" => (Scalar::F32, 7, true),
        "rg11b10ufloat" => (Scalar::F32, 8, true),
        "r16float" => (Scalar::F32, 9, true),
        "rgba16unorm" => (Scalar::F32, 10, true),
        "rgb10a2unorm" => (Scalar::F32, 11, true),
        "rg16unorm" => (Scalar::F32, 12, true),
        "rg8unorm" => (Scalar::F32, 13, true),
        "r16unorm" => (Scalar::F32, 14, true),
        "r8unorm" => (Scalar::F32, 15, true),
        "rgba16snorm" => (Scalar::F32, 16, true),
        "rg16snorm" => (Scalar::F32, 17, true),
        "rg8snorm" => (Scalar::F32, 18, true),
        "r16snorm" => (Scalar::F32, 19, true),
        "r8snorm" => (Scalar::F32, 20, true),
        "rg32sint" => (Scalar::I32, 25, true),
        "rg16sint" => (Scalar::I32, 26, true),
        "rg8sint" => (Scalar::I32, 27, true),
        "r16sint" => (Scalar::I32, 28, true),
        "r8sint" => (Scalar::I32, 29, true),
        "rgb10a2uint" => (Scalar::U32, 34, true),
        "rg32uint" => (Scalar::U32, 35, true),
        "rg16uint" => (Scalar::U32, 36, true),
        "rg8uint" => (Scalar::U32, 37, true),
        "r16uint" => (Scalar::U32, 38, true),
        "r8uint" => (Scalar::U32, 39, true),
        // No dedicated SPIR-V ImageFormat enum for bgra8unorm; emit Unknown (0).
        "bgra8unorm" => (Scalar::F32, 0, false),
        other => {
            return Err(WgslError::msg(format!(
                "SPIR-V: unsupported storage texture format '{other}'"
            )));
        }
    };
    Ok(info)
}

const fn is_extended_storage_format(fmt: u32) -> bool {
    matches!(fmt, 6..=20 | 25..=29 | 34..=39)
}

/// Validates runtime-sized array placement in `var<storage>`; returns `Ok(true)` only for a
/// top-level struct whose trailing field is a direct runtime-sized array of a fixed-size type.
pub(crate) fn validate_storage_runtime_array(
    module: &ValidatedModule,
    ty: &Type,
) -> Result<bool, WgslError> {
    let mut visited = HashSet::new();
    let rt_err = |msg| Err(WgslError::msg(format!("SPIR-V: {msg}")));
    match ty {
        Type::Struct(sn) => {
            let Some((key, sl)) = module.structs().get_key_value(sn.as_str()) else { return Ok(false) };
            let last = sl.fields.len().saturating_sub(1);
            let mut has_trailing = false;
            for (idx, f) in sl.fields.iter().enumerate() {
                let name = &f.name;
                if let Type::Array { elem, len: None, .. } = &f.ty {
                    if idx != last {
                        return rt_err(format!("runtime-sized array field '{key}.{name}' must be last"));
                    }
                    if type_has_runtime_array(module, elem, &mut visited, 0)? {
                        return rt_err(format!("runtime-sized array field '{key}.{name}' has runtime-sized element"));
                    }
                    has_trailing = true;
                } else if type_has_runtime_array(module, &f.ty, &mut visited, 0)? {
                    return rt_err(format!("field '{key}.{name}' cannot nest a runtime-sized array"));
                }
            }
            Ok(has_trailing)
        }
        Type::Array { elem, len: None, .. } => {
            if type_has_runtime_array(module, elem, &mut visited, 0)? {
                return rt_err("runtime-sized array cannot have a runtime-sized element type".into());
            }
            Ok(false)
        }
        other => reject_runtime_array(module, other).map(|()| false),
    }
}

/// Rejects runtime-sized arrays anywhere in `ty`.
pub(crate) fn reject_runtime_array(module: &ValidatedModule, ty: &Type) -> Result<(), WgslError> {
    if type_has_runtime_array(module, ty, &mut HashSet::new(), 0)? {
        return Err(WgslError::msg(
            "SPIR-V: runtime-sized arrays are only valid as top-level or last storage-struct fields",
        ));
    }
    Ok(())
}

fn type_has_runtime_array<'a>(
    module: &'a ValidatedModule,
    ty: &Type,
    visited: &mut HashSet<&'a str>,
    depth: usize,
) -> Result<bool, WgslError> {
    if depth > MAX_TYPE_DEPTH {
        return Err(WgslError::msg("SPIR-V: type nesting exceeded maximum depth"));
    }
    match ty {
        Type::Array { len: None, .. } => Ok(true),
        Type::Array { elem, .. } => type_has_runtime_array(module, elem, visited, depth + 1),
        Type::Struct(sn) => {
            let Some((key, sl)) = module.structs().get_key_value(sn.as_str()) else { return Ok(false) };
            if !visited.insert(key.as_str()) { return Ok(false); }
            for f in &sl.fields {
                if type_has_runtime_array(module, &f.ty, visited, depth + 1)? { return Ok(true); }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// Returns a module-scope `const` value, excluding `override` defaults stored in `module.consts`.
pub(super) fn module_const_only(module: &ValidatedModule, name: &str) -> Option<ConstValue> {
    (!module.overrides.contains_key(name)).then(|| module.const_value(name)).flatten()
}

pub(crate) fn spv_builtin_id(name: &str, stage: WgslStage) -> Option<u32> {
    match name {
        "position" => Some(if stage == WgslStage::Fragment { BI_FRAG_COORD } else { BI_POSITION }),
        "vertex_index" => Some(BI_VERTEX_INDEX),
        "instance_index" => Some(BI_INSTANCE_INDEX),
        "front_facing" => Some(BI_FRONT_FACING),
        "global_invocation_id" => Some(BI_GLOBAL_INVOCATION_ID),
        "local_invocation_id" => Some(BI_LOCAL_INVOCATION_ID),
        "workgroup_id" => Some(BI_WORKGROUP_ID),
        "local_invocation_index" => Some(BI_LOCAL_INVOCATION_INDEX),
        _ => None,
    }
}

pub(crate) fn resolve_ast_type(
    module: &ValidatedModule,
    expr: &TypeExpr,
) -> Result<Type, WgslError> {
    resolve_ast_type_depth(module, expr, 0)
}

fn resolve_ast_type_depth(
    module: &ValidatedModule,
    expr: &TypeExpr,
    depth: usize,
) -> Result<Type, WgslError> {
    if depth > MAX_TYPE_DEPTH {
        return Err(WgslError::msg("SPIR-V: type nesting exceeded maximum depth"));
    }
    match expr {
        TypeExpr::Named(n) => {
            if let Some(a) = module.aliases.get(n) {
                return Ok(a.clone());
            }
            if module.structs().contains_key(n) {
                return Ok(Type::Struct(n.clone()));
            }
            Ok(match n.as_str() {
                "bool" => Type::Scalar(Scalar::Bool),
                "i32" => Type::Scalar(Scalar::I32),
                "u32" => Type::Scalar(Scalar::U32),
                "f32" | "f16" => Type::Scalar(Scalar::F32),
                "vec2f" | "vec2h" => Type::Vec(2, Scalar::F32),
                "vec3f" | "vec3h" => Type::Vec(3, Scalar::F32),
                "vec4f" | "vec4h" => Type::Vec(4, Scalar::F32),
                "vec2u" => Type::Vec(2, Scalar::U32),
                "vec3u" => Type::Vec(3, Scalar::U32),
                "vec4u" => Type::Vec(4, Scalar::U32),
                "vec2i" => Type::Vec(2, Scalar::I32),
                "vec3i" => Type::Vec(3, Scalar::I32),
                "vec4i" => Type::Vec(4, Scalar::I32),
                "sampler" => Type::Sampler,
                "sampler_comparison" => Type::SamplerComparison,
                other => {
                    if let Some((c, r, _)) = parse_mat_alias(other) {
                        Type::Mat(c, r, Scalar::F32)
                    } else {
                        return Err(WgslError::msg(format!("SPIR-V: unknown type '{other}'")));
                    }
                }
            })
        }
        TypeExpr::Template { name, args } => match name.as_str() {
            "vec2" | "vec3" | "vec4" => {
                let n = name.as_bytes()[3] - b'0';
                let s = match args.first() {
                    Some(TemplateArg::Type(t)) => {
                        match resolve_ast_type_depth(module, t, depth + 1)? {
                            Type::Scalar(s) => s,
                            _ => Scalar::F32,
                        }
                    }
                    _ => Scalar::F32,
                };
                Ok(Type::Vec(n, s))
            }
            _ if parse_mat_dims(name).is_some() => {
                let (c, r) = parse_mat_dims(name).unwrap();
                Ok(Type::Mat(c, r, Scalar::F32))
            }
            "array" => {
                let elem = match args.first() {
                    Some(TemplateArg::Type(t)) => resolve_ast_type_depth(module, t, depth + 1)?,
                    _ => Type::Scalar(Scalar::F32),
                };
                let len = resolve_array_len(module, args.get(1))?;
                Ok(Type::Array { elem: Box::new(elem), len, stride: 0 })
            }
            "texture_2d" | "texture_multisampled_2d" | "texture_2d_array" => {
                let s = match args.first() {
                    Some(TemplateArg::Type(t)) => {
                        match resolve_ast_type_depth(module, t, depth + 1)? {
                            Type::Scalar(s) => s,
                            _ => Scalar::F32,
                        }
                    }
                    _ => Scalar::F32,
                };
                Ok(if name == "texture_2d_array" {
                    Type::Texture2dArray(s)
                } else {
                    Type::Texture2d(s)
                })
            }
            "texture_storage_2d" => {
                if args.len() != 2 {
                    return Err(WgslError::msg(
                        "SPIR-V: texture_storage_2d requires (format, access) arguments",
                    ));
                }
                let Some(TemplateArg::Type(TypeExpr::Named(format))) = args.first() else {
                    return Err(WgslError::msg(
                        "SPIR-V: texture_storage_2d requires a texel format name",
                    ));
                };
                let access = match args.get(1) {
                    Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "read" => AccessMode::Read,
                    Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "write" => {
                        AccessMode::Write
                    }
                    Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "read_write" => {
                        AccessMode::ReadWrite
                    }
                    _ => {
                        return Err(WgslError::msg(
                            "SPIR-V: texture_storage_2d access must be 'read', 'write', or 'read_write'",
                        ));
                    }
                };
                Ok(Type::TextureStorage2d { format: format.clone(), access })
            }
            other => Err(WgslError::msg(format!("SPIR-V: unsupported template type '{other}'"))),
        },
    }
}

pub(crate) fn field_binding_is_flat(ty: &Type) -> bool {
    matches!(ty, Type::Scalar(Scalar::I32 | Scalar::U32) | Type::Vec(_, Scalar::I32 | Scalar::U32))
}

pub(crate) fn emit_io_var(
    b: &mut SpvBuilder<'_>,
    sc: u32,
    ty: &Type,
    binding: &FieldBinding,
    stage: WgslStage,
) -> Result<u32, WgslError> {
    let spv_ty = b.spv_type_for(ty, false)?;
    let ptr_ty = b.intern_type(SpvType::Ptr(sc, Box::new(spv_ty)))?;
    let var_id = b.alloc_id();
    push_inst(&mut b.types_consts, OP_VARIABLE, &[ptr_ty, var_id, sc]);
    match binding {
        FieldBinding::Builtin(name) => {
            let bi = spv_builtin_id(name, stage)
                .ok_or_else(|| WgslError::msg(format!("SPIR-V: unsupported builtin '{name}'")))?;
            push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_BUILTIN, bi]);
        }
        FieldBinding::Location { location, blend_src } => {
            push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_LOCATION, *location]);
            if let Some(idx) = blend_src {
                if stage != WgslStage::Fragment || sc != SC_OUTPUT {
                    return Err(WgslError::msg("SPIR-V: @blend_src is only valid on fragment outputs"));
                }
                if *idx > 1 {
                    return Err(WgslError::msg(format!("SPIR-V: @blend_src index {idx} must be 0 or 1")));
                }
                push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_INDEX, *idx]);
            }
            if sc == SC_INPUT && stage == WgslStage::Fragment && field_binding_is_flat(ty) {
                push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_FLAT]);
            }
        }
    }
    Ok(var_id)
}

fn can_const_null(module: &ValidatedModule, ty: &Type, depth: usize) -> bool {
    if depth > MAX_TYPE_DEPTH {
        return false;
    }
    match ty {
        Type::Scalar(_) | Type::Vec(..) | Type::Mat(..) => true,
        Type::Array { elem, len: Some(n), .. } => *n > 0 && can_const_null(module, elem, depth + 1),
        Type::Struct(sn) => module.struct_layout(sn).is_some_and(|sl| {
            !sl.fields.is_empty() && sl.fields.iter().all(|f| can_const_null(module, &f.ty, depth + 1))
        }),
        _ => false,
    }
}

fn resolve_mat_ctor_dims(module: &ValidatedModule, callee: &str) -> Option<(u8, u8)> {
    parse_mat_alias(callee)
        .map(|(c, r, _)| (c, r))
        .or_else(|| parse_mat_dims(callee))
        .or_else(|| match module.aliases.get(callee) {
            Some(Type::Mat(c, r, _)) => Some((*c, *r)),
            _ => None,
        })
}

fn check_not_override(module: &ValidatedModule, name: &str) -> Result<(), WgslError> {
    if module.overrides.contains_key(name) {
        return Err(WgslError::msg(format!("SPIR-V: override '{name}' cannot be used in private initializer")));
    }
    Ok(())
}

fn eval_named_const(module: &ValidatedModule, name: &str, depth: usize) -> Result<ConstValue, WgslError> {
    check_not_override(module, name)?;
    if let Some(decl) = module.ast.consts.iter().find(|c| c.name == name) {
        let ann = decl.ty.as_ref().map(|t| resolve_ast_type_depth(module, t, depth + 1)).transpose()?;
        let val = eval_scalar_const(module, &decl.init, depth + 1)?;
        return Ok(match ann {
            Some(Type::Scalar(Scalar::F32 | Scalar::F16)) => val.as_f32().map_or(val, ConstValue::F32),
            Some(Type::Scalar(Scalar::U32)) => val.as_u32().map_or(val, ConstValue::U32),
            Some(Type::Scalar(Scalar::I32)) => val.as_i32().map_or(val, ConstValue::I32),
            _ => val,
        });
    }
    module.const_value(name).ok_or_else(|| {
        WgslError::msg(format!("SPIR-V: non-constant identifier '{name}' in private variable initializer"))
    })
}

fn eval_scalar_const(
    module: &ValidatedModule,
    expr: &Expr,
    depth: usize,
) -> Result<ConstValue, WgslError> {
    if depth > MAX_TYPE_DEPTH {
        return Err(WgslError::msg(
            "SPIR-V: private variable initializer exceeded maximum resolution depth",
        ));
    }
    match expr {
        Expr::Lit(Literal::Bool(b)) => Ok(ConstValue::Bool(*b)),
        Expr::Lit(Literal::Int(v, Some('u'))) => u32::try_from(*v)
            .map(ConstValue::U32)
            .map_err(|_| WgslError::msg("SPIR-V: u32 constant literal out of range")),
        Expr::Lit(Literal::Int(v, Some('i'))) => i32::try_from(*v)
            .map(ConstValue::I32)
            .map_err(|_| WgslError::msg("SPIR-V: i32 constant literal out of range")),
        Expr::Lit(Literal::Int(v, _)) => Ok(ConstValue::AbstractInt(*v)),
        Expr::Lit(Literal::Float(v, Some('f' | 'h'))) => Ok(ConstValue::F32(*v as f32)),
        Expr::Lit(Literal::Float(v, _)) => Ok(ConstValue::AbstractFloat(*v)),
        Expr::Ident(name) => eval_named_const(module, name, depth),
        Expr::Unary { op, expr } => {
            let v = eval_scalar_const(module, expr, depth + 1)?;
            match (op, v) {
                (UnOp::Neg, ConstValue::F32(x)) => Ok(ConstValue::F32(-x)),
                (UnOp::Neg, ConstValue::AbstractFloat(x)) => Ok(ConstValue::AbstractFloat(-x)),
                (UnOp::Neg, ConstValue::I32(x)) => x
                    .checked_neg()
                    .map(ConstValue::I32)
                    .ok_or_else(|| WgslError::msg("SPIR-V: i32 constant negation overflow")),
                (UnOp::Neg, ConstValue::AbstractInt(x)) => x
                    .checked_neg()
                    .map(ConstValue::AbstractInt)
                    .ok_or_else(|| WgslError::msg("SPIR-V: integer constant negation overflow")),
                (UnOp::Not, ConstValue::Bool(b)) => Ok(ConstValue::Bool(!b)),
                (UnOp::BitNot, ConstValue::U32(x)) => Ok(ConstValue::U32(!x)),
                (UnOp::BitNot, ConstValue::I32(x)) => Ok(ConstValue::I32(!x)),
                (UnOp::BitNot, ConstValue::AbstractInt(x)) => Ok(ConstValue::AbstractInt(!x)),
                _ => Err(WgslError::msg(PRIV_INIT_ERR)),
            }
        }
        Expr::Binary { op, left, right } => {
            let l = eval_scalar_const(module, left, depth + 1)?;
            let r = eval_scalar_const(module, right, depth + 1)?;
            eval_bin_const(*op, l, r)
        }
        Expr::Call { callee, args, .. } if args.is_empty() => match callee.as_str() {
            "u32" => Ok(ConstValue::U32(0)),
            "i32" => Ok(ConstValue::I32(0)),
            "f32" | "f16" => Ok(ConstValue::F32(0.0)),
            "bool" => Ok(ConstValue::Bool(false)),
            _ => Err(WgslError::msg(PRIV_INIT_ERR)),
        },
        Expr::Call { callee, args, .. } if args.len() == 1 => {
            let v = eval_scalar_const(module, &args[0], depth + 1)?;
            let converted = match callee.as_str() {
                "u32" => v.as_u32().map(ConstValue::U32),
                "i32" => v.as_i32().map(ConstValue::I32),
                "f32" | "f16" => match v {
                    ConstValue::U32(x) => Some(ConstValue::F32(x as f32)),
                    ConstValue::I32(x) => Some(ConstValue::F32(x as f32)),
                    other => other.as_f32().map(ConstValue::F32),
                },
                "bool" => Some(ConstValue::Bool(match v {
                    ConstValue::Bool(b) => b,
                    ConstValue::U32(x) => x != 0,
                    ConstValue::I32(x) => x != 0,
                    ConstValue::F32(x) => x != 0.0,
                    ConstValue::AbstractInt(x) => x != 0,
                    ConstValue::AbstractFloat(x) => x != 0.0,
                })),
                _ => None,
            };
            converted.ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))
        }
        _ => Err(WgslError::msg(PRIV_INIT_ERR)),
    }
}

fn eval_bin_const(op: BinOp, l: ConstValue, r: ConstValue) -> Result<ConstValue, WgslError> {
    if matches!(op, BinOp::LogAnd | BinOp::LogOr) {
        let (ConstValue::Bool(a), ConstValue::Bool(b)) = (l, r) else {
            return Err(WgslError::msg(PRIV_INIT_ERR));
        };
        return Ok(ConstValue::Bool(if op == BinOp::LogAnd { a && b } else { a || b }));
    }
    if matches!(l, ConstValue::F32(_)) || matches!(r, ConstValue::F32(_)) {
        let a = l.as_f32().ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?;
        let b = r.as_f32().ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?;
        return Ok(ConstValue::F32(match op {
            BinOp::Add => a + b,
            BinOp::Sub => a - b,
            BinOp::Mul => a * b,
            BinOp::Div => a / b,
            _ => return Err(WgslError::msg(PRIV_INIT_ERR)),
        }));
    }
    if matches!(l, ConstValue::AbstractFloat(_)) || matches!(r, ConstValue::AbstractFloat(_)) {
        let to_f64 = |cv| match cv {
            ConstValue::AbstractFloat(v) => Ok(v),
            ConstValue::AbstractInt(v) => Ok(v as f64),
            _ => Err(WgslError::msg(PRIV_INIT_ERR)),
        };
        let (a, b) = (to_f64(l)?, to_f64(r)?);
        return Ok(ConstValue::AbstractFloat(match op {
            BinOp::Add => a + b,
            BinOp::Sub => a - b,
            BinOp::Mul => a * b,
            BinOp::Div => a / b,
            _ => return Err(WgslError::msg(PRIV_INIT_ERR)),
        }));
    }
    let to_i64 = |cv| match cv {
        ConstValue::U32(x) => Ok(i64::from(x)),
        ConstValue::I32(x) => Ok(i64::from(x)),
        ConstValue::AbstractInt(x) => Ok(x),
        _ => Err(WgslError::msg(PRIV_INIT_ERR)),
    };
    let (a, b) = (to_i64(l)?, to_i64(r)?);
    let is_shift = matches!(op, BinOp::Shl | BinOp::Shr);
    let is_u32 = matches!(l, ConstValue::U32(_)) || (!is_shift && matches!(r, ConstValue::U32(_)));
    let is_i32 = !is_u32
        && (matches!(l, ConstValue::I32(_)) || (!is_shift && matches!(r, ConstValue::I32(_))));
    let max_shift: u32 = if is_u32 || is_i32 { 32 } else { 64 };
    let out = match op {
        BinOp::Add => a.checked_add(b),
        BinOp::Sub => a.checked_sub(b),
        BinOp::Mul => a.checked_mul(b),
        BinOp::Div => a.checked_div(b),
        BinOp::Mod if is_i32 && a == i64::from(i32::MIN) && b == -1 => None,
        BinOp::Mod => a.checked_rem(b),
        BinOp::Shl => u32::try_from(b)
            .ok()
            .filter(|&s| s < max_shift)
            .and_then(|s| a.checked_shl(s).filter(|&v| v.checked_shr(s) == Some(a))),
        BinOp::Shr => u32::try_from(b).ok().filter(|&s| s < max_shift).and_then(|s| a.checked_shr(s)),
        BinOp::BitAnd => Some(a & b),
        BinOp::BitOr => Some(a | b),
        BinOp::BitXor => Some(a ^ b),
        _ => None,
    }
    .ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?;
    if is_u32 {
        u32::try_from(out).map(ConstValue::U32).map_err(|_| WgslError::msg(PRIV_INIT_ERR))
    } else if is_i32 {
        i32::try_from(out).map(ConstValue::I32).map_err(|_| WgslError::msg(PRIV_INIT_ERR))
    } else {
        Ok(ConstValue::AbstractInt(out))
    }
}

impl<'a> SpvBuilder<'a> {
    pub(super) fn intern_storage_image_2d(&mut self, s: Scalar, fmt: u32) -> Result<u32, WgslError> {
        if is_extended_storage_format(fmt) {
            self.need_storage_ext_formats = true;
        }
        let elem = self.intern_type(match s {
            Scalar::I32 => SpvType::I32,
            Scalar::U32 => SpvType::U32,
            _ => SpvType::F32,
        })?;
        let id = self.alloc_id();
        // Dim=2D(1), Depth=0, Arrayed=0, MS=0, Sampled=2(storage), Format=fmt
        push_inst(&mut self.types_consts, OP_TYPE_IMAGE, &[id, elem, 1, 0, 0, 0, 2, fmt]);
        Ok(id)
    }

    fn intern_const_scalar(&mut self, s: Scalar, cv: ConstValue) -> Result<u32, WgslError> {
        match s {
            Scalar::Bool => {
                let v = cv.as_bool().ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?;
                self.intern_const_bool(v)
            }
            Scalar::U32 => {
                let v = cv.as_u32().ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?;
                self.intern_const_u32(v)
            }
            Scalar::I32 => {
                let v = cv.as_i32().ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?;
                self.intern_const_i32(v)
            }
            Scalar::F32 | Scalar::F16 => {
                let v = cv.as_f32().ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?;
                self.intern_const_f32(v)
            }
        }
    }

    fn intern_const_zero_scalar(&mut self, s: Scalar) -> Result<u32, WgslError> {
        match s {
            Scalar::Bool => self.intern_const_bool(false),
            Scalar::U32 => self.intern_const_u32(0),
            Scalar::I32 => self.intern_const_i32(0),
            Scalar::F32 | Scalar::F16 => self.intern_const_f32(0.0),
        }
    }

    fn intern_const_null(&mut self, ty: &Type) -> Result<u32, WgslError> {
        if !can_const_null(self.module, ty, 0) {
            return Err(WgslError::msg(format!("SPIR-V: cannot zero-init {ty:?}")));
        }
        let tid = self.intern_type(self.spv_type_for(ty, false)?)?;
        let id = self.alloc_id();
        push_inst(&mut self.types_consts, OP_CONSTANT_NULL, &[tid, id]);
        Ok(id)
    }

    fn push_const_composite(&mut self, ty: &Type, elems: &[u32]) -> Result<u32, WgslError> {
        if elems.len() > MAX_COMPOSITE_CONSTITUENTS as usize {
            return Err(WgslError::msg(
                "SPIR-V: constant composite exceeded maximum constituent count",
            ));
        }
        let tid = self.intern_type(self.spv_type_for(ty, false)?)?;
        let id = self.alloc_id();
        let mut words = Vec::with_capacity(2 + elems.len());
        words.push(tid);
        words.push(id);
        words.extend_from_slice(elems);
        push_inst(&mut self.types_consts, OP_CONSTANT_COMPOSITE, &words);
        Ok(id)
    }

    fn collect_vec_const_elems(
        &mut self,
        s: Scalar,
        args: &[Expr],
        out: &mut Vec<u32>,
        depth: usize,
    ) -> Result<(), WgslError> {
        if depth > MAX_TYPE_DEPTH {
            return Err(WgslError::msg(
                "SPIR-V: private variable initializer exceeded maximum resolution depth",
            ));
        }
        let module = self.module;
        for arg in args {
            match arg {
                Expr::Ident(name) => {
                    check_not_override(module, name)?;
                    if module.const_value(name).is_some() {
                        let cv = eval_named_const(module, name, depth)?;
                        out.push(self.intern_const_scalar(s, cv)?);
                    } else if let Some(decl) = module.ast.consts.iter().find(|c| c.name == *name) {
                        self.collect_vec_const_elems(
                            s,
                            std::slice::from_ref(&decl.init),
                            out,
                            depth + 1,
                        )?;
                    } else {
                        return Err(WgslError::msg(PRIV_INIT_ERR));
                    }
                }
                Expr::Call { callee, template_args, args: inner }
                    if parse_vec_ctor(callee, template_args, module).is_some() =>
                {
                    let (m, _) = parse_vec_ctor(callee, template_args, module).unwrap();
                    if inner.is_empty() {
                        let z = self.intern_const_zero_scalar(s)?;
                        out.extend(std::iter::repeat_n(z, usize::from(m)));
                    } else if inner.len() == 1
                        && let Ok(cv) = eval_scalar_const(module, &inner[0], depth + 1)
                    {
                        let sid = self.intern_const_scalar(s, cv)?;
                        out.extend(std::iter::repeat_n(sid, usize::from(m)));
                    } else {
                        let before = out.len();
                        self.collect_vec_const_elems(s, inner, out, depth + 1)?;
                        if out.len() - before != usize::from(m) {
                            return Err(WgslError::msg(PRIV_INIT_ERR));
                        }
                    }
                }
                other => {
                    let cv = eval_scalar_const(module, other, depth + 1)?;
                    out.push(self.intern_const_scalar(s, cv)?);
                }
            }
        }
        Ok(())
    }

    pub(super) fn emit_private_const_init(
        &mut self,
        ty: &Type,
        expr: &Expr,
        depth: usize,
    ) -> Result<u32, WgslError> {
        if depth > MAX_TYPE_DEPTH {
            return Err(WgslError::msg(
                "SPIR-V: private variable initializer exceeded maximum resolution depth",
            ));
        }
        if let Type::Scalar(s) = ty {
            let cv = eval_scalar_const(self.module, expr, depth)?;
            return self.intern_const_scalar(*s, cv);
        }
        let module = self.module;
        if let Expr::Ident(name) = expr {
            check_not_override(module, name)?;
            let Some(decl) = module.ast.consts.iter().find(|c| c.name == *name) else {
                return Err(WgslError::msg(format!(
                    "SPIR-V: non-constant identifier '{name}' in private variable initializer"
                )));
            };
            return self.emit_private_const_init(ty, &decl.init, depth + 1);
        }
        let Expr::Call { callee, template_args, args } = expr else {
            return Err(WgslError::msg(PRIV_INIT_ERR));
        };
        match ty {
            Type::Vec(n, s) => {
                if !matches!(parse_vec_ctor(callee, template_args, module), Some((vn, _)) if vn == *n)
                {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                if args.is_empty() {
                    return self.intern_const_null(ty);
                }
                if args.len() == 1
                    && let Ok(cv) = eval_scalar_const(module, &args[0], depth + 1)
                {
                    let sid = self.intern_const_scalar(*s, cv)?;
                    return self.push_const_composite(ty, &vec![sid; usize::from(*n)]);
                }
                let mut elems = Vec::with_capacity(usize::from(*n));
                self.collect_vec_const_elems(*s, args, &mut elems, depth + 1)?;
                if elems.len() != usize::from(*n) {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                self.push_const_composite(ty, &elems)
            }
            Type::Mat(c, r, s) => {
                if resolve_mat_ctor_dims(module, callee) != Some((*c, *r)) {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                if args.is_empty() {
                    return self.intern_const_null(ty);
                }
                let col_ty = Type::Vec(*r, *s);
                let mut cols = Vec::with_capacity(usize::from(*c));
                if args.len() == usize::from(*c) {
                    for a in args {
                        cols.push(self.emit_private_const_init(&col_ty, a, depth + 1)?);
                    }
                } else if args.len() == usize::from(*c) * usize::from(*r) {
                    let scalar_ty = Type::Scalar(*s);
                    for chunk in args.chunks_exact(usize::from(*r)) {
                        let mut col_elems = Vec::with_capacity(usize::from(*r));
                        for a in chunk {
                            col_elems.push(self.emit_private_const_init(
                                &scalar_ty,
                                a,
                                depth + 1,
                            )?);
                        }
                        cols.push(self.push_const_composite(&col_ty, &col_elems)?);
                    }
                } else {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                self.push_const_composite(ty, &cols)
            }
            Type::Array { elem, len: Some(n), .. } => {
                if callee != "array"
                    && !matches!(module.aliases.get(callee), Some(Type::Array { .. }))
                {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                if args.is_empty() {
                    return self.intern_const_null(ty);
                }
                if args.len() != *n as usize {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                let mut ids = Vec::with_capacity(args.len());
                for a in args {
                    ids.push(self.emit_private_const_init(elem, a, depth + 1)?);
                }
                self.push_const_composite(ty, &ids)
            }
            Type::Struct(sn) => {
                if callee != sn
                    && !matches!(module.aliases.get(callee), Some(Type::Struct(a)) if a == sn)
                {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                if args.is_empty() {
                    return self.intern_const_null(ty);
                }
                let sl = module
                    .struct_layout(sn)
                    .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
                if args.len() != sl.fields.len() {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                let mut ids = Vec::with_capacity(args.len());
                for (a, fl) in args.iter().zip(&sl.fields) {
                    ids.push(self.emit_private_const_init(&fl.ty, a, depth + 1)?);
                }
                self.push_const_composite(ty, &ids)
            }
            _ => Err(WgslError::msg(PRIV_INIT_ERR)),
        }
    }
}
