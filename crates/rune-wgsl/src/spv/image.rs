//! SPIR-V 1.3 AST type resolution, runtime-array struct detection, entry-point I/O variable
//! emission, and constant initializers for `var<private>` globals.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::calls::parse_vec_ctor;
use super::f16::{round_cv_f16, round_cv_f16_bits, round_to_f16};
use super::layout::{MAX_COMPOSITE_CONSTITUENTS, try_push_inst_parts};
use super::matrix::{OP_CONSTANT_NULL, can_zero_init, resolve_array_len};
use super::{OP_CONSTANT_COMPOSITE, SpvBuilder, ptr_wg, push_inst};
use crate::WgslError;
use crate::ast::{AccessMode, BinOp, ConstDecl, Expr, Literal, TemplateArg, TypeExpr, UnOp};
use crate::check::{
    ConstValue, Scalar, Type, ValidatedModule, parse_mat_alias, parse_mat_dims,
};

const MAX_TYPE_DEPTH: usize = 64;
const PRIV_INIT_ERR: &str = "SPIR-V: private variable initializer must be a constant expression";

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
                "texture_depth_2d" | "texture_depth_2d_array" | "texture_depth_multisampled_2d" => {
                    Type::TextureDepth2d
                }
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
            "texture_2d"
            | "texture_multisampled_2d"
            | "texture_2d_array"
            | "texture_3d"
            | "texture_cube" => {
                let s = match args.first() {
                    Some(TemplateArg::Type(t)) => {
                        match resolve_ast_type_depth(module, t, depth + 1)? {
                            Type::Scalar(s) => s,
                            _ => Scalar::F32,
                        }
                    }
                    _ => Scalar::F32,
                };
                Ok(match name.as_str() {
                    "texture_2d_array" => Type::Texture2dArray(s),
                    "texture_3d" => Type::Texture3d(s),
                    "texture_cube" => Type::TextureCube(s),
                    _ => Type::Texture2d(s),
                })
            }
            "texture_storage_2d" | "texture_storage_2d_array" | "texture_storage_3d" => {
                if args.len() != 2 {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: {name} requires (format, access) arguments"
                    )));
                }
                let Some(TemplateArg::Type(TypeExpr::Named(format))) = args.first() else {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: {name} requires a texel format name"
                    )));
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
                        return Err(WgslError::msg(format!(
                            "SPIR-V: {name} access must be 'read', 'write', or 'read_write'"
                        )));
                    }
                };
                Ok(Type::TextureStorage2d { format: format.clone(), access })
            }
            "atomic" => {
                ptr_wg::resolve_atomic_ast_type(args, |t| resolve_ast_type_depth(module, t, depth + 1))
            }
            "ptr" => ptr_wg::resolve_ptr_type(args, |t| resolve_ast_type_depth(module, t, depth + 1)),
            other => Err(WgslError::msg(format!("SPIR-V: unsupported template type '{other}'"))),
        },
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



#[derive(Default)]
pub(super) struct PrivConstCtx<'a> {
    memo: HashMap<&'a str, ConstValue>,
    init_memo: HashMap<(Type, &'a str), u32>,
    vec_memo: HashMap<(Scalar, &'a str), Vec<u32>>,
    composites: HashMap<(u32, Vec<u32>), u32>,
    decls: Option<HashMap<&'a str, &'a ConstDecl>>,
}

impl<'a> PrivConstCtx<'a> {
    fn decl(&mut self, module: &'a ValidatedModule, name: &str) -> Option<&'a ConstDecl> {
        self.decls
            .get_or_insert_with(|| module.ast.consts.iter().map(|c| (c.name.as_str(), c)).collect())
            .get(name)
            .copied()
    }
}

fn eval_named_const<'a>(
    module: &'a ValidatedModule,
    name: &str,
    depth: usize,
    ctx: &mut PrivConstCtx<'a>,
) -> Result<ConstValue, WgslError> {
    if let Some(&cached) = ctx.memo.get(name) {
        return Ok(cached);
    }
    check_not_override(module, name)?;
    if let Some(decl) = ctx.decl(module, name) {
        let ann = decl
            .ty
            .as_ref()
            .map(|t| match t {
                TypeExpr::Named(n) if n == "f16" && !module.aliases.contains_key(n) => {
                    Ok(Type::Scalar(Scalar::F16))
                }
                _ => resolve_ast_type_depth(module, t, depth + 1),
            })
            .transpose()?;
        let val = eval_scalar_const(module, &decl.init, depth + 1, ctx)?;
        let out = match ann {
            Some(Type::Scalar(Scalar::F16)) => round_cv_f16(val).map_or(val, ConstValue::F32),
            Some(Type::Scalar(Scalar::F32)) => val.as_f32().map_or(val, ConstValue::F32),
            Some(Type::Scalar(Scalar::U32)) => val.as_u32().map_or(val, ConstValue::U32),
            Some(Type::Scalar(Scalar::I32)) => val.as_i32().map_or(val, ConstValue::I32),
            _ => val,
        };
        ctx.memo.insert(decl.name.as_str(), out);
        return Ok(out);
    }
    module.const_value(name).ok_or_else(|| {
        WgslError::msg(format!("SPIR-V: non-constant identifier '{name}' in private variable initializer"))
    })
}

fn eval_scalar_const<'a>(
    module: &'a ValidatedModule,
    expr: &Expr,
    depth: usize,
    ctx: &mut PrivConstCtx<'a>,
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
        Expr::Lit(Literal::Float(v, Some('f'))) => Ok(ConstValue::F32(*v as f32)),
        Expr::Lit(Literal::Float(v, Some('h'))) => Ok(ConstValue::F32(round_to_f16(*v))),
        Expr::Lit(Literal::Float(v, _)) => Ok(ConstValue::AbstractFloat(*v)),
        Expr::Ident(name) => eval_named_const(module, name, depth, ctx),
        Expr::Unary { op, expr } => {
            let v = eval_scalar_const(module, expr, depth + 1, ctx)?;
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
            let l = eval_scalar_const(module, left, depth + 1, ctx)?;
            let r = eval_scalar_const(module, right, depth + 1, ctx)?;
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
            let v = eval_scalar_const(module, &args[0], depth + 1, ctx)?;
            let converted = match callee.as_str() {
                "u32" => v.as_u32().map(ConstValue::U32),
                "i32" => v.as_i32().map(ConstValue::I32),
                "f32" => match v {
                    ConstValue::U32(x) => Some(ConstValue::F32(x as f32)),
                    ConstValue::I32(x) => Some(ConstValue::F32(x as f32)),
                    other => other.as_f32().map(ConstValue::F32),
                },
                "f16" => match v {
                    ConstValue::U32(x) => Some(ConstValue::F32(round_to_f16(f64::from(x)))),
                    ConstValue::I32(x) => Some(ConstValue::F32(round_to_f16(f64::from(x)))),
                    other => round_cv_f16(other).map(ConstValue::F32),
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
    fn intern_const_scalar(&mut self, s: Scalar, cv: ConstValue) -> Result<u32, WgslError> {
        match s {
            Scalar::Bool => self.intern_const_bool(cv.as_bool().ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?),
            Scalar::U32 => self.intern_const_u32(cv.as_u32().ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?),
            Scalar::I32 => self.intern_const_i32(cv.as_i32().ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?),
            Scalar::F32 => self.intern_const_f32(cv.as_f32().ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?),
            Scalar::F16 if self.native_f16() => {
                let bits = round_cv_f16_bits(cv).ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?;
                self.intern_const_f16_bits(bits)
            }
            Scalar::F16 => self.intern_const_f32(round_cv_f16(cv).ok_or_else(|| WgslError::msg(PRIV_INIT_ERR))?),
        }
    }

    fn intern_const_zero_scalar(&mut self, s: Scalar) -> Result<u32, WgslError> {
        match s {
            Scalar::Bool => self.intern_const_bool(false),
            Scalar::U32 => self.intern_const_u32(0),
            Scalar::I32 => self.intern_const_i32(0),
            Scalar::F16 if self.native_f16() => self.intern_const_f16_bits(0),
            Scalar::F32 | Scalar::F16 => self.intern_const_f32(0.0),
        }
    }

    fn intern_const_null(&mut self, ty: &Type) -> Result<u32, WgslError> {
        if !can_zero_init(self.module, ty) {
            return Err(WgslError::msg(format!("SPIR-V: cannot zero-init {ty:?}")));
        }
        let tid = self.intern_type(self.spv_type_for(ty, false)?)?;
        let id = self.alloc_id();
        push_inst(&mut self.types_consts, OP_CONSTANT_NULL, &[tid, id]);
        Ok(id)
    }

    fn push_const_composite(
        &mut self,
        ty: &Type,
        elems: &[u32],
        ctx: &mut PrivConstCtx<'a>,
    ) -> Result<u32, WgslError> {
        if elems.len() > MAX_COMPOSITE_CONSTITUENTS as usize {
            return Err(WgslError::msg(
                "SPIR-V: constant composite exceeded maximum constituent count",
            ));
        }
        let tid = self.intern_type(self.spv_type_for(ty, false)?)?;
        let key = (tid, elems.to_vec());
        if let Some(&id) = ctx.composites.get(&key) {
            return Ok(id);
        }
        let id = self.alloc_id();
        try_push_inst_parts(&mut self.types_consts, OP_CONSTANT_COMPOSITE, &[tid, id], elems)?;
        ctx.composites.insert(key, id);
        Ok(id)
    }

    fn collect_vec_const_elems(
        &mut self,
        s: Scalar,
        args: &[Expr],
        out: &mut Vec<u32>,
        depth: usize,
        ctx: &mut PrivConstCtx<'a>,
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
                        let cv = eval_named_const(module, name, depth, ctx)?;
                        out.push(self.intern_const_scalar(s, cv)?);
                    } else if let Some(decl) = ctx.decl(module, name) {
                        let key = (s, decl.name.as_str());
                        if let Some(cached) = ctx.vec_memo.get(&key) {
                            out.extend_from_slice(cached);
                        } else {
                            let before = out.len();
                            self.collect_vec_const_elems(s, std::slice::from_ref(&decl.init), out, depth + 1, ctx)?;
                            ctx.vec_memo.insert(key, out[before..].to_vec());
                        }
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
                        && let Ok(cv) = eval_scalar_const(module, &inner[0], depth + 1, ctx)
                    {
                        let sid = self.intern_const_scalar(s, cv)?;
                        out.extend(std::iter::repeat_n(sid, usize::from(m)));
                    } else {
                        let before = out.len();
                        self.collect_vec_const_elems(s, inner, out, depth + 1, ctx)?;
                        if out.len() - before != usize::from(m) {
                            return Err(WgslError::msg(PRIV_INIT_ERR));
                        }
                    }
                }
                other => {
                    let cv = eval_scalar_const(module, other, depth + 1, ctx)?;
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
        ctx: &mut PrivConstCtx<'a>,
    ) -> Result<u32, WgslError> {
        if depth > MAX_TYPE_DEPTH {
            return Err(WgslError::msg(
                "SPIR-V: private variable initializer exceeded maximum resolution depth",
            ));
        }
        if let Type::Scalar(s) = ty {
            let cv = eval_scalar_const(self.module, expr, depth, ctx)?;
            return self.intern_const_scalar(*s, cv);
        }
        let module = self.module;
        if let Expr::Ident(name) = expr {
            check_not_override(module, name)?;
            let Some(decl) = ctx.decl(module, name) else {
                return Err(WgslError::msg(format!(
                    "SPIR-V: non-constant identifier '{name}' in private variable initializer"
                )));
            };
            let key = (ty.clone(), decl.name.as_str());
            if let Some(&id) = ctx.init_memo.get(&key) {
                return Ok(id);
            }
            let id = self.emit_private_const_init(ty, &decl.init, depth + 1, ctx)?;
            ctx.init_memo.insert(key, id);
            return Ok(id);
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
                    && let Ok(cv) = eval_scalar_const(module, &args[0], depth + 1, ctx)
                {
                    let sid = self.intern_const_scalar(*s, cv)?;
                    let splat = [sid; 4];
                    return self.push_const_composite(ty, &splat[..usize::from(*n)], ctx);
                }
                let mut elems = Vec::with_capacity(usize::from(*n));
                self.collect_vec_const_elems(*s, args, &mut elems, depth + 1, ctx)?;
                if elems.len() != usize::from(*n) {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                self.push_const_composite(ty, &elems, ctx)
            }
            Type::Mat(c, r, s) => {
                if resolve_mat_ctor_dims(module, callee) != Some((*c, *r)) {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                if args.is_empty() {
                    return self.intern_const_null(ty);
                }
                let col_ty = Type::Vec(*r, *s);
                let (nc, nr) = (usize::from(*c), usize::from(*r));
                let mut cols = [0u32; 4];
                if args.len() == nc {
                    for (slot, a) in cols[..nc].iter_mut().zip(args) {
                        *slot = self.emit_private_const_init(&col_ty, a, depth + 1, ctx)?;
                    }
                } else if args.len() == nc * nr {
                    let scalar_ty = Type::Scalar(*s);
                    for (slot, chunk) in cols[..nc].iter_mut().zip(args.chunks_exact(nr)) {
                        let mut col_elems = [0u32; 4];
                        for (eslot, a) in col_elems[..nr].iter_mut().zip(chunk) {
                            *eslot = self.emit_private_const_init(&scalar_ty, a, depth + 1, ctx)?;
                        }
                        *slot = self.push_const_composite(&col_ty, &col_elems[..nr], ctx)?;
                    }
                } else {
                    return Err(WgslError::msg(PRIV_INIT_ERR));
                }
                self.push_const_composite(ty, &cols[..nc], ctx)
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
                    ids.push(self.emit_private_const_init(elem, a, depth + 1, ctx)?);
                }
                self.push_const_composite(ty, &ids, ctx)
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
                    ids.push(self.emit_private_const_init(&fl.ty, a, depth + 1, ctx)?);
                }
                self.push_const_composite(ty, &ids, ctx)
            }
            _ => Err(WgslError::msg(PRIV_INIT_ERR)),
        }
    }
}
