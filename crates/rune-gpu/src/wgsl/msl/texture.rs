//! Typed MSL texture spellings, alias-peeling classification, and texture builtin lowering.

#![forbid(unsafe_code)]

use super::MslWriter;
use crate::wgsl::ast::{Expr, TemplateArg, TypeExpr};
use crate::wgsl::check::{Type, ValidatedModule};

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
    fn msl_texture_kind(&self, expr: Option<&Expr>) -> Option<MslTexKind> {
        let Expr::Ident(name) = expr? else { return None };
        if let Some(te) = self.local_ast_tys.get(name) {
            return tex_kind_from_ast(peel_ast_alias(self.module, te));
        }
        if let Some(te) =
            self.module.ast.globals.iter().find(|g| g.name == *name).and_then(|g| g.ty.as_ref())
        {
            return tex_kind_from_ast(peel_ast_alias(self.module, te));
        }
        let g = self.module.globals().iter().find(|g| g.name == *name)?;
        match &g.ty {
            Type::Texture2d(_) => Some(MslTexKind::Tex2d),
            Type::Texture2dArray(_) => Some(MslTexKind::Tex2dArray),
            Type::Texture3d(_) => Some(MslTexKind::Tex3d),
            Type::TextureCube(_) => Some(MslTexKind::TexCube),
            Type::TextureDepth2d => Some(MslTexKind::Depth2d),
            Type::TextureStorage2d { .. } => Some(MslTexKind::Storage2d),
            _ => None,
        }
    }

    pub(super) fn emit_msl_texture_call(
        &self,
        callee: &str,
        args: &[Expr],
        a: &[String],
    ) -> Option<String> {
        match callee {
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
                    let helper = if is_3d { &self.tex_dims3_fn } else { &self.tex_dims2_fn };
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
            "textureDimensions" if !a.is_empty() => {
                if self.msl_texture_kind(args.first()).is_some_and(MslTexKind::is_3d) {
                    Some(format!(
                        "uint3({0}.get_width(), {0}.get_height(), {0}.get_depth())",
                        a[0]
                    ))
                } else {
                    Some(format!("uint2({0}.get_width(), {0}.get_height())", a[0]))
                }
            }
            "textureNumLayers" if !a.is_empty() => Some(format!("{}.get_array_size()", a[0])),
            "textureNumLevels" if !a.is_empty() => Some(format!("{}.get_num_mip_levels()", a[0])),
            "textureNumSamples" if !a.is_empty() => Some(format!("{}.get_num_samples()", a[0])),
            _ => None,
        }
    }
}
