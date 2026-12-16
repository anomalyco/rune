//! HLSL SM 5.1 type, semantic, and operator formatting helpers.

#![forbid(unsafe_code)]

use super::matrix::{HlslShape, infer_hlsl_binary_type, is_hlsl_matrix, parse_hlsl_shape};
use super::HlslWriter;
use crate::wgsl::WgslStage;
use crate::wgsl::ast::*;
use crate::wgsl::check::{Scalar, Type, ValidatedModule, parse_mat_alias, parse_mat_dims};
use std::collections::HashSet;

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

pub(super) fn collect_hlsl_buffer_structs(ty: &Type, module: &ValidatedModule, out: &mut HashSet<String>) {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HlslLoopFrame {
    Plain,
    Continuing,
    SwitchInContinuing,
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
            if let Type::Mat(c, 2, s) = **elem && *n > 0 {
                let elem_size = u32::from(c) * 2 * s.size();
                let elem_stride = (elem_size + 15) & !15;
                (*n - 1).saturating_mul(elem_stride).saturating_add(elem_size)
            } else {
                stride.saturating_mul(*n)
            }
        }
        Type::Struct(name) => module.struct_layout_for(name, true).map_or(0, |s| s.size),
        _ => 0,
    }
}

pub(super) fn raw_load_expr(buf_expr: &str, off_expr: &str, ty: &Type, is_rw: bool) -> String {
    match ty {
        Type::Scalar(Scalar::U32) => format!("{buf_expr}.Load({off_expr})"),
        Type::Scalar(Scalar::I32) => format!("asint({buf_expr}.Load({off_expr}))"),
        Type::Scalar(Scalar::F32) => format!("asfloat({buf_expr}.Load({off_expr}))"),
        Type::Vec(n, Scalar::U32) => format!("{buf_expr}.Load{n}({off_expr})"),
        Type::Vec(n, Scalar::I32) => format!("asint({buf_expr}.Load{n}({off_expr}))"),
        Type::Vec(n, Scalar::F32) => format!("asfloat({buf_expr}.Load{n}({off_expr}))"),
        Type::Mat(c, r, Scalar::F32) => {
            let col_stride = if *r == 2 { 8u32 } else { 16u32 };
            let cols: Vec<String> = (0..*c)
                .map(|i| {
                    format!(
                        "asfloat({buf_expr}.Load{r}(({off_expr}) + {}u))",
                        u32::from(i) * col_stride
                    )
                })
                .collect();
            format!("float{c}x{r}({})", cols.join(", "))
        }
        Type::Struct(sn) => {
            let tag = if is_rw { "rw" } else { "ro" };
            format!("_rune_load_{tag}_{sn}({buf_expr}, {off_expr})")
        }
        _ => format!("{buf_expr}.Load({off_expr})"),
    }
}

pub(super) fn raw_store_stmt(buf_expr: &str, off_expr: &str, ty: &Type, val: &str) -> String {
    match ty {
        Type::Scalar(Scalar::U32) => format!("{buf_expr}.Store({off_expr}, (uint)({val}))"),
        Type::Scalar(Scalar::I32 | Scalar::F32) => format!("{buf_expr}.Store({off_expr}, asuint({val}))"),
        Type::Vec(n, Scalar::U32) => format!("{buf_expr}.Store{n}({off_expr}, {val})"),
        Type::Vec(n, Scalar::I32 | Scalar::F32) => format!("{buf_expr}.Store{n}({off_expr}, asuint({val}))"),
        Type::Mat(c, r, Scalar::F32) => format!("_rune_store_mat{c}x{r}({buf_expr}, {off_expr}, {val})"),
        Type::Struct(sn) => format!("_rune_store_{sn}({buf_expr}, {off_expr}, {val})"),
        _ => format!("{buf_expr}.Store({off_expr}, asuint({val}))"),
    }
}
pub(super) fn hlsl_ident(name: &str) -> String {
    match name {
        "in" | "out" | "inout" | "sample" | "linear" | "centroid" | "point" | "line"
        | "half" | "matrix" | "vector" | "register" | "stateblock" | "pass" | "technique"
        | "string" | "dword" | "min16float" => format!("_r_{name}"),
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

pub(super) fn hlsl_storage_tex_elem(format: &str) -> &'static str {
    if format.ends_with("uint") {
        "uint4"
    } else if format.ends_with("sint") {
        "int4"
    } else {
        "float4"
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

pub(super) fn assign_bin_op_str(op: AssignOp) -> &'static str {
    match op {
        AssignOp::Add => "+",
        AssignOp::Sub => "-",
        AssignOp::Mul => "*",
        AssignOp::Div => "/",
        AssignOp::Mod => "%",
        AssignOp::BitAnd => "&",
        AssignOp::BitOr => "|",
        AssignOp::BitXor => "^",
        AssignOp::Shl => "<<",
        AssignOp::Shr => ">>",
        AssignOp::Assign => unreachable!(),
    }
}

pub(super) fn format_hlsl_f32(v: f64) -> String {
    let s = format!("{v}");
    if s.contains('.') || s.contains('e') || s.contains('E') {
        s
    } else {
        format!("{s}.0")
    }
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

fn is_abstract_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(Literal::Int(_, None) | Literal::Float(_, None)) => true,
        Expr::Unary { op: UnOp::Neg | UnOp::BitNot, expr } => is_abstract_literal(expr),
        Expr::Binary {
            op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod
                | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr,
            left,
            right,
        } => is_abstract_literal(left) && is_abstract_literal(right),
        _ => false,
    }
}

impl<'a> HlslWriter<'a> {
    fn infer_hlsl_ctor_scalar(&self, args: &[Expr], float_only: bool) -> String {
        for arg in args {
            if is_abstract_literal(arg) { continue; }
            let ty = self.infer_hlsl_expr_type(arg);
            let (HlslShape::Scalar(s) | HlslShape::Vec(s, _) | HlslShape::Mat(s, _, _)) = parse_hlsl_shape(&ty) else { continue };
            if !float_only || matches!(s, "half" | "float") { return s.to_owned(); }
        }
        "float".to_owned()
    }

    fn eval_array_len_arg(&self, arg: Option<&TemplateArg>) -> Option<u32> {
        match arg? {
            TemplateArg::Expr(e) => self.module.eval_const_u32(e).filter(|&n| n > 0),
            TemplateArg::Type(TypeExpr::Named(c)) => self.module.const_u32(c).filter(|&n| n > 0),
            _ => None,
        }
    }

    fn const_array_spec(&self, name: &str) -> Option<(String, u32)> {
        let c = self.module.ast.consts.iter().find(|c| c.name == name)?;
        if !self.const_visiting.borrow_mut().insert(name.to_owned()) { return None; }
        let spec = self.resolve_hlsl_array_spec(c.ty.as_ref(), Some(&c.init));
        self.const_visiting.borrow_mut().remove(name);
        spec
    }

    fn resolve_hlsl_array_spec(&self, ty: Option<&TypeExpr>, init: Option<&Expr>) -> Option<(String, u32)> {
        let init_call = match init {
            Some(Expr::Call { callee, template_args, args }) if callee == "array" => Some((template_args.as_slice(), args.as_slice())),
            _ => None,
        };
        match ty {
            Some(TypeExpr::Template { name, args }) if name == "array" => {
                let elem_ty = match args.first() {
                    Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                    _ => "float".to_owned(),
                };
                let len = self.eval_array_len_arg(args.get(1))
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
                _ => args.first().map(|e| self.infer_hlsl_expr_type(e)).unwrap_or_else(|| "float".to_owned()),
            };
            let len = if !args.is_empty() { args.len() as u32 } else { self.eval_array_len_arg(targs.get(1))? };
            return Some((elem_ty, len));
        }
        if let Some(Expr::Ident(n)) = init && !self.locals.contains_key(n) && !self.local_array_elems.contains_key(n) {
            return self.const_array_spec(n);
        }
        None
    }

    pub(super) fn try_format_array_init(&self, ty: Option<&TypeExpr>, init: Option<&Expr>) -> Option<(String, u32, String)> {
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

    pub(super) fn hlsl_ctor_name(&self, callee: &str, template_args: &[TemplateArg], args: &[Expr]) -> Option<String> {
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
                    if matches!(aliased, Type::TextureDepth2d | Type::TextureCube(_))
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
                    other => parse_mat_alias(other)
                        .map_or_else(|| other.to_owned(), |(c, r, s)| format!("{}{c}x{r}", hlsl_scalar(s))),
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
                _ if parse_mat_dims(name).is_some() => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    format!("{s}{}", &name[3..])
                }
                "texture_2d"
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

    pub(super) fn write_raw_storage_struct_helpers(&mut self) {
        use std::fmt::Write as _;
        let mut needed = HashSet::new();
        for ty in self.raw_storage.values() {
            collect_hlsl_buffer_structs(ty, self.module, &mut needed);
        }
        if needed.is_empty() {
            return;
        }
        for s in &self.module.ast.structs {
            if !needed.contains(&s.name) {
                continue;
            }
            let Some(sl) = self.module.struct_layout_for(&s.name, false) else { continue };
            let is_buf = self.buffer_structs.contains(&s.name);
            for (tag, buf_ty, is_rw) in [("ro", "ByteAddressBuffer", false), ("rw", "RWByteAddressBuffer", true)] {
                writeln!(self.out, "{} _rune_load_{tag}_{}({buf_ty} _b, uint _off) {{", s.name, s.name).ok();
                writeln!(self.out, "    {} _r = ({})0;", s.name, s.name).ok();
                for fl in &sl.fields {
                    let fid = hlsl_ident(&fl.name);
                    if is_buf && let Type::Mat(c, 2, Scalar::F32) = fl.ty {
                        for i in 0..c {
                            writeln!(self.out, "    _r.{fid}_col{i} = asfloat(_b.Load2(_off + {}u));", fl.offset + u32::from(i) * 8).ok();
                        }
                    } else if let Type::Array { elem, len, stride } = &fl.ty {
                        if let Some(n) = len {
                            let st = (*stride).max(4);
                            if is_buf && let Type::Mat(c, 2, Scalar::F32) = **elem {
                                writeln!(self.out, "    for (uint _i = 0u; _i < {n}u; _i++) {{").ok();
                                for k in 0..c {
                                    writeln!(self.out, "        _r.{fid}[_i].col{k} = asfloat(_b.Load2(_off + {}u + _i * {st}u + {}u));", fl.offset, u32::from(k) * 8).ok();
                                }
                                self.out.push_str("    }\n");
                            } else {
                                let eoff = format!("(_off + {}u + _i * {st}u)", fl.offset);
                                let load = raw_load_expr("_b", &eoff, elem, is_rw);
                                writeln!(self.out, "    for (uint _i = 0u; _i < {n}u; _i++) {{ _r.{fid}[_i] = {load}; }}").ok();
                            }
                        }
                    } else {
                        let foff = format!("(_off + {}u)", fl.offset);
                        let load = raw_load_expr("_b", &foff, &fl.ty, is_rw);
                        writeln!(self.out, "    _r.{fid} = {load};").ok();
                    }
                }
                self.out.push_str("    return _r;\n}\n");
            }
            writeln!(self.out, "void _rune_store_{}(RWByteAddressBuffer _b, uint _off, {} _v) {{", s.name, s.name).ok();
            for fl in &sl.fields {
                let fid = hlsl_ident(&fl.name);
                if is_buf && let Type::Mat(c, 2, Scalar::F32) = fl.ty {
                    for i in 0..c {
                        writeln!(self.out, "    _b.Store2(_off + {}u, asuint(_v.{fid}_col{i}));", fl.offset + u32::from(i) * 8).ok();
                    }
                } else if let Type::Array { elem, len, stride } = &fl.ty {
                    if let Some(n) = len {
                        let step = (*stride).max(4);
                        if is_buf && let Type::Mat(c, 2, Scalar::F32) = **elem {
                            writeln!(self.out, "    for (uint _i = 0u; _i < {n}u; _i++) {{").ok();
                            for k in 0..c {
                                writeln!(self.out, "        _b.Store2(_off + {}u + _i * {step}u + {}u, asuint(_v.{fid}[_i].col{k}));", fl.offset, u32::from(k) * 8).ok();
                            }
                            self.out.push_str("    }\n");
                        } else {
                            let eoff = format!("(_off + {}u + _i * {step}u)", fl.offset);
                            let st = raw_store_stmt("_b", &eoff, elem, &format!("_v.{fid}[_i]"));
                            writeln!(self.out, "    for (uint _i = 0u; _i < {n}u; _i++) {{ {st}; }}").ok();
                        }
                    }
                } else {
                    let foff = format!("(_off + {}u)", fl.offset);
                    let fval = format!("_v.{fid}");
                    let st = raw_store_stmt("_b", &foff, &fl.ty, &fval);
                    writeln!(self.out, "    {st};").ok();
                }
            }
            self.out.push_str("}\n\n");
        }
    }

    fn is_rw_storage(&self, name: &str) -> bool {
        self.module
            .globals()
            .iter()
            .find(|g| g.name == name)
            .is_some_and(|g| g.access == Some(AccessMode::ReadWrite))
    }

    fn resolve_raw_storage_place(&self, expr: &Expr) -> Option<(String, bool, String, Type)> {
        match expr {
            Expr::Ident(name)
                if !self.locals.contains_key(name) && !self.local_array_elems.contains_key(name) =>
            {
                let ty = self.raw_storage.get(name)?;
                Some((hlsl_ident(name), self.is_rw_storage(name), "0u".to_owned(), ty.clone()))
            }
            Expr::Member { base, field } => {
                let (buf, is_rw, base_off, base_ty) = self.resolve_raw_storage_place(base)?;
                let Type::Struct(sn) = base_ty else { return None };
                let sl = self.module.struct_layout_for(&sn, false)?;
                let fl = sl.fields.iter().find(|f| f.name == *field)?;
                let off = if base_off == "0u" {
                    format!("{}u", fl.offset)
                } else {
                    format!("({base_off} + {}u)", fl.offset)
                };
                Some((buf, is_rw, off, fl.ty.clone()))
            }
            Expr::Index { base, index } => {
                let (buf, is_rw, base_off, base_ty) = self.resolve_raw_storage_place(base)?;
                let (step_stride, elem_ty) = match base_ty {
                    Type::Array { elem, stride, .. } => (stride.max(4), *elem),
                    Type::Mat(_, r, Scalar::F32) => {
                        (if r == 2 { 8 } else { 16 }, Type::Vec(r, Scalar::F32))
                    }
                    _ => return None,
                };
                let idx = self.emit_expr(index);
                let step = format!("((uint)({idx}) * {step_stride}u)");
                let off = if base_off == "0u" { step } else { format!("({base_off} + {step})") };
                Some((buf, is_rw, off, elem_ty))
            }
            _ => None,
        }
    }

    pub(super) fn try_emit_raw_storage_ident_load(&self, name: &str) -> Option<String> {
        if self.locals.contains_key(name) || self.local_array_elems.contains_key(name) {
            return None;
        }
        let ty = self.raw_storage.get(name)?;
        if !matches!(ty, Type::Mat(_, _, Scalar::F32)) {
            return None;
        }
        Some(raw_load_expr(&hlsl_ident(name), "0u", ty, self.is_rw_storage(name)))
    }

    pub(super) fn try_emit_raw_storage_place_load(&self, expr: &Expr) -> Option<String> {
        let (buf, is_rw, off, ty) = self.resolve_raw_storage_place(expr)?;
        if matches!(ty, Type::Array { .. }) {
            return None;
        }
        Some(raw_load_expr(&buf, &off, &ty, is_rw))
    }

    pub(super) fn try_emit_raw_storage_store(&self, lhs: &Expr, op: AssignOp, rhs: &Expr) -> Option<String> {
        let (buf, _, off, elem_ty) = self.resolve_raw_storage_place(lhs)?;
        if matches!(elem_ty, Type::Array { .. }) {
            return None;
        }
        let cur_load = raw_load_expr(&buf, &off, &elem_ty, true);
        let rhs_s = self.emit_expr(rhs);
        let val = if op == AssignOp::Assign {
            rhs_s
        } else if op == AssignOp::Mul && is_hlsl_matrix(&self.infer_hlsl_expr_type(rhs)) {
            format!("mul({rhs_s}, {cur_load})")
        } else {
            format!("({cur_load} {} {rhs_s})", assign_bin_op_str(op))
        };
        Some(raw_store_stmt(&buf, &off, &elem_ty, &val))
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
                    if matches!(g.ty, Type::TextureDepth2d | Type::TextureCube(_))
                        && let Some(te) = self.global_ast_type(n)
                    {
                        return self.hlsl_type_expr(te);
                    }
                    return hlsl_type_from_resolved(&g.ty);
                }
                if let Some(c) = self.module.ast.consts.iter().find(|c| c.name == *n) {
                    if let Some(t) = &c.ty {
                        return self.hlsl_type_expr(t);
                    }
                    if !self.const_visiting.borrow_mut().insert(n.clone()) {
                        return "float".to_owned();
                    }
                    let ty = self.infer_hlsl_expr_type(&c.init);
                    self.const_visiting.borrow_mut().remove(n);
                    return ty;
                }
                if let Some((ty, _)) = self.module.overrides.get(n) {
                    return hlsl_type_from_resolved(ty);
                }
                "float".to_owned()
            }
            Expr::Member { base, field } => {
                let base_ty = self.infer_hlsl_expr_type(base);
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
            Expr::Unary { op: UnOp::Not, expr } => match parse_hlsl_shape(&self.infer_hlsl_expr_type(expr)) {
                HlslShape::Vec(_, n) => format!("bool{n}"),
                _ => "bool".to_owned(),
            },
            Expr::Unary { expr, .. } => self.infer_hlsl_expr_type(expr),
            Expr::Binary { op, left, right } => {
                let lt = self.infer_hlsl_expr_type(left);
                let rt = self.infer_hlsl_expr_type(right);
                infer_hlsl_binary_type(*op, &lt, &rt)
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
                match parse_hlsl_shape(&self.infer_hlsl_expr_type(base)) {
                    HlslShape::Mat(s, _, r) => format!("{s}{r}"),
                    HlslShape::Vec(s, _) => s.to_owned(),
                    _ => "float".to_owned(),
                }
            }
        }
    }
}
