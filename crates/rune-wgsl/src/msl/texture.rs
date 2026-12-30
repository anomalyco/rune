//! Typed MSL texture spellings, alias-peeling classification, and texture builtin lowering.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt::Write as _;

use super::ext_sizes::MslHelperNames;
use super::{GlobalSlot, MslWriter};
use crate::ast::{Expr, TemplateArg, TypeExpr};
use crate::check::{Scalar, Type, ValidatedModule};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MslTexKind {
    Tex2d,
    Tex2dArray,
    Tex2dMs,
    Tex3d,
    TexCube,
    TexCubeArray,
    Depth2d,
    Depth2dArray,
    Depth2dMs,
    DepthCube,
    DepthCubeArray,
    Storage2d,
    Storage2dArray,
    Storage3d,
    External,
}

/// Returns `true` when `ty` resolves (through aliases) to `texture_external`.
pub(super) fn is_ext_tex_type(module: &ValidatedModule, ty: &TypeExpr) -> bool {
    matches!(peel_ast_alias(module, ty), TypeExpr::Named(n) if n == "texture_external")
}

/// Allocates collision-free `[p0, p1, p2, params]` names for each `texture_external` global.
pub(super) fn alloc_ext_tex_globals(
    globals: &[GlobalSlot],
    names: &mut MslHelperNames,
) -> HashMap<String, [String; 4]> {
    globals
        .iter()
        .filter(|g| g.ty == Type::TextureExternal)
        .map(|g| (g.name.clone(), names.alloc_ext_tex(&g.name)))
        .collect()
}

/// Formats the 4 expanded MSL parameters (3 texture planes + 1 params buffer) for `texture_external`.
pub(super) fn format_ext_tex_params(
    parts: &[String; 4],
    slots: Option<([u8; 3], u8)>,
    params_ty: &str,
) -> String {
    let [p0, p1, p2, params] = parts;
    if let Some(([t0, t1, t2], b)) = slots {
        format!(
            "texture2d<float> {p0} [[texture({t0})]], texture2d<float> {p1} [[texture({t1})]], \
             texture2d<float> {p2} [[texture({t2})]], constant {params_ty}& {params} [[buffer({b})]]"
        )
    } else {
        format!(
            "texture2d<float> {p0}, texture2d<float> {p1}, texture2d<float> {p2}, \
             constant {params_ty}& {params}"
        )
    }
}

/// Emits the 208-byte `ExternalTextureParams` MSL uniform struct matching `external_texture.rs`.
pub(super) fn write_ext_tex_types(out: &mut String, names: &MslHelperNames) {
    let (tf, params) = (&names.ext_transfer, &names.ext_params);
    writeln!(
        out,
        "struct {tf} {{ float a; float b; float g; float k; }};\n\
         struct {params} {{\n    \
         float4x4 yuv_conversion_matrix;\n    \
         float3x3 gamut_conversion_matrix;\n    \
         {tf} src_transfer_function;\n    \
         {tf} dst_transfer_function;\n    \
         float3x2 sample_transform;\n    \
         float3x2 load_transform;\n    \
         uint2 size;\n    \
         uint num_planes;\n    \
         uint _pad;\n\
         }};\n"
    )
    .ok();
}

/// Emits inline `texture_external` dimension, color-conversion, clamped sample, and load helpers.
pub(super) fn write_ext_tex_helpers(out: &mut String, names: &MslHelperNames) {
    let (p, conv, dims, sample, load) = (
        &names.ext_params,
        &names.ext_convert,
        &names.ext_dims,
        &names.ext_sample,
        &names.ext_load,
    );
    writeln!(
        out,
        "inline uint2 {dims}(texture2d<float> p0, constant {p}& params) {{\n    \
         return all(params.size == uint2(0u)) ? uint2(p0.get_width(), p0.get_height()) : params.size;\n\
         }}\n\
         inline float4 {conv}(float4 yuv, constant {p}& params) {{\n    \
         float3 sg = (params.yuv_conversion_matrix * yuv).rgb;\n    \
         float3 sl = metal::select(\n        \
         pow(max((sg + params.src_transfer_function.a - 1.0f) / params.src_transfer_function.a, float3(0.0f)), float3(params.src_transfer_function.g)),\n        \
         sg / params.src_transfer_function.k, sg < float3(params.src_transfer_function.k * params.src_transfer_function.b));\n    \
         float3 dl = params.gamut_conversion_matrix * sl;\n    \
         float3 dg = metal::select(\n        \
         params.dst_transfer_function.a * pow(max(dl, float3(0.0f)), float3(1.0f / params.dst_transfer_function.g)) - (params.dst_transfer_function.a - 1.0f),\n        \
         params.dst_transfer_function.k * dl, dl < float3(params.dst_transfer_function.b));\n    \
         return float4(dg, 1.0f);\n\
         }}\n\
         inline float4 {sample}(texture2d<float> p0, texture2d<float> p1, texture2d<float> p2, constant {p}& params, sampler smp, float2 coord) {{\n    \
         float2 uv = params.sample_transform * float3(coord, 1.0f);\n    \
         float2 b0 = params.sample_transform * float3(0.0f, 0.0f, 1.0f);\n    \
         float2 b1 = params.sample_transform * float3(1.0f, 1.0f, 1.0f);\n    \
         float2 lo = min(b0, b1); float2 hi = max(b0, b1);\n    \
         float2 h0 = 0.5f / float2(max(p0.get_width(), 1u), max(p0.get_height(), 1u));\n    \
         float2 uv0 = clamp(uv, lo + h0, hi - h0);\n    \
         if (params.num_planes == 1u) {{ return p0.sample(smp, uv0, level(0.0f)); }}\n    \
         float2 h1 = 0.5f / float2(max(p1.get_width(), 1u), max(p1.get_height(), 1u));\n    \
         float2 uv1 = clamp(uv, lo + h1, hi - h1);\n    \
         float y = p0.sample(smp, uv0, level(0.0f)).r;\n    \
         float2 cbcr;\n    \
         if (params.num_planes == 2u) {{\n        \
         cbcr = p1.sample(smp, uv1, level(0.0f)).rg;\n    \
         }} else {{\n        \
         float2 h2 = 0.5f / float2(max(p2.get_width(), 1u), max(p2.get_height(), 1u));\n        \
         cbcr = float2(p1.sample(smp, uv1, level(0.0f)).r, p2.sample(smp, clamp(uv, lo + h2, hi - h2), level(0.0f)).r);\n    \
         }}\n    \
         return {conv}(float4(y, cbcr.x, cbcr.y, 1.0f), params);\n\
         }}\n\
         inline float4 {load}(texture2d<float> p0, texture2d<float> p1, texture2d<float> p2, constant {p}& params, uint2 coord) {{\n    \
         uint2 lim = uint2(max(int2({dims}(p0, params)) - int2(1), int2(0)));\n    \
         float2 xf = round(params.load_transform * float3(float2(min(coord, lim)), 1.0f));\n    \
         uint2 d0 = uint2(max(p0.get_width(), 1u), max(p0.get_height(), 1u));\n    \
         uint2 c0 = min(uint2(max(xf, float2(0.0f))), d0 - uint2(1u));\n    \
         if (params.num_planes == 1u) {{ return p0.read(c0, 0u); }}\n    \
         uint2 d1 = uint2(max(p1.get_width(), 1u), max(p1.get_height(), 1u));\n    \
         uint2 c1 = min((c0 * d1) / d0, d1 - uint2(1u));\n    \
         float y = p0.read(c0, 0u).r;\n    \
         float2 cbcr;\n    \
         if (params.num_planes == 2u) {{\n        \
         cbcr = p1.read(c1, 0u).rg;\n    \
         }} else {{\n        \
         uint2 d2 = uint2(max(p2.get_width(), 1u), max(p2.get_height(), 1u));\n        \
         uint2 c2 = min((c0 * d2) / d0, d2 - uint2(1u));\n        \
         cbcr = float2(p1.read(c1, 0u).r, p2.read(c2, 0u).r);\n    \
         }}\n    \
         return {conv}(float4(y, cbcr.x, cbcr.y, 1.0f), params);\n\
         }}\n\
         inline float4 {load}(texture2d<float> p0, texture2d<float> p1, texture2d<float> p2, constant {p}& params, int2 coord) {{\n    \
         return {load}(p0, p1, p2, params, uint2(max(coord, int2(0))));\n\
         }}\n"
    )
    .ok();
}

/// Emits the inline `textureSampleBaseClampToEdge` helper for regular `texture_2d<f32>` textures.
pub(super) fn write_sample2d_clamp_helper(out: &mut String, name: &str) {
    writeln!(
        out,
        "inline float4 {name}(texture2d<float> t, sampler s, float2 uv) {{\n    \
         float2 h = 0.5f / float2(max(t.get_width(), 1u), max(t.get_height(), 1u));\n    \
         return t.sample(s, clamp(uv, h, float2(1.0f) - h), level(0.0f));\n\
         }}\n"
    )
    .ok();
}

impl MslTexKind {
    const fn is_array(self) -> bool {
        matches!(
            self,
            Self::Tex2dArray
                | Self::TexCubeArray
                | Self::Depth2dArray
                | Self::DepthCubeArray
                | Self::Storage2dArray
        )
    }

    const fn is_cube(self) -> bool {
        matches!(self, Self::TexCube | Self::TexCubeArray | Self::DepthCube | Self::DepthCubeArray)
    }

    const fn is_3d(self) -> bool {
        matches!(self, Self::Tex3d | Self::Storage3d)
    }

    const fn is_depth(self) -> bool {
        matches!(
            self,
            Self::Depth2d
                | Self::Depth2dArray
                | Self::Depth2dMs
                | Self::DepthCube
                | Self::DepthCubeArray
        )
    }
}

pub(super) fn msl_storage_tex_elem(format: &str) -> &'static str {
    if format.ends_with("uint") {
        "uint"
    } else if format.ends_with("sint") {
        "int"
    } else {
        "float"
    }
}

pub(super) fn peel_ast_alias<'b>(
    module: &'b ValidatedModule,
    mut ty: &'b TypeExpr,
) -> &'b TypeExpr {
    for _ in 0..=module.ast.aliases.len() {
        let TypeExpr::Named(n) = ty else { break };
        let Some(a) = module.ast.aliases.iter().find(|a| a.name == *n) else { break };
        ty = &a.ty;
    }
    ty
}

pub(super) fn msl_texture_type_from_ast(
    module: &ValidatedModule,
    ty: &TypeExpr,
) -> Option<String> {
    match peel_ast_alias(module, ty) {
        TypeExpr::Named(n) => match n.as_str() {
            "texture_depth_2d" => Some("depth2d<float>".to_owned()),
            "texture_depth_2d_array" => Some("depth2d_array<float>".to_owned()),
            "texture_depth_multisampled_2d" => Some("depth2d_ms<float>".to_owned()),
            "texture_depth_cube" => Some("depthcube<float>".to_owned()),
            "texture_depth_cube_array" => Some("depthcube_array<float>".to_owned()),
            _ => None,
        },
        TypeExpr::Template { name, args } => match name.as_str() {
            "texture_2d"
            | "texture_2d_array"
            | "texture_multisampled_2d"
            | "texture_3d"
            | "texture_cube"
            | "texture_cube_array" => {
                let scalar = match args.first() {
                    Some(TemplateArg::Type(t)) => match peel_ast_alias(module, t) {
                        TypeExpr::Named(sn) if sn == "u32" => "uint",
                        TypeExpr::Named(sn) if sn == "i32" => "int",
                        TypeExpr::Named(sn) if sn == "f16" => "half",
                        _ => "float",
                    },
                    _ => "float",
                };
                let kind = match name.as_str() {
                    "texture_2d" => "texture2d",
                    "texture_2d_array" => "texture2d_array",
                    "texture_multisampled_2d" => "texture2d_ms",
                    "texture_3d" => "texture3d",
                    "texture_cube" => "texturecube",
                    _ => "texturecube_array",
                };
                Some(format!("{kind}<{scalar}>"))
            }
            "texture_storage_2d" | "texture_storage_2d_array" | "texture_storage_3d" => {
                let elem = match args.first() {
                    Some(TemplateArg::Type(TypeExpr::Named(f))) => msl_storage_tex_elem(f),
                    _ => "float",
                };
                let acc = match args.get(1) {
                    Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "read" => "access::read",
                    Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "read_write" => {
                        "access::read_write"
                    }
                    _ => "access::write",
                };
                let kind = match name.as_str() {
                    "texture_storage_2d_array" => "texture2d_array",
                    "texture_storage_3d" => "texture3d",
                    _ => "texture2d",
                };
                Some(format!("{kind}<{elem}, {acc}>"))
            }
            _ => None,
        },
    }
}

fn tex_kind_from_ast(ty: &TypeExpr) -> Option<MslTexKind> {
    match ty {
        TypeExpr::Named(n) => match n.as_str() {
            "texture_depth_2d" => Some(MslTexKind::Depth2d),
            "texture_depth_2d_array" => Some(MslTexKind::Depth2dArray),
            "texture_depth_multisampled_2d" => Some(MslTexKind::Depth2dMs),
            "texture_depth_cube" => Some(MslTexKind::DepthCube),
            "texture_depth_cube_array" => Some(MslTexKind::DepthCubeArray),
            "texture_external" => Some(MslTexKind::External),
            _ => None,
        },
        TypeExpr::Template { name, .. } => match name.as_str() {
            "texture_2d" => Some(MslTexKind::Tex2d),
            "texture_2d_array" => Some(MslTexKind::Tex2dArray),
            "texture_multisampled_2d" => Some(MslTexKind::Tex2dMs),
            "texture_3d" => Some(MslTexKind::Tex3d),
            "texture_cube" => Some(MslTexKind::TexCube),
            "texture_cube_array" => Some(MslTexKind::TexCubeArray),
            "texture_storage_2d" => Some(MslTexKind::Storage2d),
            "texture_storage_2d_array" => Some(MslTexKind::Storage2dArray),
            "texture_storage_3d" => Some(MslTexKind::Storage3d),
            _ => None,
        },
    }
}

fn split_coord_array(rest: &[String], kind: MslTexKind) -> Option<(&str, Option<&str>, &[String])> {
    let coord = rest.first()?.as_str();
    if kind.is_array() {
        Some((coord, Some(rest.get(1)?.as_str()), &rest[2..]))
    } else {
        Some((coord, None, &rest[1..]))
    }
}

fn fmt_tex_call(
    tex: &str,
    method: &str,
    smp: &str,
    coord: &str,
    layer: Option<&str>,
    middle: &[String],
    offset: Option<&str>,
) -> String {
    let mut out = format!("{tex}.{method}({smp}, {coord}");
    if let Some(l) = layer {
        out.push_str(", uint(");
        out.push_str(l);
        out.push(')');
    }
    for m in middle {
        out.push_str(", ");
        out.push_str(m);
    }
    if let Some(off) = offset {
        out.push_str(", ");
        out.push_str(off);
    }
    out.push(')');
    out
}

impl<'a> MslWriter<'a> {
    fn binding_array_elem(&self, expr: &Expr) -> Option<&Type> {
        let Expr::Index { base, .. } = expr else { return None };
        let Expr::Ident(name) = base.as_ref() else { return None };
        if self.locals.contains_key(name) {
            return None;
        }
        let g = self.module.globals().iter().find(|g| g.name == *name)?;
        match &g.ty {
            Type::BindingArray { elem, .. } => Some(elem.as_ref()),
            _ => None,
        }
    }

    fn msl_texture_kind(&self, expr: Option<&Expr>) -> Option<MslTexKind> {
        let expr = expr?;
        let resolved = if let Some(elem) = self.binding_array_elem(expr) {
            elem
        } else {
            let Expr::Ident(name) = expr else { return None };
            if let Some(te) = self.local_ast_tys.get(name) {
                return tex_kind_from_ast(peel_ast_alias(self.module, te));
            }
            if let Some(te) =
                self.module.ast.globals.iter().find(|g| g.name == *name).and_then(|g| g.ty.as_ref())
            {
                return tex_kind_from_ast(peel_ast_alias(self.module, te));
            }
            &self.module.globals().iter().find(|g| g.name == *name)?.ty
        };
        match resolved {
            Type::Texture2d(_) => Some(MslTexKind::Tex2d),
            Type::Texture2dArray(_) => Some(MslTexKind::Tex2dArray),
            Type::Texture3d(_) => Some(MslTexKind::Tex3d),
            Type::TextureCube(_) => Some(MslTexKind::TexCube),
            Type::TextureDepth2d => Some(MslTexKind::Depth2d),
            Type::TextureStorage2d { .. } => Some(MslTexKind::Storage2d),
            Type::TextureExternal => Some(MslTexKind::External),
            _ => None,
        }
    }

    pub(super) fn is_texture_expr(&self, expr: Option<&Expr>) -> bool {
        self.msl_texture_kind(expr).is_some()
    }

    pub(super) fn is_texture_3d(&self, expr: Option<&Expr>) -> bool {
        self.msl_texture_kind(expr).is_some_and(MslTexKind::is_3d)
    }

    pub(super) fn is_texture_array(&self, expr: Option<&Expr>) -> bool {
        self.msl_texture_kind(expr).is_some_and(MslTexKind::is_array)
    }

    pub(super) fn ext_tex_parts_of(&self, expr: Option<&Expr>) -> Option<&[String; 4]> {
        let Expr::Ident(name) = expr? else { return None };
        if self.renames.contains_key(name) || self.msl_texture_kind(expr) != Some(MslTexKind::External) {
            return None;
        }
        self.ext_param_names.get(name).or_else(|| {
            (!self.locals.contains_key(name))
                .then(|| {
                    self.ext_global_arg_names.get(name).or_else(|| self.ext_global_names.get(name))
                })
                .flatten()
        })
    }

    pub(super) fn write_ext_tex_helper_param(&mut self, name: &str) {
        self.has_ext_tex_param = true;
        let parts = self.names.alloc_ext_tex(name);
        for part in &parts {
            self.param_names.insert(part.clone());
            self.used_names.insert(part.clone());
        }
        self.out.push_str(&format_ext_tex_params(&parts, None, &self.names.ext_params));
        self.ext_param_names.insert(name.to_owned(), parts);
    }

    pub(super) fn texture_read_scalar(&self, expr: Option<&Expr>) -> Option<Scalar> {
        let expr = expr?;
        let resolved = if let Some(elem) = self.binding_array_elem(expr) {
            elem
        } else {
            let Expr::Ident(name) = expr else { return None };
            if let Some(te) = self.local_ast_tys.get(name) {
                let s = msl_texture_type_from_ast(self.module, te)?;
                return Some(if s.contains("<uint") {
                    Scalar::U32
                } else if s.contains("<int") {
                    Scalar::I32
                } else if s.contains("<half") {
                    Scalar::F16
                } else {
                    Scalar::F32
                });
            }
            &self.module.globals().iter().find(|g| g.name == *name)?.ty
        };
        Some(match resolved {
            Type::Texture2d(s) | Type::Texture3d(s) | Type::Texture2dArray(s) | Type::TextureCube(s) => *s,
            Type::TextureStorage2d { format, .. } => match msl_storage_tex_elem(format) {
                "uint" => Scalar::U32,
                "int" => Scalar::I32,
                _ => Scalar::F32,
            },
            _ => Scalar::F32,
        })
    }

    pub(super) fn emit_msl_texture_call(
        &self,
        callee: &str,
        args: &[Expr],
        a: &[String],
    ) -> Option<String> {
        match callee {
            "textureSampleBaseClampToEdge" if a.len() == 3 => {
                if let Some([p0, p1, p2, params]) = self.ext_tex_parts_of(args.first()) {
                    self.need_ext_tex_helpers.set(true);
                    let (f, smp, uv) = (&self.names.ext_sample, &a[1], &a[2]);
                    Some(format!("{f}({p0}, {p1}, {p2}, {params}, {smp}, {uv})"))
                } else {
                    self.need_sample2d_clamp.set(true);
                    let (f, tex, smp, uv) = (&self.names.sample2d_clamp, &a[0], &a[1], &a[2]);
                    Some(format!("{f}({tex}, {smp}, {uv})"))
                }
            }
            "textureSample" if a.len() >= 3 => {
                let kind = self.msl_texture_kind(args.first()).unwrap_or(MslTexKind::Tex2d);
                let (coord, layer, tail) = split_coord_array(&a[2..], kind)?;
                let off = (!kind.is_cube()).then(|| tail.first().map(String::as_str)).flatten();
                Some(fmt_tex_call(&a[0], "sample", &a[1], coord, layer, &[], off))
            }
            "textureSampleLevel" if a.len() >= 4 => {
                let kind = self.msl_texture_kind(args.first()).unwrap_or(MslTexKind::Tex2d);
                let (coord, layer, tail) = split_coord_array(&a[2..], kind)?;
                let lod = tail.first()?;
                let lod_arg = if kind.is_depth() {
                    format!("level(float({lod}))")
                } else {
                    format!("level({lod})")
                };
                let off = (!kind.is_cube()).then(|| tail.get(1).map(String::as_str)).flatten();
                Some(fmt_tex_call(&a[0], "sample", &a[1], coord, layer, &[lod_arg], off))
            }
            "textureSampleBias" if a.len() >= 4 => {
                let kind = self.msl_texture_kind(args.first()).unwrap_or(MslTexKind::Tex2d);
                let (coord, layer, tail) = split_coord_array(&a[2..], kind)?;
                let bias_arg = format!("bias({})", tail.first()?);
                let off = (!kind.is_cube()).then(|| tail.get(1).map(String::as_str)).flatten();
                Some(fmt_tex_call(&a[0], "sample", &a[1], coord, layer, &[bias_arg], off))
            }
            "textureSampleGrad" if a.len() >= 5 => {
                let kind = self.msl_texture_kind(args.first()).unwrap_or(MslTexKind::Tex2d);
                let (coord, layer, tail) = split_coord_array(&a[2..], kind)?;
                let grad_fn = if kind.is_3d() {
                    "gradient3d"
                } else if kind.is_cube() {
                    "gradientcube"
                } else {
                    "gradient2d"
                };
                let grad_arg = format!("{grad_fn}({}, {})", tail.first()?, tail.get(1)?);
                let off = (!kind.is_cube()).then(|| tail.get(2).map(String::as_str)).flatten();
                Some(fmt_tex_call(&a[0], "sample", &a[1], coord, layer, &[grad_arg], off))
            }
            "textureSampleCompare" if a.len() >= 4 => {
                let kind = self.msl_texture_kind(args.first()).unwrap_or(MslTexKind::Depth2d);
                let (coord, layer, tail) = split_coord_array(&a[2..], kind)?;
                let off = (!kind.is_cube()).then(|| tail.get(1).map(String::as_str)).flatten();
                Some(fmt_tex_call(&a[0], "sample_compare", &a[1], coord, layer, &[tail.first()?.clone()], off))
            }
            "textureSampleCompareLevel" if a.len() >= 4 => {
                let kind = self.msl_texture_kind(args.first()).unwrap_or(MslTexKind::Depth2d);
                let (coord, layer, tail) = split_coord_array(&a[2..], kind)?;
                let off = (!kind.is_cube()).then(|| tail.get(1).map(String::as_str)).flatten();
                let mid = [tail.first()?.clone(), "level(0)".to_owned()];
                Some(fmt_tex_call(&a[0], "sample_compare", &a[1], coord, layer, &mid, off))
            }
            "textureGatherCompare" if a.len() >= 4 => {
                let kind = self.msl_texture_kind(args.first()).unwrap_or(MslTexKind::Depth2d);
                let (coord, layer, tail) = split_coord_array(&a[2..], kind)?;
                let off = (!kind.is_cube()).then(|| tail.get(1).map(String::as_str)).flatten();
                Some(fmt_tex_call(&a[0], "gather_compare", &a[1], coord, layer, &[tail.first()?.clone()], off))
            }
            "textureGather" => {
                if a.len() >= 4
                    && let Some(kind) = self.msl_texture_kind(args.get(1))
                {
                    let comp = match self.module.eval_const_u32(&args[0]) {
                        Some(0) => "component::x",
                        Some(1) => "component::y",
                        Some(2) => "component::z",
                        Some(3) => "component::w",
                        _ => return None,
                    };
                    let (coord, layer, tail) = split_coord_array(&a[3..], kind)?;
                    if kind.is_cube() {
                        Some(fmt_tex_call(&a[1], "gather", &a[2], coord, layer, &[comp.to_owned()], None))
                    } else {
                        let off = tail.first().map_or("int2(0)", String::as_str).to_owned();
                        Some(fmt_tex_call(&a[1], "gather", &a[2], coord, layer, &[off, comp.to_owned()], None))
                    }
                } else if a.len() >= 3
                    && let Some(kind) = self.msl_texture_kind(args.first())
                {
                    let (coord, layer, tail) = split_coord_array(&a[2..], kind)?;
                    let off = (!kind.is_cube()).then(|| tail.first().map(String::as_str)).flatten();
                    Some(fmt_tex_call(&a[0], "gather", &a[1], coord, layer, &[], off))
                } else {
                    None
                }
            }
            "textureLoad" => match self.msl_texture_kind(args.first()) {
                Some(MslTexKind::External) if a.len() >= 2 => {
                    let [p0, p1, p2, params] = self.ext_tex_parts_of(args.first())?;
                    self.need_ext_tex_helpers.set(true);
                    Some(format!("{}({p0}, {p1}, {p2}, {params}, {})", self.names.ext_load, a[1]))
                }
                Some(MslTexKind::Tex2dArray | MslTexKind::Depth2dArray) if a.len() >= 4 => {
                    Some(format!("{}.read(uint2({}), uint({}), uint({}))", a[0], a[1], a[2], a[3]))
                }
                Some(MslTexKind::Tex3d) if a.len() >= 3 => {
                    Some(format!("{}.read(uint3({}), uint({}))", a[0], a[1], a[2]))
                }
                Some(
                    MslTexKind::Tex2d
                    | MslTexKind::Depth2d
                    | MslTexKind::Tex2dMs
                    | MslTexKind::Depth2dMs
                    | MslTexKind::Storage2dArray,
                ) if a.len() >= 3 => {
                    Some(format!("{}.read(uint2({}), uint({}))", a[0], a[1], a[2]))
                }
                Some(MslTexKind::Storage3d) if a.len() >= 2 => {
                    Some(format!("{}.read(uint3({}))", a[0], a[1]))
                }
                Some(MslTexKind::Storage2d) if a.len() >= 2 => {
                    Some(format!("{}.read(uint2({}))", a[0], a[1]))
                }
                _ if a.len() >= 3 => Some(format!("{}.read(uint2({}), uint({}))", a[0], a[1], a[2])),
                _ if a.len() == 2 => Some(format!("{}.read(uint2({}))", a[0], a[1])),
                _ => None,
            },
            "textureStore" => match self.msl_texture_kind(args.first()) {
                Some(MslTexKind::Storage2dArray) if a.len() >= 4 => {
                    Some(format!("{}.write({}, uint2({}), uint({}))", a[0], a[3], a[1], a[2]))
                }
                Some(MslTexKind::Storage3d) if a.len() >= 3 => {
                    Some(format!("{}.write({}, uint3({}))", a[0], a[2], a[1]))
                }
                _ if a.len() >= 3 => Some(format!("{}.write({}, uint2({}))", a[0], a[2], a[1])),
                _ => None,
            },
            "textureDimensions" if a.len() >= 2 => {
                let is_3d = self.msl_texture_kind(args.first()).is_some_and(MslTexKind::is_3d);
                if !matches!(args[1], Expr::Lit(_) | Expr::Ident(_)) {
                    self.need_tex_dims_helper.set(true);
                    let helper = if is_3d { &self.names.tex_dims3 } else { &self.names.tex_dims2 };
                    Some(format!("{helper}({}, uint({}))", a[0], a[1]))
                } else if is_3d {
                    Some(format!(
                        "uint3({0}.get_width({1}), {0}.get_height({1}), {0}.get_depth({1}))",
                        a[0], a[1]
                    ))
                } else {
                    Some(format!("uint2({0}.get_width({1}), {0}.get_height({1}))", a[0], a[1]))
                }
            }
            "textureDimensions" if !a.is_empty() => match self.msl_texture_kind(args.first()) {
                Some(MslTexKind::External) => {
                    let [p0, _, _, params] = self.ext_tex_parts_of(args.first())?;
                    self.need_ext_tex_helpers.set(true);
                    Some(format!("{}({p0}, {params})", self.names.ext_dims))
                }
                Some(k) if k.is_3d() => Some(format!(
                    "uint3({0}.get_width(), {0}.get_height(), {0}.get_depth())",
                    a[0]
                )),
                _ => Some(format!("uint2({0}.get_width(), {0}.get_height())", a[0])),
            },
            "textureNumLayers" if !a.is_empty() => Some(format!("{}.get_array_size()", a[0])),
            "textureNumLevels" if !a.is_empty() => Some(format!("{}.get_num_mip_levels()", a[0])),
            "textureNumSamples" if !a.is_empty() => Some(format!("{}.get_num_samples()", a[0])),
            _ => None,
        }
    }
}
