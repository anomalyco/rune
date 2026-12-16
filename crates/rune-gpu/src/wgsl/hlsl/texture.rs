//! HLSL SM 5.1 texture classification, element-type lookup, and builtin call lowering.

#![forbid(unsafe_code)]

use super::HlslWriter;
use crate::wgsl::ast::{Expr, TypeExpr};
use crate::wgsl::check::{Scalar, Type};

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
                    let method = match self.module.eval_const_u32(&args[0]) {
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
