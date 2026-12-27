//! MSL lowering for untyped `vecN` constructor inference, `texture_external` and
//! `textureSampleBaseClampToEdge`, `_mslBufferSizes` / `arrayLength`, and `var<workgroup>` sizing
//! and zero-initialization.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt::Write as _;

use super::bindings::{alloc_helper_name, collect_module_names};
use super::bit_builtins::MslBitHelperNames;
use super::helper_scope::Indent;
use super::helpers::{
    MSL_I32_MIN, bin_op_str, format_msl_float, infer_msl_elem_type, msl_ident, msl_scalar,
};
use super::ptr_ident::{emit_angle_conv, emit_fmod_binary};
use super::MslWriter;
use crate::ast::*;
use crate::check::{
    ConstValue, Scalar, Type, ValidatedModule, parse_mat_alias, parse_mat_dims,
};

/// Tracked storage runtime-sized array pointer alias: `(binding_idx, byte_offset, msl_elem_ty)`.
pub(super) type RtaAlias = (usize, u32, String);

/// Collision-free identifiers for synthesized module-scope MSL types, parameters, and helpers.
pub(super) struct MslHelperNames {
    used: HashSet<String>,
    pub(super) mat_mul_assign: String,
    pub(super) fmod_assign: String,
    pub(super) tex_dims2: String,
    pub(super) tex_dims3: String,
    pub(super) ext_transfer: String,
    pub(super) ext_params: String,
    pub(super) ext_convert: String,
    pub(super) ext_dims: String,
    pub(super) ext_sample: String,
    pub(super) ext_load: String,
    pub(super) sample2d_clamp: String,
    pub(super) sizes_struct: String,
    pub(super) sizes_param: String,
    pub(super) bit: MslBitHelperNames,
}

impl MslHelperNames {
    pub(super) fn allocate(
        module: &ValidatedModule,
        top_names: &HashSet<String>,
        calls_sign: bool,
    ) -> (Self, bool) {
        let (mut used, calls_sign) = collect_module_names(module, top_names, calls_sign);
        let mat_mul_assign = alloc_helper_name(&mut used, "_rune_mat_mul_assign");
        let fmod_assign = alloc_helper_name(&mut used, "_rune_fmod_assign");
        let tex_dims2 = alloc_helper_name(&mut used, "_rune_tex_dims2");
        let tex_dims3 = alloc_helper_name(&mut used, "_rune_tex_dims3");
        let ext_transfer = alloc_helper_name(&mut used, "_RuneExtTexTransfer");
        let ext_params = alloc_helper_name(&mut used, "_RuneExtTexParams");
        let ext_convert = alloc_helper_name(&mut used, "_rune_ext_convert");
        let ext_dims = alloc_helper_name(&mut used, "_rune_ext_dims");
        let ext_sample = alloc_helper_name(&mut used, "_rune_ext_sample_clamp_to_edge");
        let ext_load = alloc_helper_name(&mut used, "_rune_ext_load");
        let sample2d_clamp = alloc_helper_name(&mut used, "_rune_sample2d_clamp_to_edge");
        let sizes_struct = alloc_helper_name(&mut used, "_mslBufferSizes");
        let sizes_param = alloc_helper_name(&mut used, "_buffer_sizes");
        let bit = MslBitHelperNames::allocate(&mut used);
        (
            Self {
                used, mat_mul_assign, fmod_assign, tex_dims2, tex_dims3, ext_transfer, ext_params,
                ext_convert, ext_dims, ext_sample, ext_load, sample2d_clamp, sizes_struct,
                sizes_param, bit,
            },
            calls_sign,
        )
    }

    pub(super) fn alloc(&mut self, base: &str) -> String {
        alloc_helper_name(&mut self.used, base)
    }

    pub(super) fn reserve(&mut self, name: &str) {
        self.used.insert(name.to_owned());
    }

    pub(super) fn alloc_ext_tex(&mut self, base: &str) -> [String; 4] {
        [
            self.alloc(&format!("{base}_p0")),
            self.alloc(&format!("{base}_p1")),
            self.alloc(&format!("{base}_p2")),
            self.alloc(&format!("{base}_params")),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScalarClass {
    Concrete(Scalar),
    AbstractFloat,
    AbstractInt,
    Unknown,
}

pub(super) fn scalar_of_type(ty: &Type) -> Option<Scalar> {
    match ty {
        Type::Scalar(s) | Type::Atomic(s) | Type::Vec(_, s) | Type::Mat(_, _, s) => Some(*s),
        Type::Ptr { inner, .. } => scalar_of_type(inner),
        _ => None,
    }
}

fn resolved_scalar_class(ty: Option<Type>) -> ScalarClass {
    ty.as_ref().and_then(scalar_of_type).map_or(ScalarClass::Unknown, ScalarClass::Concrete)
}

pub(super) fn merge_scalar_class(a: ScalarClass, b: ScalarClass) -> ScalarClass {
    match (a, b) {
        (ScalarClass::Concrete(s), _) | (_, ScalarClass::Concrete(s)) => ScalarClass::Concrete(s),
        (ScalarClass::AbstractFloat, _) | (_, ScalarClass::AbstractFloat) => {
            ScalarClass::AbstractFloat
        }
        (ScalarClass::AbstractInt, _) | (_, ScalarClass::AbstractInt) => ScalarClass::AbstractInt,
        (ScalarClass::Unknown, ScalarClass::Unknown) => ScalarClass::Unknown,
    }
}

pub(super) fn preferred_scalar(cls: ScalarClass, expected: Option<Scalar>) -> Option<Scalar> {
    match cls {
        ScalarClass::Concrete(s) => Some(s),
        ScalarClass::AbstractFloat => {
            Some(if expected == Some(Scalar::F16) { Scalar::F16 } else { Scalar::F32 })
        }
        ScalarClass::AbstractInt | ScalarClass::Unknown => expected,
    }
}

fn resolve_vec_scalar(cls: ScalarClass, expected: Option<Scalar>) -> Scalar {
    match cls {
        ScalarClass::Concrete(s) => s,
        ScalarClass::AbstractFloat => {
            if expected == Some(Scalar::F16) { Scalar::F16 } else { Scalar::F32 }
        }
        ScalarClass::AbstractInt => expected.unwrap_or(Scalar::I32),
        ScalarClass::Unknown => expected.unwrap_or(Scalar::F32),
    }
}

fn is_float_only_builtin(name: &str) -> bool {
    matches!(
        name,
        "acos" | "acosh" | "asin" | "asinh" | "atan" | "atan2" | "atanh" | "ceil" | "cos"
            | "cosh" | "cross" | "degrees" | "distance" | "dpdx" | "dpdxCoarse" | "dpdxFine"
            | "dpdy" | "dpdyCoarse" | "dpdyFine" | "exp" | "exp2" | "faceForward" | "floor"
            | "fma" | "fract" | "fwidth" | "fwidthCoarse" | "fwidthFine" | "inverseSqrt"
            | "length" | "log" | "log2" | "mix" | "modf" | "normalize" | "pow" | "quantizeToF16"
            | "radians" | "reflect" | "refract" | "round" | "saturate" | "sin" | "sinh"
            | "smoothstep" | "sqrt" | "step" | "tan" | "tanh" | "trunc"
    )
}

fn unwrap_addr_of(expr: &Expr) -> &Expr {
    match expr {
        Expr::Unary { op: UnOp::AddrOf, expr } => expr,
        other => other,
    }
}

fn combine_binary_types(op: BinOp, lt: Option<Type>, rt: Option<Type>) -> Option<Type> {
    if op == BinOp::Mul {
        match (lt, rt) {
            (Some(Type::Mat(_, r, ms)), Some(Type::Vec(..))) => return Some(Type::Vec(r, ms)),
            (Some(Type::Vec(..)), Some(Type::Mat(c, _, ms))) => return Some(Type::Vec(c, ms)),
            (Some(Type::Mat(_, r, ms)), Some(Type::Mat(c, _, _))) => {
                return Some(Type::Mat(c, r, ms));
            }
            (l, r) => return combine_binary_types(BinOp::Add, l, r),
        }
    }
    match (lt, rt) {
        (Some(m @ Type::Mat(..)), _) | (_, Some(m @ Type::Mat(..))) => Some(m),
        (Some(v @ Type::Vec(..)), _) | (_, Some(v @ Type::Vec(..))) => Some(v),
        (l, r) => l.or(r),
    }
}

impl<'a> MslWriter<'a> {
    pub(super) fn write_workgroup_params(&mut self, workgroups: &[(String, Type)], first: &mut bool) {
        for (idx, (name, ty)) in workgroups.iter().enumerate() {
            let ptr = self.wg_ptr_names[name.as_str()].clone();
            self.param_names.insert(ptr.clone());
            self.used_names.insert(ptr.clone());
            if !*first { self.out.push_str(", "); }
            *first = false;
            let msl_ty = self.msl_type_resolved(ty);
            write!(self.out, "threadgroup {msl_ty}* {ptr} [[threadgroup({idx})]]").ok();
        }
    }

    pub(super) fn write_workgroup_prologue(&mut self, workgroups: &[(String, Type)], li: Option<&str>) {
        let mut targets = Vec::with_capacity(workgroups.len());
        for (name, ty) in workgroups {
            let ptr = self.wg_ptr_names[name.as_str()].clone();
            let base = self.module_ident(name);
            let msl_ty = self.msl_type_resolved(ty);
            let target = if self.param_names.contains(&base) {
                if !self.locals.contains_key(name) {
                    let alias = self.alloc_numbered(&format!("_rune_wg_{name}"));
                    self.param_names.insert(alias.clone());
                    self.renames.insert(name.clone(), alias.clone());
                    writeln!(self.out, "    threadgroup {msl_ty}& {alias} = *{ptr};").ok();
                    alias
                } else {
                    format!("(*{ptr})")
                }
            } else {
                self.param_names.insert(base.clone());
                writeln!(self.out, "    threadgroup {msl_ty}& {base} = *{ptr};").ok();
                base
            };
            self.wg_arg_names.insert(name.clone(), target.clone());
            targets.push(target);
        }
        if let Some(li_name) = li {
            writeln!(self.out, "    if ({li_name} == 0u) {{").ok();
            for (target, (_, ty)) in targets.iter().zip(workgroups) {
                self.write_zero_init_target(target, ty, 2);
            }
            writeln!(self.out, "    }}\n    threadgroup_barrier(mem_flags::mem_threadgroup);").ok();
        }
    }

    fn write_zero_init_target(&mut self, target: &str, ty: &Type, indent: usize) {
        let pad = Indent(indent);
        match ty {
            Type::Atomic(s) => {
                let z = if *s == Scalar::I32 { "0" } else { "0u" };
                writeln!(self.out, "{pad}atomic_store_explicit(&({target}), {z}, memory_order_relaxed);").ok();
            }
            Type::Scalar(s) => {
                let z = match s {
                    Scalar::Bool => "false",
                    Scalar::I32 => "0",
                    Scalar::U32 => "0u",
                    Scalar::F16 => "0.0h",
                    Scalar::F32 => "0.0f",
                };
                writeln!(self.out, "{pad}{target} = {z};").ok();
            }
            Type::Vec(n, Scalar::Bool) => {
                writeln!(self.out, "{pad}{target} = bool{n}(false);").ok();
            }
            Type::Vec(n, s) => {
                writeln!(self.out, "{pad}{target} = {}{n}(0);", msl_scalar(*s)).ok();
            }
            Type::Mat(c, r, s) => {
                let z = if *s == Scalar::F16 { "0.0h" } else { "0.0f" };
                writeln!(self.out, "{pad}{target} = {}{c}x{r}({z});", msl_scalar(*s)).ok();
            }
            Type::Array { elem, len: Some(n), .. } => {
                let idx = self.alloc_numbered("_rune_zi");
                writeln!(self.out, "{pad}for (uint {idx} = 0u; {idx} < {n}u; {idx}++) {{").ok();
                self.write_zero_init_target(&format!("{target}[{idx}]"), elem, indent + 1);
                writeln!(self.out, "{pad}}}").ok();
            }
            Type::Struct(sn) => {
                let Some(fields) = self.module.struct_layout(sn).map(|sl| {
                    sl.fields.iter().map(|f| (f.name.clone(), f.ty.clone())).collect::<Vec<_>>()
                }) else {
                    return;
                };
                for (fname, fty) in &fields {
                    self.write_zero_init_target(&format!("{target}.{}", msl_ident(fname)), fty, indent);
                }
            }
            _ => {}
        }
    }

    pub(super) fn record_rta_alias(&mut self, name: &str, alias: Option<RtaAlias>) {
        self.set_rta_alias(name, alias);
    }

    pub(super) fn resolve_rta_ptr(&self, expr: &Expr) -> Option<RtaAlias> {
        match expr {
            Expr::Ident(name) => self.rta_aliases.get(name).cloned(),
            Expr::Unary { op: UnOp::AddrOf, expr: inner } => match inner.as_ref() {
                Expr::Unary { op: UnOp::Deref, expr: ptr } => self.resolve_rta_ptr(ptr),
                Expr::Ident(name) if !self.locals.contains_key(name) => {
                    let &idx = self.sized_indices.get(name)?;
                    let g = self.globals.iter().find(|g| g.name == *name)?;
                    let Type::Array { elem, len: None, .. } = &g.ty else { return None };
                    Some((idx, 0, self.msl_type_resolved(elem)))
                }
                Expr::Member { base, field } => {
                    let root = match base.as_ref() {
                        Expr::Unary { op: UnOp::Deref, expr } => expr.as_ref(),
                        other => other,
                    };
                    let Expr::Ident(name) = root else { return None };
                    if self.locals.contains_key(name) { return None; }
                    let &idx = self.sized_indices.get(name)?;
                    let g = self.globals.iter().find(|g| g.name == *name)?;
                    let Type::Struct(sn) = &g.ty else { return None };
                    let fl = self.module.struct_layout(sn)?.fields.iter().find(|f| f.name == *field)?;
                    let Type::Array { elem, len: None, .. } = &fl.ty else { return None };
                    Some((idx, fl.offset, self.msl_type_resolved(elem)))
                }
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn try_emit_array_length(&self, arg: &Expr) -> Option<String> {
        self.sizes_buffer?;
        let sizes = &self.names.sizes_param;
        let (idx, offset, elem_ty) = self.resolve_rta_ptr(arg)?;
        if offset == 0 {
            Some(format!("uint({sizes}.size{idx} / sizeof({elem_ty}))"))
        } else {
            Some(format!("uint(({sizes}.size{idx} - {offset}u) / sizeof({elem_ty}))"))
        }
    }

    fn args_scalar_class(&self, args: &[Expr]) -> ScalarClass {
        args.iter().fold(ScalarClass::Unknown, |acc, a| {
            merge_scalar_class(acc, self.msl_expr_scalar_class(a))
        })
    }

    fn float_builtin_scalar(&self, args: &[Expr], expected: Option<Scalar>) -> Scalar {
        let has_f16 = expected == Some(Scalar::F16)
            || args.iter().any(|a| self.msl_expr_scalar_class(a) == ScalarClass::Concrete(Scalar::F16));
        if has_f16 { Scalar::F16 } else { Scalar::F32 }
    }

    pub(super) fn msl_expr_scalar_class(&self, expr: &Expr) -> ScalarClass {
        match expr {
            Expr::Lit(Literal::Bool(_)) => ScalarClass::Concrete(Scalar::Bool),
            Expr::Lit(Literal::Int(_, Some('u'))) => ScalarClass::Concrete(Scalar::U32),
            Expr::Lit(Literal::Int(_, Some('i'))) => ScalarClass::Concrete(Scalar::I32),
            Expr::Lit(Literal::Int(_, _)) => ScalarClass::AbstractInt,
            Expr::Lit(Literal::Float(_, Some('h'))) => ScalarClass::Concrete(Scalar::F16),
            Expr::Lit(Literal::Float(_, Some('f'))) => ScalarClass::Concrete(Scalar::F32),
            Expr::Lit(Literal::Float(_, _)) => ScalarClass::AbstractFloat,
            Expr::Ident(name) => {
                if let Some(ty) = self.local_tys.get(name) {
                    return scalar_of_type(ty).map_or(ScalarClass::Unknown, ScalarClass::Concrete);
                }
                if self.locals.contains_key(name) {
                    return ScalarClass::Unknown;
                }
                if self.f16_consts.contains(name.as_str()) {
                    return ScalarClass::Concrete(Scalar::F16);
                }
                if let Some(cv) = self.module.const_value(name) {
                    return match cv {
                        ConstValue::AbstractInt(_) => ScalarClass::AbstractInt,
                        ConstValue::AbstractFloat(_) => ScalarClass::AbstractFloat,
                        ConstValue::I32(_) => ScalarClass::Concrete(Scalar::I32),
                        ConstValue::U32(_) => ScalarClass::Concrete(Scalar::U32),
                        ConstValue::F32(_) => ScalarClass::Concrete(Scalar::F32),
                        ConstValue::Bool(_) => ScalarClass::Concrete(Scalar::Bool),
                    };
                }
                resolved_scalar_class(self.resolve_expr_type(expr))
            }
            Expr::Unary { op: UnOp::Not, .. } => ScalarClass::Concrete(Scalar::Bool),
            Expr::Unary { op: UnOp::Neg | UnOp::BitNot, expr } => self.msl_expr_scalar_class(expr),
            Expr::Unary { expr: inner, .. } => {
                resolved_scalar_class(self.resolve_msl_expr_type(inner, None))
            }
            Expr::Binary { op, left, right } => match op {
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                | BinOp::LogAnd | BinOp::LogOr => ScalarClass::Concrete(Scalar::Bool),
                BinOp::Shl | BinOp::Shr => self.msl_expr_scalar_class(left),
                _ => merge_scalar_class(
                    self.msl_expr_scalar_class(left),
                    self.msl_expr_scalar_class(right),
                ),
            },
            Expr::Member { base, field } => {
                let is_swizzle = matches!(field.len(), 1..=4)
                    && field.bytes().all(|b| b"xyzwrgba".contains(&b));
                if is_swizzle
                    && matches!(
                        base.as_ref(),
                        Expr::Call { callee, .. } if matches!(callee.as_str(), "vec2" | "vec3" | "vec4")
                    )
                {
                    return self.msl_expr_scalar_class(base);
                }
                resolved_scalar_class(self.resolve_msl_expr_type(expr, None))
            }
            Expr::Call { callee, template_args, args }
                if matches!(callee.as_str(), "vec2" | "vec3" | "vec4")
                    && template_args.is_empty() =>
            {
                self.args_scalar_class(args)
            }
            Expr::Call { callee, args, .. } if is_float_only_builtin(callee) => {
                ScalarClass::Concrete(self.float_builtin_scalar(args, None))
            }
            _ => resolved_scalar_class(self.resolve_msl_expr_type(expr, None)),
        }
    }

    fn shared_binary_scalar(&self, left: &Expr, right: &Expr, expected: Option<Scalar>) -> Option<Scalar> {
        let cls = merge_scalar_class(self.msl_expr_scalar_class(left), self.msl_expr_scalar_class(right));
        preferred_scalar(cls, expected)
    }

    pub(super) fn resolve_msl_expr_type(&self, expr: &Expr, expected: Option<Scalar>) -> Option<Type> {
        match expr {
            Expr::Unary { op: UnOp::Neg | UnOp::BitNot, expr } => {
                self.resolve_msl_expr_type(expr, expected)
            }
            Expr::Unary { op: UnOp::Deref, expr } => match self.resolve_msl_expr_type(expr, None)? {
                Type::Ptr { inner, .. } => Some(*inner),
                other => Some(other),
            },
            Expr::Unary { op: UnOp::AddrOf, expr } => {
                let inner = self.resolve_msl_expr_type(expr, None)?;
                let (space, access) = self.resolve_place_view(expr);
                Some(Type::Ptr { space, inner: Box::new(inner), access })
            },
            Expr::Member { base, field } => {
                let base_ty = match self.resolve_msl_expr_type(base, None)? {
                    Type::Ptr { inner, .. } => *inner,
                    other => other,
                };
                match base_ty {
                    Type::Struct(sn) => self
                        .module
                        .struct_layout(&sn)?
                        .fields
                        .iter()
                        .find(|f| f.name == *field)
                        .map(|f| f.ty.clone()),
                    Type::Vec(_, s) => match field.len() {
                        1 => Some(Type::Scalar(s)),
                        2..=4 => Some(Type::Vec(field.len() as u8, s)),
                        _ => None,
                    },
                    _ => None,
                }
            }
            Expr::Binary { op, left, right } => match op {
                BinOp::LogAnd | BinOp::LogOr | BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le
                | BinOp::Gt | BinOp::Ge => self.resolve_expr_type(expr),
                BinOp::Shl | BinOp::Shr => self.resolve_msl_expr_type(left, expected),
                _ => {
                    let s = self.shared_binary_scalar(left, right, expected);
                    let lt = self.resolve_msl_expr_type(left, s);
                    let rt = self.resolve_msl_expr_type(right, s);
                    combine_binary_types(*op, lt, rt)
                }
            },
            Expr::Call { callee, template_args, args } => match callee.as_str() {
                "vec2" | "vec3" | "vec4" if template_args.is_empty() => Some(Type::Vec(
                    callee.as_bytes()[3] - b'0',
                    resolve_vec_scalar(self.args_scalar_class(args), expected),
                )),
                "array" => {
                    let elem = match template_args.first() {
                        Some(TemplateArg::Type(t)) => self.resolve_type_expr(t),
                        _ => {
                            let elem_exp = preferred_scalar(self.args_scalar_class(args), expected);
                            args.first().and_then(|a| self.resolve_msl_expr_type(a, elem_exp))
                        }
                    }?;
                    let len = self.resolve_array_ctor_len(template_args, args.len());
                    Some(Type::Array { elem: Box::new(elem), len, stride: 0 })
                }
                "arrayLength" | "textureNumLayers" | "textureNumLevels" | "textureNumSamples"
                | "pack2x16float" | "pack2x16snorm" | "pack2x16unorm" | "pack4x8snorm"
                | "pack4x8unorm" => Some(Type::Scalar(Scalar::U32)),
                "textureDimensions" => {
                    Some(Type::Vec(if self.is_texture_3d(args.first()) { 3 } else { 2 }, Scalar::U32))
                }
                "length" | "distance" | "textureSampleCompare" | "textureSampleCompareLevel" => {
                    Some(Type::Scalar(self.float_builtin_scalar(args, expected)))
                }
                "dot" => Some(Type::Scalar(resolve_vec_scalar(self.args_scalar_class(args), expected))),
                "any" | "all" => Some(Type::Scalar(Scalar::Bool)),
                "select" if args.len() == 3 => {
                    let s = preferred_scalar(self.args_scalar_class(&args[..2]), expected);
                    self.resolve_msl_expr_type(&args[0], s)
                        .or_else(|| self.resolve_msl_expr_type(&args[1], s))
                }
                "min" | "max" | "clamp" | "abs" | "sign" => {
                    let s = preferred_scalar(self.args_scalar_class(args), expected);
                    let width = args.iter().find_map(|a| match self.resolve_msl_expr_type(a, s) {
                        Some(Type::Vec(n, _)) => Some(n),
                        _ => None,
                    });
                    let scalar = s.or_else(|| {
                        args.iter()
                            .find_map(|a| self.resolve_msl_expr_type(a, None))
                            .as_ref()
                            .and_then(scalar_of_type)
                    })?;
                    Some(width.map_or(Type::Scalar(scalar), |n| Type::Vec(n, scalar)))
                }
                c if is_float_only_builtin(c) => {
                    let s = self.float_builtin_scalar(args, expected);
                    let width = args.iter().find_map(|a| match self.resolve_msl_expr_type(a, Some(s)) {
                        Some(Type::Vec(n, _)) => Some(n),
                        _ => None,
                    });
                    Some(width.map_or(Type::Scalar(s), |n| Type::Vec(n, s)))
                }
                "textureSampleBaseClampToEdge" | "textureGatherCompare" => {
                    Some(Type::Vec(4, Scalar::F32))
                }
                "textureSample" | "textureSampleLevel" | "textureSampleBias"
                | "textureSampleGrad" | "textureLoad" => {
                    Some(Type::Vec(4, self.texture_read_scalar(args.first()).unwrap_or(Scalar::F32)))
                }
                "atomicLoad" | "atomicAdd" | "atomicSub" | "atomicMax" | "atomicMin"
                | "atomicAnd" | "atomicOr" | "atomicXor" | "atomicExchange" => {
                    let s = args
                        .first()
                        .and_then(|a| self.resolve_expr_type(unwrap_addr_of(a)))
                        .as_ref()
                        .and_then(scalar_of_type)
                        .unwrap_or(Scalar::U32);
                    Some(Type::Scalar(s))
                }
                _ => self
                    .resolve_bit_builtin_type(callee, args, expected)
                    .or_else(|| self.resolve_expr_type(expr)),
            },
            _ => self.resolve_expr_type(expr),
        }
    }

    fn ctor_expected_scalar(&self, callee: &str, template_args: &[TemplateArg]) -> Option<Scalar> {
        let tpl = || match template_args.first() {
            Some(TemplateArg::Type(t)) => self.resolve_type_expr(t).as_ref().and_then(scalar_of_type),
            _ => None,
        };
        match callee {
            "f32" | "vec2f" | "vec3f" | "vec4f" => Some(Scalar::F32),
            "f16" | "vec2h" | "vec3h" | "vec4h" => Some(Scalar::F16),
            "i32" | "vec2i" | "vec3i" | "vec4i" => Some(Scalar::I32),
            "u32" | "vec2u" | "vec3u" | "vec4u" => Some(Scalar::U32),
            "bool" => Some(Scalar::Bool),
            "vec2" | "vec3" | "vec4" => tpl(),
            other => parse_mat_alias(other)
                .map(|(_, _, s)| s)
                .or_else(|| parse_mat_dims(other).map(|_| tpl().unwrap_or(Scalar::F32)))
                .or_else(|| self.module.aliases.get(other).and_then(scalar_of_type)),
        }
    }

    fn call_arg_expected(
        &self,
        callee: &str,
        template_args: &[TemplateArg],
        args: &[Expr],
        idx: usize,
        expected: Option<Scalar>,
    ) -> Option<Scalar> {
        if let Some(exp) = self.bit_builtin_arg_expected(callee, args, idx, expected) {
            return exp;
        }
        match callee {
            "bitcast" => None,
            "select" if idx == 2 => Some(Scalar::Bool),
            "select" => preferred_scalar(self.args_scalar_class(&args[..args.len().min(2)]), expected),
            "min" | "max" | "clamp" | "abs" | "sign" | "dot" => {
                preferred_scalar(self.args_scalar_class(args), expected)
            }
            "ldexp" => Some(if idx == 1 { Scalar::I32 } else { self.float_builtin_scalar(args, expected) }),
            c if is_float_only_builtin(c) => Some(self.float_builtin_scalar(args, expected)),
            "textureSample" | "textureSampleLevel" | "textureSampleBias"
            | "textureSampleCompare" | "textureSampleCompareLevel"
            | "textureSampleBaseClampToEdge" | "textureGatherCompare" => {
                (idx == 2).then_some(Scalar::F32)
            }
            "textureSampleGrad" => {
                let g0 = if self.is_texture_array(args.first()) { 4 } else { 3 };
                (idx == 2 || idx == g0 || idx == g0 + 1).then_some(Scalar::F32)
            }
            "textureGather" => {
                (idx == if self.is_texture_expr(args.first()) { 2 } else { 3 }).then_some(Scalar::F32)
            }
            "textureLoad" => (idx == 1).then_some(Scalar::I32),
            "textureStore" => {
                let val = if self.is_texture_array(args.first()) { 3 } else { 2 };
                if idx == 1 {
                    Some(Scalar::I32)
                } else if idx == val {
                    self.texture_read_scalar(args.first())
                } else {
                    None
                }
            }
            _ => {
                let struct_name = if self.struct_names.contains(callee) {
                    Some(callee)
                } else if let Some(Type::Struct(sn)) = self.module.aliases.get(callee) {
                    Some(sn.as_str())
                } else {
                    None
                };
                if let Some(sn) = struct_name {
                    return self
                        .module
                        .struct_layout(sn)
                        .and_then(|sl| sl.fields.get(idx))
                        .and_then(|f| scalar_of_type(&f.ty));
                }
                self.ctor_expected_scalar(callee, template_args).or_else(|| {
                    self.module
                        .ast
                        .functions
                        .iter()
                        .find(|f| f.name == callee)
                        .and_then(|f| f.params.get(idx))
                        .and_then(|p| self.resolve_type_expr(&p.ty))
                        .as_ref()
                        .and_then(scalar_of_type)
                })
            }
        }
    }

    pub(super) fn emit_expr_with_expected(&self, expr: &Expr, expected: Option<Scalar>) -> String {
        match expr {
            Expr::Lit(Literal::Bool(b)) => if *b { "true" } else { "false" }.to_owned(),
            Expr::Lit(Literal::Int(v, Some('u'))) => format!("{}u", *v as u32),
            Expr::Lit(Literal::Int(v, _)) if *v == i64::from(i32::MIN) => MSL_I32_MIN.to_owned(),
            Expr::Lit(Literal::Int(v, _)) => format!("{v}"),
            Expr::Lit(Literal::Float(v, sfx)) => format_msl_float(*v, *sfx),
            Expr::Ident(name) => self.renames.get(name).cloned().unwrap_or_else(|| {
                if self.locals.contains_key(name) { msl_ident(name) } else { self.module_ident(name) }
            }),
            Expr::Unary { op, expr } => {
                if *op == UnOp::AddrOf
                    && let Some(sa) = self.emit_addr_of_storage_array(expr)
                {
                    return sa;
                }
                if *op == UnOp::Neg
                    && matches!(**expr, Expr::Lit(Literal::Int(0x8000_0000, None | Some('i'))))
                {
                    return MSL_I32_MIN.to_owned();
                }
                if *op == UnOp::Neg
                    && let Some(Type::Mat(_, _, s)) = self.resolve_msl_expr_type(expr, expected)
                {
                    let one = if s == Scalar::F16 { "-1.0h" } else { "-1.0f" };
                    return format!("({} * {one})", self.emit_expr_with_expected(expr, Some(s)));
                }
                let (op_s, sub_exp) = match op {
                    UnOp::Neg => ("-", expected),
                    UnOp::Not => ("!", Some(Scalar::Bool)),
                    UnOp::BitNot => ("~", expected),
                    UnOp::AddrOf => ("&", None),
                    UnOp::Deref => ("*", expected),
                };
                format!("({op_s}{})", self.emit_expr_with_expected(expr, sub_exp))
            }
            Expr::Binary { op, left, right } => {
                let (le, re) = match op {
                    BinOp::LogAnd | BinOp::LogOr => (Some(Scalar::Bool), Some(Scalar::Bool)),
                    BinOp::Shl | BinOp::Shr => (expected, Some(Scalar::U32)),
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        let s = self.shared_binary_scalar(left, right, None);
                        (s, s)
                    }
                    _ => {
                        let s = self.shared_binary_scalar(left, right, expected);
                        (s, s)
                    }
                };
                let l_str = self.emit_expr_with_expected(left, le);
                let r_str = self.emit_expr_with_expected(right, re);
                if *op == BinOp::Mod
                    && let Some(s @ (Scalar::F32 | Scalar::F16)) = le
                {
                    let lt = self.resolve_msl_expr_type(left, le);
                    let rt = self.resolve_msl_expr_type(right, re);
                    return emit_fmod_binary(left, &l_str, lt.as_ref(), right, &r_str, rt.as_ref(), s);
                }
                format!("({l_str} {} {r_str})", bin_op_str(*op))
            }
            Expr::Member { base, field } => self.emit_member_access(base, field),
            Expr::Index { base, index } => self.emit_index_access(base, index),
            Expr::Call { callee, template_args, args } => {
                self.emit_call_with_expected(callee, template_args, args, expected)
            }
        }
    }

    fn emit_call_with_expected(
        &self,
        callee: &str,
        template_args: &[TemplateArg],
        args: &[Expr],
        expected: Option<Scalar>,
    ) -> String {
        if matches!(callee, "vec2" | "vec3" | "vec4") && template_args.is_empty() {
            let scalar = resolve_vec_scalar(self.args_scalar_class(args), expected);
            let emitted: Vec<String> =
                args.iter().map(|e| self.emit_expr_with_expected(e, Some(scalar))).collect();
            return format!("{}{}({})", msl_scalar(scalar), &callee[3..4], emitted.join(", "));
        }
        if callee == "arrayLength" && args.len() == 1 {
            if let Some(expr) = self.try_emit_array_length(&args[0]) {
                return expr;
            }
            if !self.helper_names.contains("arrayLength") {
                self.record_array_length_error();
                return "0u".to_owned();
            }
        }
        if callee == "array" {
            let elem_exp = match template_args.first() {
                Some(TemplateArg::Type(t)) => self.resolve_type_expr(t).as_ref().and_then(scalar_of_type),
                _ => preferred_scalar(self.args_scalar_class(args), expected),
            };
            let emitted: Vec<String> =
                args.iter().map(|e| self.emit_expr_with_expected(e, elem_exp)).collect();
            let elem_ty = match template_args.first() {
                Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                _ => args
                    .first()
                    .and_then(|e| self.resolve_msl_expr_type(e, elem_exp))
                    .map(|t| self.msl_type_resolved(&t))
                    .unwrap_or_else(|| infer_msl_elem_type(args.first())),
            };
            return match (
                self.resolve_array_ctor_len(template_args, emitted.len()),
                template_args.get(1),
            ) {
                (Some(n), _) => format!("metal::array<{elem_ty}, {n}>{{{}}}", emitted.join(", ")),
                (None, Some(TemplateArg::Expr(e))) => format!(
                    "metal::array<{elem_ty}, {}>{{{}}}",
                    self.emit_expr(e),
                    emitted.join(", ")
                ),
                _ => format!("metal::array<{elem_ty}, {}>{{{}}}", emitted.len(), emitted.join(", ")),
            };
        }
        let a: Vec<String> = args
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let exp = self.call_arg_expected(callee, template_args, args, i, expected);
                self.emit_expr_with_expected(e, exp)
            })
            .collect();
        if let Some(tex) = self.emit_msl_texture_call(callee, args, &a) {
            return tex;
        }
        if let Some(bit) = self.emit_msl_bit_builtin_call(callee, args, &a, expected) {
            return bit;
        }
        match callee {
            "bitcast" if a.len() == 1 => {
                let target = match template_args.first() {
                    Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                    _ => "float".to_owned(),
                };
                format!("as_type<{target}>({})", a[0])
            }
            "dpdx" if a.len() == 1 => format!("metal::dfdx({})", a[0]),
            "dpdy" if a.len() == 1 => format!("metal::dfdy({})", a[0]),
            "inverseSqrt" if a.len() == 1 => format!("rsqrt({})", a[0]),
            "radians" | "degrees" if a.len() == 1 => {
                emit_angle_conv(callee, &a[0], self.float_builtin_scalar(args, expected))
            }
            "sign" if a.len() == 1 => format!("_rune_sign({})", a[0]),
            "workgroupBarrier" => "threadgroup_barrier(mem_flags::mem_threadgroup)".to_owned(),
            "storageBarrier" => "threadgroup_barrier(mem_flags::mem_device)".to_owned(),
            "atomicLoad" if a.len() == 1 => format!("atomic_load_explicit({}, memory_order_relaxed)", a[0]),
            "atomicStore" if a.len() == 2 => format!("atomic_store_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicAdd" if a.len() == 2 => format!("atomic_fetch_add_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicSub" if a.len() == 2 => format!("atomic_fetch_sub_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicMax" if a.len() == 2 => format!("atomic_fetch_max_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicMin" if a.len() == 2 => format!("atomic_fetch_min_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicAnd" if a.len() == 2 => format!("atomic_fetch_and_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicOr" if a.len() == 2 => format!("atomic_fetch_or_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicXor" if a.len() == 2 => format!("atomic_fetch_xor_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicExchange" if a.len() == 2 => format!("atomic_exchange_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "select" if a.len() == 3 => format!("metal::select({}, {}, {})", a[0], a[1], a[2]),
            _ if self.struct_names.contains(callee) => {
                format!("{}{{{}}}", self.module_ident(callee), a.join(", "))
            }
            _ => {
                if let Some(msl_ty) = self.msl_ctor_name(callee, template_args) {
                    return if matches!(self.module.aliases.get(callee), Some(Type::Struct(_))) {
                        format!("{msl_ty}{{{}}}", a.join(", "))
                    } else {
                        format!("{msl_ty}({})", a.join(", "))
                    };
                }
                if self.helper_names.contains(callee) {
                    return self.emit_helper_call(callee, args, a);
                }
                format!("{callee}({})", a.join(", "))
            }
        }
    }
}
