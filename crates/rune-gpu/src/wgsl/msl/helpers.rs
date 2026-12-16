//! MSL type, slot, attribute, and operator formatting helpers.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use super::GlobalSlot;
use crate::wgsl::ast::*;
use crate::wgsl::check::{FieldBinding, Scalar, Type, ValidatedModule};
use crate::wgsl::WgslStage;

/// Overloaded `sign` helpers for MSL: `metal::sign` only accepts floating-point types, so
/// signed integers (`int`, `int2..4`) use branchless `metal::select` matching WGSL semantics.
pub(super) const MSL_SIGN_HELPERS: &str = "\
inline float _rune_sign(float x) { return metal::sign(x); }\n\
inline float2 _rune_sign(float2 x) { return metal::sign(x); }\n\
inline float3 _rune_sign(float3 x) { return metal::sign(x); }\n\
inline float4 _rune_sign(float4 x) { return metal::sign(x); }\n\
inline half _rune_sign(half x) { return metal::sign(x); }\n\
inline half2 _rune_sign(half2 x) { return metal::sign(x); }\n\
inline half3 _rune_sign(half3 x) { return metal::sign(x); }\n\
inline half4 _rune_sign(half4 x) { return metal::sign(x); }\n\
inline int _rune_sign(int x) { return metal::select(metal::select(-1, 1, x > 0), 0, x == 0); }\n\
inline int2 _rune_sign(int2 x) { return metal::select(metal::select(int2(-1), int2(1), x > int2(0)), int2(0), x == int2(0)); }\n\
inline int3 _rune_sign(int3 x) { return metal::select(metal::select(int3(-1), int3(1), x > int3(0)), int3(0), x == int3(0)); }\n\
inline int4 _rune_sign(int4 x) { return metal::select(metal::select(int4(-1), int4(1), x > int4(0)), int4(0), x == int4(0)); }\n\n";

pub(super) fn collect_buffer_structs(ty: &Type, module: &ValidatedModule, out: &mut HashSet<String>) {
    match ty {
        Type::Struct(name) => {
            if out.insert(name.clone())
                && let Some(sl) = module.struct_layout(name)
            {
                for f in &sl.fields {
                    collect_buffer_structs(&f.ty, module, out);
                }
            }
        }
        Type::Array { elem, .. } => collect_buffer_structs(elem, module, out),
        _ => {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoopFrame {
    Plain,
    Continuing,
    SwitchInContinuing,
}

/// Returns the actual emitted MSL byte size of `ty` (independent of any WGSL `@size(N)`
/// field attribute) so trailing gap bytes after `@size(N)` are padded explicitly.
pub(super) fn msl_emitted_type_size(ty: &Type, module: &ValidatedModule) -> u32 {
    match ty {
        Type::Scalar(s) | Type::Atomic(s) => s.size(),
        Type::Vec(3, s) => s.size() * 3,
        Type::Vec(n, s) => s.size() * u32::from(*n),
        Type::Mat(c, r, s) => {
            let col = if *r == 3 { s.size() * 4 } else { s.size() * u32::from(*r) };
            col * u32::from(*c)
        }
        Type::Array { len: Some(n), stride, .. } => stride.saturating_mul(*n),
        Type::Struct(name) => module.struct_layout(name).map_or(0, |s| s.size),
        _ => 0,
    }
}

pub(super) fn msl_buffer_field_type(
    ty: &Type,
    default_ty: &str,
    module: &ValidatedModule,
) -> (String, u32) {
    let emitted = msl_emitted_type_size(ty, module);
    match ty {
        // In MSL, `float3` is 16-byte sized/aligned, whereas WGSL `vec3<f32>` has size 12 so
        // a following scalar can pack at offset +12. `packed_float3` matches WGSL's 12-byte size.
        Type::Vec(3, Scalar::F32) => ("packed_float3".to_owned(), 12),
        Type::Vec(3, Scalar::U32) => ("packed_uint3".to_owned(), 12),
        Type::Vec(3, Scalar::I32) => ("packed_int3".to_owned(), 12),
        Type::Vec(3, Scalar::F16) => ("packed_half3".to_owned(), 6),
        _ => (default_ty.to_owned(), emitted),
    }
}

pub(super) fn msl_ident(name: &str) -> String {
    match name {
        "half" | "char" | "short" | "long" | "double" | "signed" | "unsigned" | "register"
        | "volatile" | "inline" | "namespace" | "class" | "template" | "typename" | "operator"
        | "union" => format!("_r_{name}"),
        _ => name.to_owned(),
    }
}

pub(super) fn msl_fn_name(name: &str, is_entry: bool) -> String {
    if is_entry && name == "main" {
        "main_".to_owned()
    } else {
        name.to_owned()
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

pub(super) fn msl_type_from_resolved(ty: &Type) -> String {
    match ty {
        Type::Void => "void".to_owned(),
        Type::Scalar(s) => msl_scalar(*s).to_owned(),
        Type::Atomic(Scalar::U32) => "atomic_uint".to_owned(),
        Type::Atomic(Scalar::I32) => "atomic_int".to_owned(),
        Type::Atomic(s) => msl_scalar(*s).to_owned(),
        Type::Vec(n, s) => format!("{}{n}", msl_scalar(*s)),
        Type::Mat(c, r, s) => format!("{}{c}x{r}", msl_scalar(*s)),
        Type::Array { elem, len: Some(n), .. } => {
            format!("metal::array<{}, {n}>", msl_type_from_resolved(elem))
        }
        Type::Array { elem, len: None, .. } => msl_type_from_resolved(elem),
        Type::Struct(name) => name.clone(),
        Type::Texture2d(s) => format!("texture2d<{}>", msl_scalar(*s)),
        Type::Texture3d(s) => format!("texture3d<{}>", msl_scalar(*s)),
        Type::Texture2dArray(s) => format!("texture2d_array<{}>", msl_scalar(*s)),
        Type::TextureCube(s) => format!("texturecube<{}>", msl_scalar(*s)),
        Type::TextureDepth2d => "depth2d<float>".to_owned(),
        Type::TextureStorage2d { access, .. } => {
            let acc = match access {
                AccessMode::Read => "access::read",
                AccessMode::Write => "access::write",
                AccessMode::ReadWrite => "access::read_write",
            };
            format!("texture2d<float, {acc}>")
        }
        Type::Sampler | Type::SamplerComparison => "sampler".to_owned(),
        _ => "float4".to_owned(),
    }
}

pub(super) fn msl_scalar(s: Scalar) -> &'static str {
    match s {
        Scalar::Bool => "bool",
        Scalar::I32 => "int",
        Scalar::U32 => "uint",
        Scalar::F32 => "float",
        Scalar::F16 => "half",
    }
}

pub(super) fn msl_global_param(g: &GlobalSlot, with_attr: bool) -> String {
    let attr = if !with_attr {
        String::new()
    } else if let Some(b) = g.slot.buffer {
        format!(" [[buffer({b})]]")
    } else if let Some(t) = g.slot.texture {
        format!(" [[texture({t})]]")
    } else if let Some(s) = g.slot.sampler {
        format!(" [[sampler({s})]]")
    } else {
        String::new()
    };
    match &g.ty {
        Type::Texture2d(_)
        | Type::Texture3d(_)
        | Type::Texture2dArray(_)
        | Type::TextureCube(_)
        | Type::TextureDepth2d
        | Type::TextureStorage2d { .. }
        | Type::Sampler
        | Type::SamplerComparison => {
            format!("{} {}{attr}", msl_type_from_resolved(&g.ty), g.name)
        }
        Type::Array { elem, .. } if g.space == AddressSpace::Storage => {
            let qual = if g.access == Some(AccessMode::Read) { "const device" } else { "device" };
            format!("{qual} {}* {}{attr}", msl_type_from_resolved(elem), g.name)
        }
        _ if g.space == AddressSpace::Storage => {
            let qual = if g.access == Some(AccessMode::Read) { "const device" } else { "device" };
            format!("{qual} {}& {}{attr}", msl_type_from_resolved(&g.ty), g.name)
        }
        _ => {
            format!("constant {}& {}{attr}", msl_type_from_resolved(&g.ty), g.name)
        }
    }
}

pub(super) fn msl_field_attr(binding: &FieldBinding, is_vs_in: bool) -> String {
    match binding {
        FieldBinding::Builtin(b) => match b.as_str() {
            "position" => " [[position]]".to_owned(),
            "vertex_index" => " [[vertex_id]]".to_owned(),
            "instance_index" => " [[instance_id]]".to_owned(),
            "front_facing" => " [[front_facing]]".to_owned(),
            "global_invocation_id" => " [[thread_position_in_grid]]".to_owned(),
            "local_invocation_id" => " [[thread_position_in_threadgroup]]".to_owned(),
            "workgroup_id" => " [[threadgroup_position_in_grid]]".to_owned(),
            "local_invocation_index" => " [[thread_index_in_threadgroup]]".to_owned(),
            _ => String::new(),
        },
        FieldBinding::Location { location, blend_src } => {
            if let Some(src) = blend_src {
                format!(" [[color({location}), index({src})]]")
            } else if is_vs_in {
                format!(" [[attribute({location})]]")
            } else {
                format!(" [[user(locn{location})]]")
            }
        }
    }
}

pub(super) fn msl_param_attr(attrs: &[Attribute], ty: &TypeExpr, structs: &HashSet<String>) -> String {
    for a in attrs {
        if a.name == "builtin"
            && let Some(AttrArg::Ident(b)) = a.args.first()
        {
            return msl_field_attr(&FieldBinding::Builtin(b.clone()), false);
        }
        if a.name == "location"
            && let Some(AttrArg::Expr(Expr::Lit(Literal::Int(loc, _)))) = a.args.first()
        {
            return format!(" [[attribute({loc})]]");
        }
    }
    if let TypeExpr::Named(n) = ty
        && structs.contains(n)
    {
        return " [[stage_in]]".to_owned();
    }
    String::new()
}

pub(super) fn infer_msl_elem_type(first: Option<&Expr>) -> String {
    match first {
        Some(Expr::Call { callee, .. }) if callee.starts_with("vec2") => "float2".to_owned(),
        Some(Expr::Call { callee, .. }) if callee.starts_with("vec3") => "float3".to_owned(),
        Some(Expr::Call { callee, .. }) if callee.starts_with("vec4") => "float4".to_owned(),
        Some(Expr::Lit(Literal::Int(_, Some('u')))) => "uint".to_owned(),
        Some(Expr::Lit(Literal::Int(_, _))) => "int".to_owned(),
        _ => "float".to_owned(),
    }
}

pub(super) fn format_msl_f32(v: f64) -> String {
    let s = format!("{v}");
    if s.contains('.') || s.contains('e') || s.contains('E') {
        format!("{s}f")
    } else {
        format!("{s}.0f")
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