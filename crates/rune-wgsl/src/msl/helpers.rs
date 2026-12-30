//! MSL type, slot, attribute, and operator formatting helpers.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use super::ptr_ident::{format_msl_ptr_type, msl_type_with_shared};
pub(super) use super::ptr_ident::{msl_fn_name, msl_ident};
use super::stage_in::{resolve_struct_name, struct_has_param_only_builtin};
use super::texture::{msl_storage_tex_elem, msl_texture_type_from_ast};
use super::{GlobalSlot, MslWriter};
use crate::WgslStage;
use crate::ast::*;
use crate::check::{
    FieldBinding, InterpolationSampling, InterpolationType, Scalar, Type, ValidatedModule,
    is_integer_io_type, parse_mat_alias, parse_mat_dims,
};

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

pub(super) fn collect_buffer_structs_for(
    ty: &Type,
    module: &ValidatedModule,
    is_uniform: bool,
    out: &mut HashSet<String>,
) {
    match ty {
        Type::Struct(name) => {
            if out.insert(name.clone())
                && let Some(sl) = module.struct_layout_for(name, is_uniform)
            {
                for f in &sl.fields {
                    collect_buffer_structs_for(&f.ty, module, is_uniform, out);
                }
            }
        }
        Type::Array { elem, .. } => collect_buffer_structs_for(elem, module, is_uniform, out),
        _ => {}
    }
}

pub(super) fn msl_uniform_array_wrap(elem: &Type) -> Option<(String, String, u32)> {
    let Type::Mat(c, r, s) = *elem else { return None };
    let col = if r == 3 { s.size() * 4 } else { s.size() * u32::from(r) };
    let nat = col * u32::from(c);
    if nat % 16 == 0 {
        return None;
    }
    let suffix = if s == Scalar::F16 { 'h' } else { 'f' };
    Some((format!("_rune_uarr_mat{c}x{r}{suffix}"), format!("{}{c}x{r}", msl_scalar(s)), (nat + 15) & !15))
}

pub(super) fn msl_struct_needs_uniform_variant(
    name: &str,
    module: &ValidatedModule,
    visited: &mut HashSet<String>,
) -> bool {
    if !visited.insert(name.to_owned()) {
        return false;
    }
    let Some(sl) = module.struct_layout_for(name, true) else { return false };
    for fl in &sl.fields {
        match &fl.ty {
            Type::Array { elem, .. } => {
                if msl_uniform_array_wrap(elem).is_some() {
                    return true;
                }
                if let Type::Struct(sn) = &**elem
                    && msl_struct_needs_uniform_variant(sn, module, visited)
                {
                    return true;
                }
            }
            Type::Struct(sn) if msl_struct_needs_uniform_variant(sn, module, visited) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoopFrame {
    Plain,
    Continuing,
    SwitchInContinuing,
}

/// Returns the actual emitted MSL byte size of `ty` (independent of any WGSL `@size(N)`
/// field attribute) so trailing gap bytes after `@size(N)` are padded explicitly.
fn msl_emitted_type_size_for(ty: &Type, module: &ValidatedModule, in_uniform: bool) -> u32 {
    match ty {
        Type::Scalar(s) | Type::Atomic(s) => s.size(),
        Type::Vec(3, s) => s.size() * 3,
        Type::Vec(n, s) => s.size() * u32::from(*n),
        Type::Mat(c, r, s) => {
            let col = if *r == 3 { s.size() * 4 } else { s.size() * u32::from(*r) };
            col * u32::from(*c)
        }
        Type::Array { len: Some(n), stride, .. } => stride.saturating_mul(*n),
        Type::Struct(name) => module.struct_layout_for(name, in_uniform).map_or(0, |s| s.size),
        _ => 0,
    }
}

fn msl_buffer_field_type(
    ty: &Type,
    default_ty: &str,
    module: &ValidatedModule,
    in_uniform: bool,
    shared: &HashSet<String>,
) -> (String, u32) {
    let emitted = msl_emitted_type_size_for(ty, module, in_uniform);
    match ty {
        // In MSL, `float3` is 16-byte sized/aligned, whereas WGSL `vec3<f32>` has size 12 so
        // a following scalar can pack at offset +12. `packed_float3` matches WGSL's 12-byte size.
        Type::Vec(3, Scalar::F32) => ("packed_float3".to_owned(), 12),
        Type::Vec(3, Scalar::U32) => ("packed_uint3".to_owned(), 12),
        Type::Vec(3, Scalar::I32) => ("packed_int3".to_owned(), 12),
        Type::Vec(3, Scalar::F16) => ("packed_half3".to_owned(), 6),
        Type::Array { elem, len: Some(n), .. } if in_uniform => {
            if let Some((tag, _, padded)) = msl_uniform_array_wrap(elem) {
                (format!("metal::array<{tag}, {n}>"), padded.saturating_mul(*n))
            } else if let Type::Struct(sn) = &**elem && shared.contains(sn) {
                let esz = module.struct_layout_for(sn, true).map_or(0, |s| s.size);
                (format!("metal::array<_rune_u_{sn}, {n}>"), esz.saturating_mul(*n))
            } else {
                (default_ty.to_owned(), emitted)
            }
        }
        Type::Struct(sn) if in_uniform && shared.contains(sn) => {
            (format!("_rune_u_{sn}"), module.struct_layout_for(sn, true).map_or(0, |s| s.size))
        }
        _ => (default_ty.to_owned(), emitted),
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

pub(super) fn msl_type_from_resolved_with(
    ty: &Type,
    idents: Option<&HashMap<String, String>>,
) -> String {
    match ty {
        Type::Void => "void".to_owned(),
        Type::Scalar(s) => msl_scalar(*s).to_owned(),
        Type::Atomic(Scalar::U32) => "atomic_uint".to_owned(),
        Type::Atomic(Scalar::I32) => "atomic_int".to_owned(),
        Type::Atomic(s) => msl_scalar(*s).to_owned(),
        Type::Vec(n, s) => format!("{}{n}", msl_scalar(*s)),
        Type::Mat(c, r, s) => format!("{}{c}x{r}", msl_scalar(*s)),
        Type::Array { elem, len: Some(n), .. } | Type::BindingArray { elem, len: n } => {
            format!("metal::array<{}, {n}>", msl_type_from_resolved_with(elem, idents))
        }
        Type::Array { elem, len: None, .. } => msl_type_from_resolved_with(elem, idents),
        Type::Struct(name) => {
            idents.and_then(|m| m.get(name)).cloned().unwrap_or_else(|| msl_ident(name))
        }
        Type::Texture2d(s) => format!("texture2d<{}>", msl_scalar(*s)),
        Type::Texture3d(s) => format!("texture3d<{}>", msl_scalar(*s)),
        Type::Texture2dArray(s) => format!("texture2d_array<{}>", msl_scalar(*s)),
        Type::TextureCube(s) => format!("texturecube<{}>", msl_scalar(*s)),
        Type::TextureDepth2d => "depth2d<float>".to_owned(),
        Type::TextureStorage2d { format, access } => {
            let elem = msl_storage_tex_elem(format);
            let acc = match access {
                AccessMode::Read => "access::read",
                AccessMode::Write => "access::write",
                AccessMode::ReadWrite => "access::read_write",
            };
            format!("texture2d<{elem}, {acc}>")
        }
        Type::Sampler | Type::SamplerComparison => "sampler".to_owned(),
        Type::Ptr { space, inner, access } => {
            format_msl_ptr_type(*space, inner, *access, None, idents)
        }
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

/// Tier 2 argument-buffer wrapper for fixed-size `binding_array<T, N>` (MSL forbids bare
/// `metal::array<texture*, N>` as a `[[buffer(k)]]` pointee type).
pub(super) const MSL_BINDING_ARRAY_HELPER: &str = "template <typename T, size_t N> struct _rune_binding_array { metal::array<T, N> inner; T operator[](uint i) const constant { return inner[i]; } T operator[](int i) const constant { return inner[i]; } };\n\n";

pub(super) fn msl_global_param(
    g: &GlobalSlot,
    emitted_name: &str,
    with_attr: bool,
    shared: &HashSet<String>,
    idents: &HashMap<String, String>,
    module: &ValidatedModule,
) -> String {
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
        | Type::TextureStorage2d { .. } => {
            let ty = module
                .ast
                .globals
                .iter()
                .find(|ag| ag.name == g.name)
                .and_then(|ag| ag.ty.as_ref())
                .and_then(|te| msl_texture_type_from_ast(module, te))
                .unwrap_or_else(|| msl_type_from_resolved_with(&g.ty, Some(idents)));
            format!("{ty} {emitted_name}{attr}")
        }
        Type::BindingArray { elem, len } => {
            let elem_ty = msl_type_from_resolved_with(elem, Some(idents));
            if g.slot.texture.is_some() {
                format!("metal::array<{elem_ty}, {len}> {emitted_name}{attr}")
            } else {
                format!("constant _rune_binding_array<{elem_ty}, {len}>& {emitted_name}{attr}")
            }
        }
        Type::Sampler | Type::SamplerComparison => {
            format!("{} {emitted_name}{attr}", msl_type_from_resolved_with(&g.ty, Some(idents)))
        }
        Type::Array { elem, .. } if g.space == AddressSpace::Storage => {
            let qual = if g.access == Some(AccessMode::Read) { "const device" } else { "device" };
            format!("{qual} {}* {emitted_name}{attr}", msl_type_from_resolved_with(elem, Some(idents)))
        }
        _ if g.space == AddressSpace::Storage => {
            let qual = if g.access == Some(AccessMode::Read) { "const device" } else { "device" };
            format!("{qual} {}& {emitted_name}{attr}", msl_type_from_resolved_with(&g.ty, Some(idents)))
        }
        Type::Array { elem, len: Some(n), .. } if g.space == AddressSpace::Uniform => {
            if let Some((tag, _, _)) = msl_uniform_array_wrap(elem) {
                format!("constant metal::array<{tag}, {n}>& {emitted_name}{attr}")
            } else if let Type::Struct(sn) = &**elem && shared.contains(sn) {
                format!("constant metal::array<_rune_u_{sn}, {n}>& {emitted_name}{attr}")
            } else {
                format!("constant metal::array<{}, {n}>& {emitted_name}{attr}", msl_type_from_resolved_with(elem, Some(idents)))
            }
        }
        Type::Struct(sn) if g.space == AddressSpace::Uniform && shared.contains(sn) => {
            format!("constant _rune_u_{sn}& {emitted_name}{attr}")
        }
        _ => {
            format!("constant {}& {emitted_name}{attr}", msl_type_from_resolved_with(&g.ty, Some(idents)))
        }
    }
}

pub(super) fn builtin_attr_name(attrs: &[Attribute]) -> Option<&str> {
    attrs.iter().find_map(|a| {
        if a.name == "builtin" {
            match a.args.first() {
                Some(AttrArg::Ident(b) | AttrArg::Expr(Expr::Ident(b))) => Some(b.as_str()),
                _ => None,
            }
        } else {
            None
        }
    })
}

/// Maps a validated WGSL `@builtin(...)` name to its trailing MSL attribute.
///
/// Keep this list in sync with `check::io::validate_builtin_name`.
pub(super) fn msl_builtin_attr(b: &str) -> &'static str {
    match b {
        "position" => " [[position]]",
        "vertex_index" => " [[vertex_id]]",
        "instance_index" => " [[instance_id]]",
        "front_facing" => " [[front_facing]]",
        "frag_depth" => " [[depth(any)]]",
        "sample_index" => " [[sample_id]]",
        "sample_mask" => " [[sample_mask]]",
        "global_invocation_id" => " [[thread_position_in_grid]]",
        "local_invocation_id" => " [[thread_position_in_threadgroup]]",
        "workgroup_id" => " [[threadgroup_position_in_grid]]",
        "local_invocation_index" => " [[thread_index_in_threadgroup]]",
        "num_workgroups" => " [[threadgroups_per_grid]]",
        "subgroup_invocation_id" => " [[thread_index_in_simdgroup]]",
        "subgroup_size" => " [[threads_per_simdgroup]]",
        // Unreachable for modules returned by `check::validate_module`.
        _ => "",
    }
}

/// Shader-stage direction for formatting MSL I/O struct field attributes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MslIoRole {
    VsIn,
    VsOut,
    FsIn,
    FsOut,
}

fn msl_interp_attr(
    interpolation: Option<InterpolationType>,
    sampling: Option<InterpolationSampling>,
    ty: &Type,
) -> &'static str {
    use InterpolationSampling as S;
    use InterpolationType as I;
    if interpolation == Some(I::Flat) || is_integer_io_type(ty) {
        return " [[flat]]";
    }
    match (interpolation, sampling) {
        (Some(I::Linear), None | Some(S::Center)) => " [[center_no_perspective]]",
        (Some(I::Linear), Some(S::Centroid)) => " [[centroid_no_perspective]]",
        (Some(I::Linear), Some(S::Sample)) => " [[sample_no_perspective]]",
        (Some(I::Perspective), Some(S::Centroid)) => " [[centroid_perspective]]",
        (Some(I::Perspective), Some(S::Sample)) => " [[sample_perspective]]",
        _ => "",
    }
}

pub(super) fn msl_field_attr(
    binding: &FieldBinding,
    role: MslIoRole,
    interpolation: Option<InterpolationType>,
    sampling: Option<InterpolationSampling>,
    invariant: bool,
    ty: &Type,
) -> String {
    match binding {
        FieldBinding::Builtin(b) => {
            let mut attr = msl_builtin_attr(b).to_owned();
            if invariant && b == "position" && role == MslIoRole::VsOut {
                attr.push_str(" [[invariant]]");
            }
            attr
        }
        FieldBinding::Location { location, blend_src } => match (blend_src, role) {
            (Some(src), _) => format!(" [[color({location}), index({src})]]"),
            (None, MslIoRole::VsIn) => format!(" [[attribute({location})]]"),
            (None, MslIoRole::FsOut) => format!(" [[color({location})]]"),
            (None, MslIoRole::VsOut | MslIoRole::FsIn) => {
                format!(" [[user(locn{location})]]{}", msl_interp_attr(interpolation, sampling, ty))
            }
        },
    }
}

pub(super) fn msl_param_attr(
    attrs: &[Attribute],
    ty: &TypeExpr,
    module: &ValidatedModule,
) -> String {
    if let Some(b) = builtin_attr_name(attrs) {
        return msl_builtin_attr(b).to_owned();
    }
    for a in attrs {
        if a.name == "location"
            && let Some(AttrArg::Expr(Expr::Lit(Literal::Int(loc, _)))) = a.args.first()
        {
            return format!(" [[attribute({loc})]]");
        }
    }
    if resolve_struct_name(module, ty).is_some() {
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

/// In MSL (C++14), `2147483648` promotes to 64-bit `long`, so `-2147483648` becomes `long`
/// instead of `int`; emit `(-2147483647 - 1)` to preserve 32-bit `int` type and value.
pub(super) const MSL_I32_MIN: &str = "(-2147483647 - 1)";

pub(super) fn format_msl_i32(v: i32) -> String {
    if v == i32::MIN { MSL_I32_MIN.to_owned() } else { v.to_string() }
}

pub(super) fn format_msl_float(v: f64, suffix: Option<char>) -> String {
    let sfx = if suffix == Some('h') { 'h' } else { 'f' };
    let s = format!("{v}");
    if s.contains('.') || s.contains('e') || s.contains('E') {
        format!("{s}{sfx}")
    } else {
        format!("{s}.0{sfx}")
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

impl<'a> MslWriter<'a> {
    pub(super) fn msl_type_resolved(&self, ty: &Type) -> String {
        msl_type_from_resolved_with(ty, Some(&self.module_idents))
    }

    pub(super) fn write_msl_uniform_array_helpers(&mut self) {
        let mut needed: BTreeSet<(String, String)> = BTreeSet::new();
        let mut record = |ty: &Type| {
            if let Type::Array { elem, .. } = ty
                && let Some((tag, ety, _)) = msl_uniform_array_wrap(elem)
            {
                needed.insert((tag, ety));
            }
        };
        for sn in self.uniform_only_structs.iter().chain(&self.shared_uniform_structs) {
            if let Some(sl) = self.module.struct_layout_for(sn, true) {
                for fl in &sl.fields {
                    record(&fl.ty);
                }
            }
        }
        for g in self.module.globals() {
            if g.space == AddressSpace::Uniform {
                record(&g.ty);
            }
        }
        for (tag, ety) in &needed {
            writeln!(self.out, "struct alignas(16) {tag} {{ {ety} v; }};").ok();
        }
        if !needed.is_empty() {
            self.out.push('\n');
        }
    }

    pub(super) fn write_msl_struct(&mut self, s: &StructDecl) {
        let is_buf = self.buffer_structs.contains(&s.name);
        let msl_name = self.module_ident(&s.name);
        if self.shared_uniform_structs.contains(&s.name) {
            self.write_msl_struct_variant(s, &msl_name, is_buf, false);
            let u_name = format!("_rune_u_{}", s.name);
            self.write_msl_struct_variant(s, &u_name, true, true);
        } else {
            let in_u = self.uniform_only_structs.contains(&s.name);
            self.write_msl_struct_variant(s, &msl_name, is_buf, in_u);
        }
    }

    fn write_msl_struct_variant(
        &mut self,
        s: &StructDecl,
        out_name: &str,
        is_buf: bool,
        in_uniform: bool,
    ) {
        let layout = self.module.struct_layout_for(&s.name, in_uniform);
        let is_frag_out = self.frag_out_structs.contains(&s.name);
        let role = if self.io_structs.get(&s.name) == Some(&WgslStage::Vertex) {
            MslIoRole::VsIn
        } else if is_frag_out {
            MslIoRole::FsOut
        } else if self.vs_out_structs.contains(&s.name) {
            MslIoRole::VsOut
        } else {
            MslIoRole::FsIn
        };
        let plain_aggregate = self.conflicting_io_structs.contains(&s.name)
            || (!is_frag_out && struct_has_param_only_builtin(self.module, &s.name));
        writeln!(self.out, "struct {out_name} {{").ok();
        let mut cursor = 0u32;
        let mut pad_idx = 0u32;
        let mut has_rta = false;
        for (idx, f) in s.fields.iter().enumerate() {
            let fl = layout.and_then(|sl| sl.fields.get(idx));
            if is_buf && let Some(fl) = fl {
                if fl.offset > cursor {
                    let gap = fl.offset - cursor;
                    writeln!(self.out, "    uint8_t _pad_{pad_idx}[{gap}];").ok();
                    pad_idx += 1;
                }
                if let Type::Array { elem, len: None, .. } = &fl.ty {
                    writeln!(self.out, "    {} {}[1];", self.msl_type_resolved(elem), msl_ident(&f.name)).ok();
                    has_rta = true;
                    cursor = fl.offset;
                    continue;
                }
                let default_ty = self.msl_type_expr(&f.ty);
                let (ty, emitted_size) = msl_buffer_field_type(
                    &fl.ty,
                    &default_ty,
                    self.module,
                    in_uniform,
                    &self.shared_uniform_structs,
                );
                writeln!(self.out, "    {ty} {};", msl_ident(&f.name)).ok();
                cursor = fl.offset + emitted_size;
            } else {
                let ty = self.msl_type_expr(&f.ty);
                let attr = if plain_aggregate {
                    String::new()
                } else {
                    fl.and_then(|fl| {
                        fl.binding.as_ref().map(|b| {
                            msl_field_attr(b, role, fl.interpolation, fl.sampling, fl.invariant, &fl.ty)
                        })
                    })
                    .unwrap_or_default()
                };
                writeln!(self.out, "    {ty} {}{attr};", msl_ident(&f.name)).ok();
            }
        }
        if is_buf && !has_rta && let Some(sl) = layout && sl.size > cursor {
            let tail = sl.size - cursor;
            writeln!(self.out, "    uint8_t _pad_{pad_idx}[{tail}];").ok();
        }
        self.out.push_str("};\n\n");
    }

    pub(super) fn resolve_msl_uniform_type(&self, expr: &Expr) -> Option<Type> {
        match expr {
            Expr::Ident(name) => {
                if let Some(local) = self.locals.get(name) {
                    return local.clone();
                }
                self.globals
                    .iter()
                    .find(|g| g.name == *name && g.space == AddressSpace::Uniform)
                    .map(|g| g.ty.clone())
            }
            Expr::Member { base, field } => {
                let Type::Struct(sn) = self.resolve_msl_uniform_type(base)? else { return None };
                let sl = self.module.struct_layout_for(&sn, true)?;
                sl.fields.iter().find(|f| f.name == *field).map(|f| f.ty.clone())
            }
            Expr::Index { base, .. } => {
                let Type::Array { elem, .. } = self.resolve_msl_uniform_type(base)? else {
                    return None;
                };
                // Wrapped elements are unwrapped via `.v` at the index expression itself.
                if msl_uniform_array_wrap(&elem).is_some() { None } else { Some(*elem) }
            }
            Expr::Unary { op: UnOp::AddrOf | UnOp::Deref, expr } => {
                self.resolve_msl_uniform_type(expr)
            }
            _ => None,
        }
    }

    pub(super) fn msl_local_type_for_init(
        &self,
        ty: Option<&TypeExpr>,
        init_uniform: Option<&Type>,
    ) -> String {
        if let Some(te) = ty {
            if matches!(self.resolve_type_expr(te), Some(Type::Ptr { .. })) {
                return self.msl_type_expr(te);
            }
            match init_uniform {
                Some(Type::Struct(sn)) if self.shared_uniform_structs.contains(sn) => {
                    return format!("_rune_u_{sn}");
                }
                Some(Type::Array { elem, len: Some(n), .. }) => {
                    if let Some((tag, _, _)) = msl_uniform_array_wrap(elem) {
                        return format!("metal::array<{tag}, {n}>");
                    }
                    if let Type::Struct(sn) = &**elem && self.shared_uniform_structs.contains(sn) {
                        return format!("metal::array<_rune_u_{sn}, {n}>");
                    }
                }
                _ => {}
            }
            return self.msl_type_expr(te);
        }
        "auto".to_owned()
    }

    pub(super) fn is_wrapped_msl_uniform_array(&self, base: &Expr) -> bool {
        matches!(
            self.resolve_msl_uniform_type(base),
            Some(Type::Array { elem, .. }) if msl_uniform_array_wrap(&elem).is_some()
        )
    }

    pub(super) fn msl_ctor_name(
        &self,
        callee: &str,
        template_args: &[TemplateArg],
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
                    Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                    _ => "float".to_owned(),
                };
                Some(format!("{scalar}{n}"))
            }
            other => {
                if let Some((c, r, s)) = parse_mat_alias(other) {
                    Some(format!("{}{c}x{r}", msl_scalar(s)))
                } else if let Some((c, r)) = parse_mat_dims(other) {
                    let scalar = match template_args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    Some(format!("{scalar}{c}x{r}"))
                } else {
                    self.module.aliases.get(other).map(|t| self.msl_type_resolved(t))
                }
            }
        }
    }

    pub(super) fn msl_type_expr(&self, ty: &TypeExpr) -> String {
        if let Some(tex) = msl_texture_type_from_ast(self.module, ty) {
            return tex;
        }
        match ty {
            TypeExpr::Named(n) => {
                if let Some(aliased) = self.module.aliases.get(n) {
                    return msl_type_with_shared(
                        aliased,
                        &self.shared_uniform_structs,
                        &self.module_idents,
                    );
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
                    "sampler" | "sampler_comparison" => "sampler".to_owned(),
                    other => parse_mat_alias(other).map_or_else(
                        || self.module_ident(other),
                        |(c, r, s)| format!("{}{c}x{r}", msl_scalar(s)),
                    ),
                }
            }
            TypeExpr::Template { name, args } => match name.as_str() {
                "vec2" | "vec3" | "vec4" => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    format!("{s}{}", &name[3..4])
                }
                _ if parse_mat_dims(name).is_some() => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    format!("{s}{}", &name[3..])
                }
                "array" => {
                    let elem = match args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    match args.get(1) {
                        Some(TemplateArg::Expr(e)) => {
                            format!("metal::array<{elem}, {}>", self.emit_expr(e))
                        }
                        _ => format!("{elem}*"),
                    }
                }
                "atomic" => match args.first() {
                    Some(TemplateArg::Type(TypeExpr::Named(n))) if n == "i32" => {
                        "atomic_int".to_owned()
                    }
                    _ => "atomic_uint".to_owned(),
                },
                "ptr" => self.msl_ptr_type_from_ast(args).unwrap_or_else(|| name.clone()),
                _ => name.clone(),
            },
        }
    }
}