//! Return-type resolution for WGSL texture sampling, gathering, and loading builtins.

#![forbid(unsafe_code)]

use crate::wgsl::check::{Scalar, Type};

fn sampled_scalar(ty: &Type) -> Option<Scalar> {
    match ty {
        Type::Texture2d(s)
        | Type::Texture3d(s)
        | Type::Texture2dArray(s)
        | Type::TextureCube(s) => Some(*s),
        _ => None,
    }
}

fn storage_format_scalar(format: &str) -> Scalar {
    if format.ends_with("uint") {
        Scalar::U32
    } else if format.ends_with("sint") {
        Scalar::I32
    } else {
        Scalar::F32
    }
}

pub(super) fn resolve_texture_builtin_return(callee: &str, arg_tys: &[Type]) -> Option<Type> {
    let ty = match callee {
        "textureSampleCompare" | "textureSampleCompareLevel" => Type::Scalar(Scalar::F32),
        "textureGatherCompare" | "textureSampleBaseClampToEdge" => Type::Vec(4, Scalar::F32),
        "textureSample" | "textureSampleBias" | "textureSampleLevel" | "textureSampleGrad" => {
            match arg_tys.first() {
                Some(Type::TextureDepth2d) => Type::Scalar(Scalar::F32),
                Some(t) => Type::Vec(4, sampled_scalar(t).unwrap_or(Scalar::F32)),
                None => Type::Vec(4, Scalar::F32),
            }
        }
        "textureLoad" => match arg_tys.first() {
            Some(Type::TextureDepth2d) => Type::Scalar(Scalar::F32),
            Some(Type::TextureStorage2d { format, .. }) => {
                Type::Vec(4, storage_format_scalar(format))
            }
            Some(t) => Type::Vec(4, sampled_scalar(t).unwrap_or(Scalar::F32)),
            None => Type::Vec(4, Scalar::F32),
        },
        "textureGather" => {
            let scalar = match arg_tys.get(1) {
                Some(Type::Texture2d(s) | Type::Texture2dArray(s) | Type::TextureCube(s)) => *s,
                _ => Scalar::F32,
            };
            Type::Vec(4, scalar)
        }
        _ => return None,
    };
    Some(ty)
}
