//! SPIR-V 1.3 texture type helpers and builtin emission (`textureSample*`, `textureLoad`,
//! `textureGather`, `textureStore`, `textureDimensions`), including typed and multisampled 2D
//! images (`MS = 1` with `Sample` operand `0x40`).

#![forbid(unsafe_code)]

use super::{
    OP_IMAGE_FETCH, OP_IMAGE_QUERY_SIZE, OP_IMAGE_QUERY_SIZE_LOD, OP_IMAGE_SAMPLE_EXPLICIT_LOD,
    OP_IMAGE_SAMPLE_IMPLICIT_LOD, OP_IMAGE_WRITE, OP_SAMPLED_IMAGE, SpvBuilder, SpvType, Val,
    push_inst,
};
use super::fn_emit::{FnCtx, LocalSlot};
use crate::wgsl::WgslError;
use crate::wgsl::ast::{Expr, TypeExpr};
use crate::wgsl::check::{Scalar, Type, ValidatedModule};

const OP_IMAGE_GATHER: u16 = 96;
const IMG_OP_LOD: u32 = 0x02;
const IMG_OP_SAMPLE: u32 = 0x40;

pub(crate) fn spv_sampled_scalar(s: Scalar) -> Scalar {
    match s {
        Scalar::I32 | Scalar::U32 => s,
        _ => Scalar::F32,
    }
}

pub(crate) fn is_ast_ms_2d<'a>(module: &'a ValidatedModule, mut ty: &'a TypeExpr) -> bool {
    for _ in 0..=module.ast.aliases.len() {
        match ty {
            TypeExpr::Template { name, .. } => return name == "texture_multisampled_2d",
            TypeExpr::Named(n) => {
                let Some(a) = module.ast.aliases.iter().find(|a| a.name == *n) else {
                    return false;
                };
                ty = &a.ty;
            }
        }
    }
    false
}

fn spv_tex_scalar(ty: &Type) -> Scalar {
    // `spv/mod.rs` only emits typed `Image2dSampled(Scalar, ms)`; storage images stay float.
    match ty {
        Type::Texture2d(s) => spv_sampled_scalar(*s),
        _ => Scalar::F32,
    }
}

impl<'a> SpvBuilder<'a> {
    pub(crate) fn global_is_ms_2d(&self, name: &str) -> bool {
        self.module
            .ast
            .globals
            .iter()
            .find(|g| g.name == name)
            .and_then(|g| g.ty.as_ref())
            .is_some_and(|te| is_ast_ms_2d(self.module, te))
    }

    pub(crate) fn handle_spv_type(&self, ty: &Type, ms: bool) -> Result<SpvType, WgslError> {
        if ms && let Type::Texture2d(s) = *ty {
            return Ok(SpvType::Image2dSampled(spv_sampled_scalar(s), true));
        }
        self.spv_type_for(ty, false)
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    fn is_ms_texture_expr(&self, expr: &Expr) -> bool {
        let Expr::Ident(name) = expr else { return false };
        if let Some(slot) = self.locals.get(name) {
            return matches!(slot, LocalSlot::HandlePtr { ms: true, .. });
        }
        self.b.globals.get(name).is_some_and(|g| g.ms)
    }

    pub(super) fn emit_texture_call(
        &mut self,
        callee: &str,
        args: &[Expr],
    ) -> Result<Option<Val>, WgslError> {
        match callee {
            "textureSample" if args.len() >= 3 => {
                let img = self.emit_expr(&args[0], None)?;
                let smp = self.emit_expr(&args[1], None)?;
                let uv = self.emit_expr(&args[2], Some(&Type::Vec(2, Scalar::F32)))?;
                let si_spv = SpvType::SampledImage2d(spv_tex_scalar(&img.ty));
                let (si_ty, si) = (self.b.intern_type(si_spv)?, self.b.alloc_id());
                push_inst(&mut self.body, OP_SAMPLED_IMAGE, &[si_ty, si, img.id, smp.id]);
                let (out_id_ty, id) =
                    (self.b.intern_type(SpvType::Vec(4, Scalar::F32))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_IMAGE_SAMPLE_IMPLICIT_LOD, &[out_id_ty, id, si, uv.id]);
                Ok(Some(Val { id, ty: Type::Vec(4, Scalar::F32) }))
            }
            "textureSampleLevel" if args.len() >= 4 => {
                let img = self.emit_expr(&args[0], None)?;
                let smp = self.emit_expr(&args[1], None)?;
                let uv = self.emit_expr(&args[2], Some(&Type::Vec(2, Scalar::F32)))?;
                let lod = self.emit_expr(&args[3], Some(&Type::Scalar(Scalar::F32)))?;
                let si_spv = SpvType::SampledImage2d(spv_tex_scalar(&img.ty));
                let (si_ty, si) = (self.b.intern_type(si_spv)?, self.b.alloc_id());
                push_inst(&mut self.body, OP_SAMPLED_IMAGE, &[si_ty, si, img.id, smp.id]);
                let (out_id_ty, id) =
                    (self.b.intern_type(SpvType::Vec(4, Scalar::F32))?, self.b.alloc_id());
                push_inst(
                    &mut self.body,
                    OP_IMAGE_SAMPLE_EXPLICIT_LOD,
                    &[out_id_ty, id, si, uv.id, IMG_OP_LOD, lod.id],
                );
                Ok(Some(Val { id, ty: Type::Vec(4, Scalar::F32) }))
            }
            "textureLoad" if args.len() >= 3 => {
                let img = self.emit_expr(&args[0], None)?;
                let coord = self.emit_expr(&args[1], Some(&Type::Vec(2, Scalar::I32)))?;
                let idx = self.emit_expr(&args[2], Some(&Type::Scalar(Scalar::I32)))?;
                let op_mask =
                    if self.is_ms_texture_expr(&args[0]) { IMG_OP_SAMPLE } else { IMG_OP_LOD };
                let scalar = spv_tex_scalar(&img.ty);
                let (out_id_ty, id) =
                    (self.b.intern_type(SpvType::Vec(4, scalar))?, self.b.alloc_id());
                push_inst(
                    &mut self.body,
                    OP_IMAGE_FETCH,
                    &[out_id_ty, id, img.id, coord.id, op_mask, idx.id],
                );
                Ok(Some(Val { id, ty: Type::Vec(4, scalar) }))
            }
            "textureGather" if args.len() == 4 => {
                let comp = self.emit_expr(&args[0], Some(&Type::Scalar(Scalar::I32)))?;
                let img = self.emit_expr(&args[1], None)?;
                let Type::Texture2d(s) = img.ty else {
                    return Err(WgslError::msg("SPIR-V: textureGather only supports texture_2d"));
                };
                if self.is_ms_texture_expr(&args[1]) {
                    return Err(WgslError::msg(
                        "SPIR-V: textureGather does not support multisampled textures",
                    ));
                }
                let smp = self.emit_expr(&args[2], None)?;
                let uv = self.emit_expr(&args[3], Some(&Type::Vec(2, Scalar::F32)))?;
                let scalar = spv_sampled_scalar(s);
                let (si_ty, si) =
                    (self.b.intern_type(SpvType::SampledImage2d(scalar))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_SAMPLED_IMAGE, &[si_ty, si, img.id, smp.id]);
                let (out_id_ty, id) =
                    (self.b.intern_type(SpvType::Vec(4, scalar))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_IMAGE_GATHER, &[out_id_ty, id, si, uv.id, comp.id]);
                Ok(Some(Val { id, ty: Type::Vec(4, scalar) }))
            }
            "textureStore" if args.len() >= 3 => {
                let img = self.emit_expr(&args[0], None)?;
                let coord = self.emit_expr(&args[1], Some(&Type::Vec(2, Scalar::I32)))?;
                let val = self.emit_expr(&args[2], Some(&Type::Vec(4, Scalar::F32)))?;
                push_inst(&mut self.body, OP_IMAGE_WRITE, &[img.id, coord.id, val.id]);
                Ok(Some(Val { id: 0, ty: Type::Void }))
            }
            "textureDimensions" if !args.is_empty() => {
                self.b.need_image_query = true;
                let img = self.emit_expr(&args[0], None)?;
                let out_ty = Type::Vec(2, Scalar::U32);
                let out_id_ty = self.b.intern_type(SpvType::Vec(2, Scalar::U32))?;
                let id = self.b.alloc_id();
                if matches!(img.ty, Type::TextureStorage2d { .. })
                    || self.is_ms_texture_expr(&args[0])
                {
                    push_inst(&mut self.body, OP_IMAGE_QUERY_SIZE, &[out_id_ty, id, img.id]);
                } else {
                    let lod_id = if let Some(level_expr) = args.get(1) {
                        let lv = self.emit_expr(level_expr, Some(&Type::Scalar(Scalar::I32)))?;
                        self.coerce(lv, &Type::Scalar(Scalar::I32))?.id
                    } else {
                        self.b.intern_const_i32(0)?
                    };
                    push_inst(
                        &mut self.body,
                        OP_IMAGE_QUERY_SIZE_LOD,
                        &[out_id_ty, id, img.id, lod_id],
                    );
                }
                Ok(Some(Val { id, ty: out_ty }))
            }
            _ => Ok(None),
        }
    }
}
