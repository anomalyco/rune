//! HLSL SM 5.1 texture classification, element-type lookup, dimension query helpers, and builtin
//! call lowering.

#![forbid(unsafe_code)]

use std::fmt::Write as _;

use super::HlslWriter;
use super::builtins::{HlslBuiltinMask, scan_hlsl_builtins};
use crate::ast::{Expr, TypeExpr};
use crate::check::{Scalar, Type};

const TEX_ELEMS: &[&str] = &["float4", "uint4", "int4", "float"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HlslTexKind {
    Tex2d,
    Tex2dArray,
    Tex2dMs,
    Tex3d,
    TexCube,
    TexCubeArray,
    Storage2d,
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

fn hlsl_tex_kind_from_name(ty: &str) -> Option<HlslTexKind> {
    if ty.starts_with("Texture2DArray<") {
        Some(HlslTexKind::Tex2dArray)
    } else if ty.starts_with("Texture2DMS<") {
        Some(HlslTexKind::Tex2dMs)
    } else if ty.starts_with("Texture2D<") {
        Some(HlslTexKind::Tex2d)
    } else if ty.starts_with("Texture3D<") {
        Some(HlslTexKind::Tex3d)
    } else if ty.starts_with("TextureCubeArray<") {
        Some(HlslTexKind::TexCubeArray)
    } else if ty.starts_with("TextureCube<") {
        Some(HlslTexKind::TexCube)
    } else if ty.starts_with("RWTexture2D<") {
        Some(HlslTexKind::Storage2d)
    } else {
        None
    }
}

fn hlsl_elem_from_tex_type_name(ty: &str) -> Option<&'static str> {
    if !(ty.starts_with("Texture") || ty.starts_with("RWTexture")) {
        return None;
    }
    let start = ty.find('<')? + 1;
    let end = ty.rfind('>')?;
    Some(match ty.get(start..end)? {
        "uint4" => "uint4",
        "int4" => "int4",
        "float" => "float",
        _ => "float4",
    })
}

fn fmt_hlsl_tex_op(
    method: &str,
    tex: &str,
    smp: &str,
    rest: &[String],
    kind: Option<HlslTexKind>,
    extra: usize,
) -> Option<String> {
    let (loc, tail_start) = match kind {
        Some(HlslTexKind::Tex2dArray) => {
            if rest.len() < 2 {
                return None;
            }
            (format!("float3({}, (float)({}))", rest[0], rest[1]), 2)
        }
        Some(HlslTexKind::TexCubeArray) => {
            if rest.len() < 2 {
                return None;
            }
            (format!("float4({}, (float)({}))", rest[0], rest[1]), 2)
        }
        _ => (rest.first()?.clone(), 1),
    };
    let tail = rest.get(tail_start..)?;
    if tail.len() < extra {
        return None;
    }
    let allow_offset = !matches!(kind, Some(HlslTexKind::TexCube | HlslTexKind::TexCubeArray));
    let mut out = format!("{tex}.{method}({smp}, {loc}");
    for arg in tail.iter().take(extra + usize::from(allow_offset)) {
        out.push_str(", ");
        out.push_str(arg);
    }
    out.push(')');
    Some(out)
}

impl<'a> HlslWriter<'a> {
    pub(super) fn write_texture_dim_helpers(&mut self) {
        let mask = scan_hlsl_builtins(&self.module.ast, HlslBuiltinMask::TEXTURE_DIM_CALLS);
        let dims = mask.contains(HlslBuiltinMask::TEXTURE_DIMENSIONS);
        let layers = mask.contains(HlslBuiltinMask::TEXTURE_NUM_LAYERS);
        let levels = mask.contains(HlslBuiltinMask::TEXTURE_NUM_LEVELS);
        let samples = mask.contains(HlslBuiltinMask::TEXTURE_NUM_SAMPLES);
        if !(dims || layers || levels || samples) {
            return;
        }
        if dims {
            for e in TEX_ELEMS {
                for k in ["Texture2D", "TextureCube", "RWTexture2D"] {
                    writeln!(self.out, "uint2 _rune_tex_dims_2d({k}<{e}> t) {{ uint w, h; t.GetDimensions(w, h); return uint2(w, h); }}").ok();
                }
                for k in ["Texture2DArray", "TextureCubeArray", "Texture2DMS"] {
                    writeln!(self.out, "uint2 _rune_tex_dims_2d({k}<{e}> t) {{ uint w, h, n; t.GetDimensions(w, h, n); return uint2(w, h); }}").ok();
                }
                for k in ["Texture2D", "TextureCube"] {
                    writeln!(self.out, "uint2 _rune_tex_dims_2d_lod({k}<{e}> t, uint l) {{ uint w, h, n; t.GetDimensions(l, w, h, n); return uint2(w, h); }}").ok();
                }
                for k in ["Texture2DArray", "TextureCubeArray"] {
                    writeln!(self.out, "uint2 _rune_tex_dims_2d_lod({k}<{e}> t, uint l) {{ uint w, h, c, n; t.GetDimensions(l, w, h, c, n); return uint2(w, h); }}").ok();
                }
                writeln!(self.out, "uint3 _rune_tex_dims_3d(Texture3D<{e}> t) {{ uint w, h, d; t.GetDimensions(w, h, d); return uint3(w, h, d); }}").ok();
                writeln!(self.out, "uint3 _rune_tex_dims_3d_lod(Texture3D<{e}> t, uint l) {{ uint w, h, d, n; t.GetDimensions(l, w, h, d, n); return uint3(w, h, d); }}").ok();
            }
        }
        if layers {
            for e in TEX_ELEMS {
                for k in ["Texture2DArray", "TextureCubeArray"] {
                    writeln!(self.out, "uint _rune_tex_num_layers({k}<{e}> t) {{ uint w, h, n; t.GetDimensions(w, h, n); return n; }}").ok();
                }
            }
        }
        if levels {
            for e in TEX_ELEMS {
                for k in ["Texture2D", "TextureCube"] {
                    writeln!(self.out, "uint _rune_tex_num_levels({k}<{e}> t) {{ uint w, h, n; t.GetDimensions(0u, w, h, n); return n; }}").ok();
                }
                for k in ["Texture2DArray", "TextureCubeArray", "Texture3D"] {
                    writeln!(self.out, "uint _rune_tex_num_levels({k}<{e}> t) {{ uint w, h, c, n; t.GetDimensions(0u, w, h, c, n); return n; }}").ok();
                }
            }
        }
        if samples {
            for e in TEX_ELEMS {
                writeln!(self.out, "uint _rune_tex_num_samples(Texture2DMS<{e}> t) {{ uint w, h, n; t.GetDimensions(w, h, n); return n; }}").ok();
            }
        }
        self.out.push('\n');
    }

    pub(super) fn is_hlsl_texture_3d(&self, expr: Option<&Expr>) -> bool {
        matches!(self.hlsl_texture_kind(expr), Some(HlslTexKind::Tex3d))
    }

    fn hlsl_texture_kind(&self, expr: Option<&Expr>) -> Option<HlslTexKind> {
        let Expr::Ident(name) = expr? else { return None };
        if let Some(lt) = self.locals.get(name) {
            return hlsl_tex_kind_from_name(lt);
        }
        let g = self.module.globals().iter().find(|g| g.name == *name)?;
        match &g.ty {
            Type::Texture2d(_) => Some(match self.global_ast_type(name) {
                Some(TypeExpr::Template { name, .. }) if name == "texture_multisampled_2d" => {
                    HlslTexKind::Tex2dMs
                }
                _ => HlslTexKind::Tex2d,
            }),
            Type::Texture2dArray(_) => Some(HlslTexKind::Tex2dArray),
            Type::Texture3d(_) => Some(HlslTexKind::Tex3d),
            Type::TextureCube(_) => Some(match self.global_ast_type(name) {
                Some(TypeExpr::Template { name, .. }) if name == "texture_cube_array" => {
                    HlslTexKind::TexCubeArray
                }
                _ => HlslTexKind::TexCube,
            }),
            Type::TextureDepth2d => Some(match self.global_ast_type(name) {
                Some(TypeExpr::Named(n)) if n == "texture_depth_2d_array" => {
                    HlslTexKind::Tex2dArray
                }
                Some(TypeExpr::Named(n)) if n == "texture_depth_cube_array" => {
                    HlslTexKind::TexCubeArray
                }
                Some(TypeExpr::Named(n)) if n == "texture_depth_cube" => HlslTexKind::TexCube,
                Some(TypeExpr::Named(n)) if n == "texture_depth_multisampled_2d" => {
                    HlslTexKind::Tex2dMs
                }
                _ => HlslTexKind::Tex2d,
            }),
            Type::TextureStorage2d { .. } => Some(HlslTexKind::Storage2d),
            _ => None,
        }
    }

    pub(super) fn hlsl_texture_elem_type(&self, expr: Option<&Expr>) -> Option<&'static str> {
        let Expr::Ident(name) = expr? else { return None };
        if let Some(lt) = self.locals.get(name) {
            return hlsl_elem_from_tex_type_name(lt);
        }
        let g = self.module.globals().iter().find(|g| g.name == *name)?;
        match &g.ty {
            Type::Texture2d(s)
            | Type::Texture3d(s)
            | Type::Texture2dArray(s)
            | Type::TextureCube(s) => Some(match *s {
                Scalar::U32 => "uint4",
                Scalar::I32 => "int4",
                _ => "float4",
            }),
            Type::TextureDepth2d => Some("float"),
            Type::TextureStorage2d { format, .. } => Some(hlsl_storage_tex_elem(format)),
            _ => None,
        }
    }

    pub(super) fn emit_hlsl_texture_call(
        &self,
        callee: &str,
        args: &[Expr],
        a: &[String],
    ) -> Option<String> {
        let sample = |method: &str, extra: usize| {
            if a.len() < 3 {
                return None;
            }
            fmt_hlsl_tex_op(method, &a[0], &a[1], &a[2..], self.hlsl_texture_kind(args.first()), extra)
        };
        match callee {
            "textureDimensions" if a.len() >= 2 => {
                let fn_name = if self.is_hlsl_texture_3d(args.first()) {
                    "_rune_tex_dims_3d_lod"
                } else {
                    "_rune_tex_dims_2d_lod"
                };
                Some(format!("{fn_name}({}, (uint)({}))", a[0], a[1]))
            }
            "textureDimensions" if !a.is_empty() => {
                let fn_name = if self.is_hlsl_texture_3d(args.first()) {
                    "_rune_tex_dims_3d"
                } else {
                    "_rune_tex_dims_2d"
                };
                Some(format!("{fn_name}({})", a[0]))
            }
            "textureNumLayers" if !a.is_empty() => Some(format!("_rune_tex_num_layers({})", a[0])),
            "textureNumLevels" if !a.is_empty() => Some(format!("_rune_tex_num_levels({})", a[0])),
            "textureNumSamples" if !a.is_empty() => Some(format!("_rune_tex_num_samples({})", a[0])),
            "textureSample" => sample("Sample", 0),
            "textureSampleBias" => sample("SampleBias", 1),
            "textureSampleLevel" => sample("SampleLevel", 1),
            "textureSampleGrad" => sample("SampleGrad", 2),
            "textureSampleCompare" => sample("SampleCmp", 1),
            "textureSampleCompareLevel" => sample("SampleCmpLevelZero", 1),
            "textureGatherCompare" => sample("GatherCmpRed", 1),
            "textureGather" => {
                if a.len() >= 4
                    && let Some(kind) = self.hlsl_texture_kind(args.get(1))
                {
                    let method = match self.eval_const_u32_scoped(&args[0]) {
                        Some(0) => "GatherRed",
                        Some(1) => "GatherGreen",
                        Some(2) => "GatherBlue",
                        Some(3) => "GatherAlpha",
                        _ => return None,
                    };
                    fmt_hlsl_tex_op(method, &a[1], &a[2], &a[3..], Some(kind), 0)
                } else if a.len() >= 3
                    && let Some(kind) = self.hlsl_texture_kind(args.first())
                {
                    fmt_hlsl_tex_op("GatherRed", &a[0], &a[1], &a[2..], Some(kind), 0)
                } else {
                    None
                }
            }
            "textureLoad" => match self.hlsl_texture_kind(args.first()) {
                Some(HlslTexKind::Tex2dArray) if a.len() >= 4 => {
                    Some(format!("{}.Load(int4({}, (int)({}), (int)({})))", a[0], a[1], a[2], a[3]))
                }
                Some(HlslTexKind::Tex3d) if a.len() >= 3 => {
                    Some(format!("{}.Load(int4({}, (int)({})))", a[0], a[1], a[2]))
                }
                Some(HlslTexKind::Tex2dMs) if a.len() >= 3 => {
                    Some(format!("{}.Load(int2({}), (int)({}))", a[0], a[1], a[2]))
                }
                _ if a.len() >= 3 => Some(format!("{}.Load(int3({}, (int)({})))", a[0], a[1], a[2])),
                _ if a.len() == 2 => Some(format!("{}[{}]", a[0], a[1])),
                _ => None,
            },
            _ => None,
        }
    }
}
