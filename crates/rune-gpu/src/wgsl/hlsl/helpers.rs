//! HLSL SM 5.1 type, semantic, and operator formatting helpers.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt::Write as _;

use super::HlslWriter;
use super::matrix::{HlslShape, infer_hlsl_binary_type, parse_hlsl_shape};
use super::texture::hlsl_storage_tex_elem;
use crate::wgsl::WgslStage;
use crate::wgsl::ast::*;
use crate::wgsl::check::{Scalar, Type, ValidatedModule, parse_mat_alias, parse_mat_dims};

/// Overloaded `sign` helpers for HLSL SM 5.1: intrinsic `sign(floatN)` returns `intN`, so
/// explicit float overloads preserve WGSL's float return type while signed-int overloads keep `intN`.
pub(super) const HLSL_SIGN_HELPERS: &str = "\
float _rune_sign(float x) { return (float)sign(x); }\n\
float2 _rune_sign(float2 x) { return (float2)sign(x); }\n\
float3 _rune_sign(float3 x) { return (float3)sign(x); }\n\
float4 _rune_sign(float4 x) { return (float4)sign(x); }\n\
int _rune_sign(int x) { return sign(x); }\n\
int2 _rune_sign(int2 x) { return sign(x); }\n\
int3 _rune_sign(int3 x) { return sign(x); }\n\
int4 _rune_sign(int4 x) { return sign(x); }\n\n";

pub(super) fn collect_hlsl_buffer_structs(
    ty: &Type,
    module: &ValidatedModule,
    out: &mut HashSet<String>,
) {
    match ty {
        Type::Struct(name) => {
            if out.insert(name.clone())
                && let Some(sl) = module.struct_layout(name)
            {
                for f in &sl.fields {
                    collect_hlsl_buffer_structs(&f.ty, module, out);
                }
            }
        }
        Type::Array { elem, .. } => collect_hlsl_buffer_structs(elem, module, out),
        _ => {}
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HlslLoopFrame {
    Plain,
    Continuing(String),
    SwitchInContinuing(String),
}

/// Actual emitted HLSL byte size of `ty` (independent of any WGSL `@size(N)` attribute).
pub(super) fn hlsl_emitted_type_size(ty: &Type, module: &ValidatedModule) -> u32 {
    match ty {
        Type::Scalar(s) | Type::Atomic(s) => s.size(),
        Type::Vec(n, s) => s.size() * u32::from(*n),
        Type::Mat(c, r, s) => {
            if *r >= 3 {
                (u32::from(*c) - 1) * 16 + u32::from(*r) * s.size()
            } else {
                u32::from(*c) * u32::from(*r) * s.size()
            }
        }
        Type::Array { elem, len: Some(n), stride } => {
            if *n == 0 {
                0
            } else if matches!(**elem, Type::Struct(_) | Type::Mat(_, 2, _)) {
                stride.saturating_mul(*n)
            } else {
                (*n - 1)
                    .saturating_mul(*stride)
                    .saturating_add(hlsl_emitted_type_size(elem, module))
            }
        }
        Type::Struct(name) => {
            module.struct_layout_for(name, true).map_or(0, |s| s.size.saturating_add(15) & !15)
        }
        _ => 0,
    }
}

pub(super) fn hlsl_ident(name: &str) -> String {
    match name {
        "in" | "out" | "inout" | "sample" | "linear" | "centroid" | "point" | "line"
        | "half" | "matrix" | "vector" | "register" | "stateblock" | "pass" | "technique"
        | "string" | "dword" | "min16float" | "cbuffer" | "tbuffer" | "groupshared"
        | "nointerpolation" | "noperspective" | "precise" | "shared" | "static" | "uniform"
        | "volatile" | "row_major" | "column_major" | "packoffset" | "globallycoherent"
        | "snorm" | "unorm" | "double" | "texture" | "triangle" | "triangleadj" | "lineadj"
        | "compile" | "export" | "extern" | "fxgroup" | "inline" | "namespace" | "typedef"
        | "unsigned" | "class" | "operator" | "min16int" | "min16uint" | "min12int"
        | "min10float" => format!("_r_{name}"),
        _ => name.to_owned(),
    }
}

pub(super) fn entry_stage(attrs: &[Attribute]) -> Option<WgslStage> {
    for a in attrs {
        match a.name.as_str() {
            "vertex" => return Some(WgslStage::Vertex),
            "fragment" => return Some(WgslStage::Fragment),
            "compute" => return Some(WgslStage::Compute),
            _ => {}
        }
    }
    None
}

pub(super) fn is_swizzle(field: &str) -> bool {
    !field.is_empty()
        && field.len() <= 4
        && (field.bytes().all(|b| matches!(b, b'x' | b'y' | b'z' | b'w'))
            || field.bytes().all(|b| matches!(b, b'r' | b'g' | b'b' | b'a')))
}

pub(super) fn hlsl_scalar(s: Scalar) -> &'static str {
    match s {
        Scalar::Bool => "bool",
        Scalar::I32 => "int",
        Scalar::U32 => "uint",
        Scalar::F32 => "float",
        Scalar::F16 => "half",
    }
}

pub(super) fn hlsl_type_from_resolved(ty: &Type) -> String {
    match ty {
        Type::Void => "void".to_owned(),
        Type::Scalar(s) | Type::Atomic(s) => hlsl_scalar(*s).to_owned(),
        Type::Vec(n, s) => format!("{}{n}", hlsl_scalar(*s)),
        Type::Mat(c, r, s) => format!("{}{c}x{r}", hlsl_scalar(*s)),
        Type::Struct(name) => name.clone(),
        Type::Array { elem, .. } => hlsl_type_from_resolved(elem),
        Type::Texture2d(s) => format!("Texture2D<{}4>", hlsl_scalar(*s)),
        Type::Texture3d(s) => format!("Texture3D<{}4>", hlsl_scalar(*s)),
        Type::Texture2dArray(s) => format!("Texture2DArray<{}4>", hlsl_scalar(*s)),
        Type::TextureCube(s) => format!("TextureCube<{}4>", hlsl_scalar(*s)),
        Type::TextureDepth2d => "Texture2D<float>".to_owned(),
        Type::TextureStorage2d { format, .. } => {
            format!("RWTexture2D<{}>", hlsl_storage_tex_elem(format))
        }
        Type::Sampler => "SamplerState".to_owned(),
        Type::SamplerComparison => "SamplerComparisonState".to_owned(),
        _ => "float4".to_owned(),
    }
}

pub(super) fn assign_to_bin_op(op: AssignOp) -> BinOp {
    match op {
        AssignOp::Add => BinOp::Add,
        AssignOp::Sub => BinOp::Sub,
        AssignOp::Mul => BinOp::Mul,
        AssignOp::Div => BinOp::Div,
        AssignOp::Mod => BinOp::Mod,
        AssignOp::BitAnd => BinOp::BitAnd,
        AssignOp::BitOr => BinOp::BitOr,
        AssignOp::BitXor => BinOp::BitXor,
        AssignOp::Shl => BinOp::Shl,
        AssignOp::Shr => BinOp::Shr,
        AssignOp::Assign => unreachable!(),
    }
}

pub(super) fn format_hlsl_f32(v: f64) -> String {
    if !v.is_finite() {
        return if v.is_nan() {
            "0.0".to_owned()
        } else if v.is_sign_positive() {
            "asfloat(0x7f800000u)".to_owned()
        } else {
            "asfloat(0xff800000u)".to_owned()
        };
    }
    let s = format!("{v}");
    if s.contains('.') || s.contains('e') || s.contains('E') { s } else { format!("{s}.0") }
}

pub(super) fn bin_op_str(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::LogAnd => "&&",
        BinOp::LogOr => "||",
    }
}

pub(super) fn assign_op_str(op: AssignOp) -> &'static str {
    match op {
        AssignOp::Assign => "=",
        AssignOp::Add => "+=",
        AssignOp::Sub => "-=",
        AssignOp::Mul => "*=",
        AssignOp::Div => "/=",
        AssignOp::Mod => "%=",
        AssignOp::BitAnd => "&=",
        AssignOp::BitOr => "|=",
        AssignOp::BitXor => "^=",
        AssignOp::Shl => "<<=",
        AssignOp::Shr => ">>=",
    }
}

pub(super) fn is_abstract_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(Literal::Int(_, None) | Literal::Float(_, None)) => true,
        Expr::Unary { op: UnOp::Neg | UnOp::BitNot, expr } => is_abstract_literal(expr),
        Expr::Binary {
            op: BinOp::Add
                | BinOp::Sub
                | BinOp::Mul
                | BinOp::Div
                | BinOp::Mod
                | BinOp::BitAnd
                | BinOp::BitOr
                | BinOp::BitXor
                | BinOp::Shl
                | BinOp::Shr,
            left,
            right,
        } => is_abstract_literal(left) && is_abstract_literal(right),
        _ => false,
    }
}

impl<'a> HlslWriter<'a> {
    fn infer_hlsl_ctor_scalar(&self, args: &[Expr], float_only: bool) -> String {
        for arg in args {
            if is_abstract_literal(arg) {
                continue;
            }
            let ty = self.infer_hlsl_expr_type(arg);
            let (HlslShape::Scalar(s) | HlslShape::Vec(s, _) | HlslShape::Mat(s, _, _)) =
                parse_hlsl_shape(&ty)
            else {
                continue;
            };
            if !float_only || matches!(s, "half" | "float") {
                return s.to_owned();
            }
        }
        "float".to_owned()
    }

    pub(super) fn eval_array_len_arg(&self, arg: Option<&TemplateArg>) -> Option<u32> {
        match arg? {
            TemplateArg::Expr(e) => self.module.eval_const_u32(e).filter(|&n| n > 0),
            TemplateArg::Type(TypeExpr::Named(c)) => self.module.const_u32(c).filter(|&n| n > 0),
            _ => None,
        }
    }

    fn is_trivial_index(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Lit(_) => true,
            Expr::Ident(name) => {
                self.locals.contains_key(name)
                    || self.local_array_elems.contains_key(name)
                    || !self.raw_storage.contains_key(name)
            }
            _ => false,
        }
    }

    /// Emits an index expression, materializing non-trivial expressions into a fresh temporary
    /// inside function bodies so compound assignments evaluate each index operand only once.
    pub(super) fn emit_index_cached(&self, index: &Expr) -> String {
        let emitted = self.emit_expr(index);
        if !self.in_function_body || self.is_trivial_index(index) {
            return emitted;
        }
        let ty = if self.infer_hlsl_expr_type(index) == "int" { "int" } else { "uint" };
        let tmp = self.alloc_temp("_rune_idx");
        self.hoisted_stmts.borrow_mut().push(format!("{ty} {tmp} = ({ty})({emitted});"));
        tmp
    }

    /// Emits a non-storage assignment target with any non-trivial subscript hoisted once.
    pub(super) fn emit_lhs_cached(&self, expr: &Expr) -> String {
        match expr {
            Expr::Index { base, index } => {
                let b = self.emit_lhs_cached(base);
                let i = self.emit_index_cached(index);
                format!("{b}[{i}]")
            }
            Expr::Member { base, field } => {
                format!("{}.{}", self.emit_lhs_cached(base), hlsl_ident(field))
            }
            Expr::Unary { op: UnOp::AddrOf | UnOp::Deref, expr: inner } => {
                format!("({})", self.emit_lhs_cached(inner))
            }
            _ => self.emit_expr(expr),
        }
    }

    pub(super) fn const_array_spec(&self, start: &str) -> Option<(String, u32)> {
        let mut chain: Vec<&'a str> = Vec::new();
        let mut seen: HashSet<&'a str> = HashSet::new();
        let mut hit_active = false;
        let mut cur = start;
        let resolved = loop {
            let cached = self.const_array_cache.borrow().get(cur).cloned();
            if let Some(spec) = cached {
                break spec;
            }
            let Some(&c) = self.const_map.get(cur) else {
                break None;
            };
            let key = c.name.as_str();
            if !seen.insert(key) {
                break None;
            }
            let entered = self.const_visiting.borrow_mut().insert(key.to_owned());
            if !entered {
                hit_active = true;
                break None;
            }
            chain.push(key);
            if let Some(spec) = self.resolve_direct_array_spec(c.ty.as_ref(), Some(&c.init)) {
                break Some(spec);
            }
            match &c.init {
                Expr::Ident(next) => cur = next.as_str(),
                _ => break None,
            }
        };
        if !chain.is_empty() {
            let mut visiting = self.const_visiting.borrow_mut();
            for &key in &chain {
                visiting.remove(key);
            }
            drop(visiting);
            if !hit_active {
                let mut cache = self.const_array_cache.borrow_mut();
                for key in chain {
                    cache.insert(key, resolved.clone());
                }
            }
        }
        resolved
    }

    pub(super) fn resolve_hlsl_type_array_dims(&self, ty: &TypeExpr) -> Option<(String, String, String)> {
        let (mut dims, mut cur) = (String::new(), ty);
        let base_ty = loop {
            match cur {
                TypeExpr::Template { name, args } if name == "array" => {
                    write!(dims, "[{}]", self.eval_array_len_arg(args.get(1))?).ok();
                    match args.first() {
                        Some(TemplateArg::Type(inner)) => cur = inner,
                        _ => break "float".to_owned(),
                    }
                }
                TypeExpr::Named(n) => {
                    let Some(mut rcur) = self.module.aliases.get(n) else {
                        break self.hlsl_type_expr(cur);
                    };
                    while let Type::Array { elem, len: Some(len), .. } = rcur {
                        write!(dims, "[{len}]").ok();
                        rcur = elem.as_ref();
                    }
                    if matches!(rcur, Type::Array { len: None, .. }) {
                        return None;
                    }
                    break hlsl_type_from_resolved(rcur);
                }
                _ => break self.hlsl_type_expr(cur),
            }
        };
        let (_, rest) = dims.split_once(']')?;
        let elem_ty = format!("{base_ty}{rest}");
        Some((base_ty, dims, elem_ty))
    }

    fn resolve_direct_array_spec(
        &self,
        ty: Option<&TypeExpr>,
        init: Option<&Expr>,
    ) -> Option<(String, u32)> {
        let init_call = match init {
            Some(Expr::Call { callee, template_args, args }) if callee == "array" => {
                Some((template_args.as_slice(), args.as_slice()))
            }
            _ => None,
        };
        match ty {
            Some(TypeExpr::Template { name, args }) if name == "array" => {
                let elem_ty = match args.first() {
                    Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                    _ => "float".to_owned(),
                };
                let len = self
                    .eval_array_len_arg(args.get(1))
                    .or_else(|| init_call.filter(|(_, a)| !a.is_empty()).map(|(_, a)| a.len() as u32))?;
                return Some((elem_ty, len));
            }
            Some(TypeExpr::Named(n)) => {
                if let Some(Type::Array { elem, len: Some(len), .. }) = self.module.aliases.get(n) {
                    return Some((hlsl_type_from_resolved(elem), *len));
                }
            }
            _ => {}
        }
        if let Some((targs, args)) = init_call {
            let elem_ty = match targs.first() {
                Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                _ => args
                    .first()
                    .map(|e| self.infer_hlsl_expr_type(e))
                    .unwrap_or_else(|| "float".to_owned()),
            };
            let len = if !args.is_empty() {
                args.len() as u32
            } else {
                self.eval_array_len_arg(targs.get(1))?
            };
            return Some((elem_ty, len));
        }
        None
    }

    pub(super) fn resolve_hlsl_array_spec(
        &self,
        ty: Option<&TypeExpr>,
        init: Option<&Expr>,
    ) -> Option<(String, u32)> {
        if let Some(spec) = self.resolve_direct_array_spec(ty, init) {
            return Some(spec);
        }
        if let Some(Expr::Ident(n)) = init
            && !self.locals.contains_key(n)
            && !self.local_array_elems.contains_key(n)
        {
            return self.const_array_spec(n);
        }
        None
    }

    pub(super) fn try_format_array_init(
        &self,
        ty: Option<&TypeExpr>,
        init: Option<&Expr>,
    ) -> Option<(String, u32, String)> {
        let (elem_ty, len) = self.resolve_hlsl_array_spec(ty, init)?;
        let rhs = match init {
            Some(Expr::Call { callee, args, .. }) if callee == "array" && !args.is_empty() => {
                let elems: Vec<String> = args.iter().map(|e| self.emit_expr(e)).collect();
                format!("{{ {} }}", elems.join(", "))
            }
            Some(Expr::Call { callee, .. }) if callee == "array" => format!("({elem_ty}[{len}])0"),
            Some(other) => self.emit_expr(other),
            None => format!("({elem_ty}[{len}])0"),
        };
        Some((elem_ty, len, rhs))
    }

    pub(super) fn is_array_decl(&self, ty: Option<&TypeExpr>, init: Option<&Expr>) -> bool {
        matches!(ty, Some(TypeExpr::Template { name, .. }) if name == "array")
            || matches!(
                ty,
                Some(TypeExpr::Named(n))
                    if matches!(self.module.aliases.get(n), Some(Type::Array { .. }))
            )
            || matches!(init, Some(Expr::Call { callee, .. }) if callee == "array")
    }

    pub(super) fn hlsl_ctor_name(
        &self,
        callee: &str,
        template_args: &[TemplateArg],
        args: &[Expr],
    ) -> Option<String> {
        match callee {
            "f32" => Some("float".to_owned()),
            "f16" => Some("half".to_owned()),
            "u32" => Some("uint".to_owned()),
            "i32" => Some("int".to_owned()),
            "bool" => Some("bool".to_owned()),
            "vec2f" => Some("float2".to_owned()),
            "vec3f" => Some("float3".to_owned()),
            "vec4f" => Some("float4".to_owned()),
            "vec2u" => Some("uint2".to_owned()),
            "vec3u" => Some("uint3".to_owned()),
            "vec4u" => Some("uint4".to_owned()),
            "vec2i" => Some("int2".to_owned()),
            "vec3i" => Some("int3".to_owned()),
            "vec4i" => Some("int4".to_owned()),
            "vec2h" => Some("half2".to_owned()),
            "vec3h" => Some("half3".to_owned()),
            "vec4h" => Some("half4".to_owned()),
            "vec2" | "vec3" | "vec4" => {
                let n = &callee[3..4];
                let scalar = match template_args.first() {
                    Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                    _ => self.infer_hlsl_ctor_scalar(args, false),
                };
                Some(format!("{scalar}{n}"))
            }
            other => {
                if let Some((c, r, s)) = parse_mat_alias(other) {
                    Some(format!("{}{c}x{r}", hlsl_scalar(s)))
                } else if let Some((c, r)) = parse_mat_dims(other) {
                    let scalar = match template_args.first() {
                        Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                        _ => self.infer_hlsl_ctor_scalar(args, true),
                    };
                    Some(format!("{scalar}{c}x{r}"))
                } else {
                    self.module.aliases.get(other).map(hlsl_type_from_resolved)
                }
            }
        }
    }

    pub(super) fn resolve_ast_type_expr(&self, mut ty: &'a TypeExpr) -> &'a TypeExpr {
        for _ in 0..=self.module.ast.aliases.len() {
            let TypeExpr::Named(n) = ty else { break };
            let Some(a) = self.module.ast.aliases.iter().find(|a| a.name == *n) else { break };
            ty = &a.ty;
        }
        ty
    }

    pub(super) fn global_ast_type(&self, name: &str) -> Option<&'a TypeExpr> {
        let te = self.module.ast.globals.iter().find(|g| g.name == name)?.ty.as_ref()?;
        Some(self.resolve_ast_type_expr(te))
    }

    pub(super) fn hlsl_type_expr(&self, ty: &TypeExpr) -> String {
        match ty {
            TypeExpr::Named(n) => {
                if let Some(aliased) = self.module.aliases.get(n) {
                    if matches!(aliased, Type::Texture2d(_) | Type::TextureDepth2d | Type::TextureCube(_))
                        && let Some(a) = self.module.ast.aliases.iter().find(|a| a.name == *n)
                    {
                        let r = self.resolve_ast_type_expr(&a.ty);
                        if !matches!(r, TypeExpr::Named(rn) if self.module.aliases.contains_key(rn)) {
                            return self.hlsl_type_expr(r);
                        }
                    }
                    return hlsl_type_from_resolved(aliased);
                }
                match n.as_str() {
                    "f32" => "float".to_owned(),
                    "f16" => "half".to_owned(),
                    "u32" => "uint".to_owned(),
                    "i32" => "int".to_owned(),
                    "bool" => "bool".to_owned(),
                    "vec2f" => "float2".to_owned(),
                    "vec3f" => "float3".to_owned(),
                    "vec4f" => "float4".to_owned(),
                    "vec2u" => "uint2".to_owned(),
                    "vec3u" => "uint3".to_owned(),
                    "vec4u" => "uint4".to_owned(),
                    "vec2i" => "int2".to_owned(),
                    "vec3i" => "int3".to_owned(),
                    "vec4i" => "int4".to_owned(),
                    "vec2h" => "half2".to_owned(),
                    "vec3h" => "half3".to_owned(),
                    "vec4h" => "half4".to_owned(),
                    "sampler" => "SamplerState".to_owned(),
                    "sampler_comparison" => "SamplerComparisonState".to_owned(),
                    "texture_depth_2d" => "Texture2D<float>".to_owned(),
                    "texture_depth_2d_array" => "Texture2DArray<float>".to_owned(),
                    "texture_depth_cube" => "TextureCube<float>".to_owned(),
                    "texture_depth_cube_array" => "TextureCubeArray<float>".to_owned(),
                    "texture_depth_multisampled_2d" => "Texture2DMS<float>".to_owned(),
                    other => parse_mat_alias(other).map_or_else(
                        || other.to_owned(),
                        |(c, r, s)| format!("{}{c}x{r}", hlsl_scalar(s)),
                    ),
                }
            }
            TypeExpr::Template { name, args } => match name.as_str() {
                "vec2" | "vec3" | "vec4" => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    format!("{s}{}", &name[3..4])
                }
                "atomic" => match args.first() {
                    Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                    _ => "uint".to_owned(),
                },
                _ if parse_mat_dims(name).is_some() => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    format!("{s}{}", &name[3..])
                }
                "texture_2d"
                | "texture_multisampled_2d"
                | "texture_3d"
                | "texture_2d_array"
                | "texture_cube"
                | "texture_cube_array" => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    let kind = match name.as_str() {
                        "texture_2d" => "Texture2D",
                        "texture_multisampled_2d" => "Texture2DMS",
                        "texture_3d" => "Texture3D",
                        "texture_2d_array" => "Texture2DArray",
                        "texture_cube" => "TextureCube",
                        _ => "TextureCubeArray",
                    };
                    format!("{kind}<{s}4>")
                }
                "texture_storage_2d" => {
                    let elem = match args.first() {
                        Some(TemplateArg::Type(TypeExpr::Named(f))) => hlsl_storage_tex_elem(f),
                        _ => "float4",
                    };
                    format!("RWTexture2D<{elem}>")
                }
                _ => name.clone(),
            },
        }
    }

    pub(super) fn infer_hlsl_expr_type(&self, expr: &Expr) -> String {
        match expr {
            Expr::Lit(Literal::Bool(_)) => "bool".to_owned(),
            Expr::Lit(Literal::Int(_, Some('u'))) => "uint".to_owned(),
            Expr::Lit(Literal::Int(_, _)) => "int".to_owned(),
            Expr::Lit(Literal::Float(_, Some('h'))) => "half".to_owned(),
            Expr::Lit(Literal::Float(_, _)) => "float".to_owned(),
            Expr::Ident(n) => {
                if let Some(lt) = self.locals.get(n) {
                    return lt.clone();
                }
                if let Some(g) = self.module.globals().iter().find(|g| g.name == *n) {
                    if matches!(
                        g.ty,
                        Type::Texture2d(_) | Type::TextureDepth2d | Type::TextureCube(_)
                    ) && let Some(te) = self.global_ast_type(n)
                    {
                        return self.hlsl_type_expr(te);
                    }
                    return hlsl_type_from_resolved(&g.ty);
                }
                if let Some(&c) = self.const_map.get(n.as_str()) {
                    let cached = self.const_types_cache.borrow().get(n.as_str()).cloned();
                    if let Some(ty) = cached {
                        return ty;
                    }
                    let ty = if let Some(t) = &c.ty {
                        self.hlsl_type_expr(t)
                    } else {
                        let entered = self.const_visiting.borrow_mut().insert(n.clone());
                        if !entered {
                            return "float".to_owned();
                        }
                        let inferred = self.infer_hlsl_expr_type(&c.init);
                        self.const_visiting.borrow_mut().remove(n);
                        inferred
                    };
                    self.const_types_cache.borrow_mut().insert(n.clone(), ty.clone());
                    return ty;
                }
                if let Some((ty, _)) = self.module.overrides.get(n) {
                    return hlsl_type_from_resolved(ty);
                }
                "float".to_owned()
            }
            Expr::Member { base, field } => {
                let base_ty = self.infer_hlsl_expr_type(base);
                match (base_ty.as_str(), field.as_str()) {
                    ("_rune_atomic_cmp_exch_u32", "old_value") => return "uint".to_owned(),
                    ("_rune_atomic_cmp_exch_i32", "old_value") => return "int".to_owned(),
                    ("_rune_atomic_cmp_exch_u32" | "_rune_atomic_cmp_exch_i32", "exchanged") => {
                        return "bool".to_owned();
                    }
                    _ => {}
                }
                if let Some(sl) = self.module.struct_layout(&base_ty)
                    && let Some(fl) = sl.fields.iter().find(|f| f.name == *field)
                {
                    return hlsl_type_from_resolved(&fl.ty);
                }
                if is_swizzle(field) {
                    let scalar = base_ty.trim_end_matches(|c: char| c.is_ascii_digit());
                    return if field.len() == 1 {
                        scalar.to_owned()
                    } else {
                        format!("{scalar}{}", field.len())
                    };
                }
                "float".to_owned()
            }
            Expr::Unary { op: UnOp::Not, expr } => {
                match parse_hlsl_shape(&self.infer_hlsl_expr_type(expr)) {
                    HlslShape::Vec(_, n) => format!("bool{n}"),
                    _ => "bool".to_owned(),
                }
            }
            Expr::Unary { expr, .. } => self.infer_hlsl_expr_type(expr),
            Expr::Binary { op, left, right } => {
                let lt = self.infer_hlsl_expr_type(left);
                let rt = self.infer_hlsl_expr_type(right);
                infer_hlsl_binary_type(
                    *op,
                    &lt,
                    &rt,
                    is_abstract_literal(left),
                    is_abstract_literal(right),
                )
            }
            Expr::Call { callee, template_args, args } => {
                if self.struct_names.contains(callee) {
                    return callee.clone();
                }
                if let Some(ty) = self.hlsl_ctor_name(callee, template_args, args) {
                    return ty;
                }
                if callee == "bitcast" {
                    return match template_args.first() {
                        Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                }
                if let Some(ty) = self.infer_hlsl_builtin_type(callee, args) {
                    return ty;
                }
                self.module
                    .ast
                    .functions
                    .iter()
                    .find(|f| f.name == *callee)
                    .and_then(|f| f.return_ty.as_ref())
                    .map(|t| self.hlsl_type_expr(t))
                    .unwrap_or_else(|| "float".to_owned())
            }
            Expr::Index { base, .. } => {
                if let Expr::Ident(name) = base.as_ref() {
                    if let Some(elem) = self.local_array_elems.get(name) {
                        return elem.clone();
                    }
                    if !self.locals.contains_key(name) {
                        if let Some(elem) = self.global_array_elems.get(name) {
                            return elem.clone();
                        }
                        if let Some(Type::Array { elem, .. }) = self.raw_storage.get(name) {
                            return hlsl_type_from_resolved(elem);
                        }
                        if let Some(g) = self.module.globals().iter().find(|g| g.name == *name)
                            && let Type::Array { elem, .. } = &g.ty
                        {
                            return hlsl_type_from_resolved(elem);
                        }
                        if let Some((elem, _)) = self.const_array_spec(name) {
                            return elem;
                        }
                    }
                }
                if let Expr::Member { base: owner, field } = base.as_ref() {
                    let owner_ty = self.infer_hlsl_expr_type(owner);
                    if let Some(sl) = self.module.struct_layout(&owner_ty)
                        && let Some(fl) = sl.fields.iter().find(|f| f.name == *field)
                        && let Type::Array { elem, .. } = &fl.ty
                    {
                        return hlsl_type_from_resolved(elem);
                    }
                }
                let base_ty = self.infer_hlsl_expr_type(base);
                if let Some((head, tail)) = base_ty.split_once('[')
                    && let Some((_, rest)) = tail.split_once(']')
                {
                    return format!("{head}{rest}");
                }
                match parse_hlsl_shape(&base_ty) {
                    HlslShape::Mat(s, _, r) => format!("{s}{r}"),
                    HlslShape::Vec(s, _) => s.to_owned(),
                    _ => "float".to_owned(),
                }
            }
        }
    }
}
