//! MSL type, slot, attribute, and operator formatting helpers.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;

use super::{GlobalSlot, MslWriter};
use crate::wgsl::WgslStage;
use crate::wgsl::ast::*;
use crate::wgsl::check::{FieldBinding, Scalar, Type, ValidatedModule};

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

pub(super) fn msl_global_param(
    g: &GlobalSlot,
    with_attr: bool,
    shared: &HashSet<String>,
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
        Type::Array { elem, len: Some(n), .. } if g.space == AddressSpace::Uniform => {
            if let Some((tag, _, _)) = msl_uniform_array_wrap(elem) {
                format!("constant metal::array<{tag}, {n}>& {}{attr}", g.name)
            } else if let Type::Struct(sn) = &**elem && shared.contains(sn) {
                format!("constant metal::array<_rune_u_{sn}, {n}>& {}{attr}", g.name)
            } else {
                format!("constant metal::array<{}, {n}>& {}{attr}", msl_type_from_resolved(elem), g.name)
            }
        }
        Type::Struct(sn) if g.space == AddressSpace::Uniform && shared.contains(sn) => {
            format!("constant _rune_u_{sn}& {}{attr}", g.name)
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
        if self.shared_uniform_structs.contains(&s.name) {
            self.write_msl_struct_variant(s, &s.name, is_buf, false);
            let u_name = format!("_rune_u_{}", s.name);
            self.write_msl_struct_variant(s, &u_name, true, true);
        } else {
            let in_u = self.uniform_only_structs.contains(&s.name);
            self.write_msl_struct_variant(s, &s.name, is_buf, in_u);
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
        let is_vs_in = self.io_structs.get(&s.name) == Some(&WgslStage::Vertex);
        writeln!(self.out, "struct {out_name} {{").ok();
        let mut cursor = 0u32;
        let mut pad_idx = 0u32;
        for (idx, f) in s.fields.iter().enumerate() {
            let fl = layout.and_then(|sl| sl.fields.get(idx));
            if is_buf && let Some(fl) = fl {
                if fl.offset > cursor {
                    let gap = fl.offset - cursor;
                    writeln!(self.out, "    uint8_t _pad_{pad_idx}[{gap}];").ok();
                    pad_idx += 1;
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
                let attr = fl
                    .and_then(|fl| fl.binding.as_ref())
                    .map(|b| msl_field_attr(b, is_vs_in))
                    .unwrap_or_default();
                writeln!(self.out, "    {ty} {}{attr};", msl_ident(&f.name)).ok();
            }
        }
        if is_buf && let Some(sl) = layout && sl.size > cursor {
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
            _ => None,
        }
    }

    pub(super) fn msl_local_type_for_init(
        &self,
        ty: Option<&TypeExpr>,
        init_uniform: Option<&Type>,
    ) -> String {
        if ty.is_some() {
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
        }
        ty.map(|t| self.msl_type_expr(t)).unwrap_or_else(|| "auto".to_owned())
    }

    pub(super) fn is_wrapped_msl_uniform_array(&self, base: &Expr) -> bool {
        matches!(
            self.resolve_msl_uniform_type(base),
            Some(Type::Array { elem, .. }) if msl_uniform_array_wrap(&elem).is_some()
        )
    }
}