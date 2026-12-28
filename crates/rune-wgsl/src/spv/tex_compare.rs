//! SPIR-V 1.3 storage texture format lookup and extended texture sampling/query builtins
//! (`textureGather`, `textureSampleCompare`, `textureSampleCompareLevel`, `textureGatherCompare`,
//! `textureSampleBias`, `textureSampleGrad`, `textureNumLevels`).

#![forbid(unsafe_code)]

use super::{
    ConstEvalErr, IMG_OP_CONST_OFFSET, IMG_OP_LOD, OP_IMAGE_GATHER, spv_sampled_scalar,
};
use crate::ast::Expr;
use crate::check::{Scalar, Type};
use crate::spv::fn_emit::{FnCtx, LocalSlot};
use crate::spv::{
    OP_IMAGE_SAMPLE_EXPLICIT_LOD, OP_IMAGE_SAMPLE_IMPLICIT_LOD, SpvType, Val, push_inst,
};
use crate::{WgslError, WgslStage};

// SPIR-V 1.3 image opcodes and ImageOperands mask bits (verified against unified SPIR-V grammar).
pub(in crate::spv) const OP_IMAGE_SAMPLE_DREF_IMPLICIT_LOD: u16 = 89;
pub(in crate::spv) const OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD: u16 = 90;
pub(in crate::spv) const OP_IMAGE_DREF_GATHER: u16 = 97;
pub(in crate::spv) const OP_IMAGE_QUERY_LEVELS: u16 = 106;
pub(in crate::spv) const IMG_OP_BIAS: u32 = 0x01;
pub(in crate::spv) const IMG_OP_GRAD: u32 = 0x04;

/// Maps a WGSL storage texture texel format to `(sampled_scalar, spv_image_format, is_extended)`.
///
/// Covers all 13 core SPIR-V `Shader` formats, all extended `StorageImageExtendedFormats`
/// formats (`OpCapability 49`), and `bgra8unorm` (`Unknown = 0`, requiring formatless
/// read/write capabilities based on access mode).
pub(crate) fn storage_format_info(format: &str) -> Result<(Scalar, u32, bool), WgslError> {
    let info = match format {
        // 13 core Shader formats
        "rgba32float" => (Scalar::F32, 1, false),
        "rgba16float" => (Scalar::F32, 2, false),
        "r32float" => (Scalar::F32, 3, false),
        "rgba8unorm" => (Scalar::F32, 4, false),
        "rgba8snorm" => (Scalar::F32, 5, false),
        "rgba32sint" => (Scalar::I32, 21, false),
        "rgba16sint" => (Scalar::I32, 22, false),
        "rgba8sint" => (Scalar::I32, 23, false),
        "r32sint" => (Scalar::I32, 24, false),
        "rgba32uint" => (Scalar::U32, 30, false),
        "rgba16uint" => (Scalar::U32, 31, false),
        "rgba8uint" => (Scalar::U32, 32, false),
        "r32uint" => (Scalar::U32, 33, false),
        // Extended formats requiring StorageImageExtendedFormats (49)
        "rg32float" => (Scalar::F32, 6, true),
        "rg16float" => (Scalar::F32, 7, true),
        "rg11b10ufloat" => (Scalar::F32, 8, true),
        "r16float" => (Scalar::F32, 9, true),
        "rgba16unorm" => (Scalar::F32, 10, true),
        "rgb10a2unorm" => (Scalar::F32, 11, true),
        "rg16unorm" => (Scalar::F32, 12, true),
        "rg8unorm" => (Scalar::F32, 13, true),
        "r16unorm" => (Scalar::F32, 14, true),
        "r8unorm" => (Scalar::F32, 15, true),
        "rgba16snorm" => (Scalar::F32, 16, true),
        "rg16snorm" => (Scalar::F32, 17, true),
        "rg8snorm" => (Scalar::F32, 18, true),
        "r16snorm" => (Scalar::F32, 19, true),
        "r8snorm" => (Scalar::F32, 20, true),
        "rg32sint" => (Scalar::I32, 25, true),
        "rg16sint" => (Scalar::I32, 26, true),
        "rg8sint" => (Scalar::I32, 27, true),
        "r16sint" => (Scalar::I32, 28, true),
        "r8sint" => (Scalar::I32, 29, true),
        "rgb10a2uint" => (Scalar::U32, 34, true),
        "rg32uint" => (Scalar::U32, 35, true),
        "rg16uint" => (Scalar::U32, 36, true),
        "rg8uint" => (Scalar::U32, 37, true),
        "r16uint" => (Scalar::U32, 38, true),
        "r8uint" => (Scalar::U32, 39, true),
        // No dedicated SPIR-V ImageFormat enum for bgra8unorm; emit Unknown (0).
        "bgra8unorm" => (Scalar::F32, 0, false),
        other => {
            return Err(WgslError::msg(format!(
                "SPIR-V: unsupported storage texture format '{other}'"
            )));
        }
    };
    Ok(info)
}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn emit_texture_ext_call(
        &mut self,
        callee: &str,
        args: &[Expr],
    ) -> Result<Option<Val>, WgslError> {
        match callee {
            "textureSampleCompare" => {
                self.require_stage(callee, WgslStage::Fragment)?;
                self.emit_depth_compare_call(callee, args, OP_IMAGE_SAMPLE_DREF_IMPLICIT_LOD, false, false)
            }
            "textureSampleCompareLevel" => {
                self.emit_depth_compare_call(callee, args, OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD, true, false)
            }
            "textureGather" => self.emit_texture_gather(args),
            "textureGatherCompare" => {
                self.emit_depth_compare_call(callee, args, OP_IMAGE_DREF_GATHER, false, true)
            }
            "textureSampleBias" => self.emit_sample_bias(args),
            "textureSampleGrad" => self.emit_sample_grad(args),
            "textureNumLevels" => self.emit_num_levels(args),
            _ => Ok(None),
        }
    }

    fn emit_texture_gather(&mut self, args: &[Expr]) -> Result<Option<Val>, WgslError> {
        if !(3..=6).contains(&args.len()) {
            return Err(WgslError::msg(format!(
                "SPIR-V: textureGather() expects 3 to 6 arguments, got {}",
                args.len()
            )));
        }
        let is_depth = matches!(
            self.handle_slot_for(&args[0]),
            Some(LocalSlot::HandlePtr { ty: Type::TextureDepth2d, .. })
        );
        let (comp_id, img_idx) = if is_depth {
            (self.b.intern_const_i32(0)?, 0)
        } else {
            if args.len() < 4 {
                return Err(WgslError::msg(
                    "SPIR-V: textureGather requires a component argument for non-depth textures",
                ));
            }
            let comp_val = match self.resolve_const_i32(&args[0], false, 0) {
                Ok(v) => v,
                Err(ConstEvalErr::Depth) => {
                    return Err(WgslError::msg(
                        "SPIR-V: textureGather component exceeded maximum resolution depth",
                    ));
                }
                Err(ConstEvalErr::Override) => {
                    return Err(WgslError::msg(
                        "SPIR-V: textureGather component must be a constant integer in 0..=3, not an override",
                    ));
                }
                Err(ConstEvalErr::NonConst) => {
                    return Err(WgslError::msg(
                        "SPIR-V: textureGather component must be a constant integer in 0..=3",
                    ));
                }
            };
            if !(0..=3).contains(&comp_val) {
                return Err(WgslError::msg(format!(
                    "SPIR-V: textureGather component {comp_val} out of range 0..=3"
                )));
            }
            (self.b.intern_const_i32(comp_val)?, 1)
        };
        let tex_args = &args[img_idx..];
        let img = self.emit_expr(&tex_args[0], None)?;
        let (s, is_array) = match img.ty {
            Type::TextureDepth2d if is_depth => {
                (Scalar::F32, self.is_arrayed_depth_expr(&tex_args[0]))
            }
            Type::TextureDepth2d => {
                return Err(WgslError::msg(
                    "SPIR-V: textureGather on depth textures does not take a component argument",
                ));
            }
            Type::Texture2d(s) => (s, false),
            Type::Texture2dArray(s) => (s, true),
            _ => {
                return Err(WgslError::msg(
                    "SPIR-V: textureGather only supports texture_2d, texture_2d_array, texture_depth_2d, and texture_depth_2d_array",
                ));
            }
        };
        if !is_array && self.is_ms_texture_expr(&tex_args[0]) {
            return Err(WgslError::msg(
                "SPIR-V: textureGather does not support multisampled textures",
            ));
        }
        let (min_tex, max_tex) = if is_array { (4, 5) } else { (3, 4) };
        if tex_args.len() < min_tex {
            return Err(WgslError::msg(if is_depth {
                "SPIR-V: textureGather on texture_depth_2d_array requires array index"
            } else {
                "SPIR-V: textureGather on texture_2d_array requires array index"
            }));
        }
        if tex_args.len() > max_tex {
            let kind = match (is_depth, is_array) {
                (true, true) => "texture_depth_2d_array",
                (true, false) => "texture_depth_2d",
                (false, true) => "texture_2d_array",
                (false, false) => "texture_2d",
            };
            return Err(WgslError::msg(format!(
                "SPIR-V: textureGather on {kind} takes {} or {} arguments",
                min_tex + img_idx,
                max_tex + img_idx,
            )));
        }
        let smp = self.emit_expr(&tex_args[1], None)?;
        if !matches!(smp.ty, Type::Sampler) {
            return Err(WgslError::msg(format!(
                "SPIR-V: textureGather requires a sampler, got {:?}",
                smp.ty
            )));
        }
        let (coord_id, next) = self.emit_sample_coord(tex_args, is_array, false)?;
        let off_id = tex_args.get(next).map(|e| self.emit_const_offset(e, false)).transpose()?;
        let si = self.emit_sampled_image(&tex_args[0], &img, &smp)?;
        let scalar = spv_sampled_scalar(s);
        let (out_id_ty, id) =
            (self.b.intern_type(SpvType::Vec(4, scalar))?, self.b.alloc_id());
        if let Some(off) = off_id {
            push_inst(
                &mut self.body,
                OP_IMAGE_GATHER,
                &[out_id_ty, id, si, coord_id, comp_id, IMG_OP_CONST_OFFSET, off],
            );
        } else {
            push_inst(&mut self.body, OP_IMAGE_GATHER, &[out_id_ty, id, si, coord_id, comp_id]);
        }
        Ok(Some(Val { id, ty: Type::Vec(4, scalar) }))
    }

    fn emit_depth_compare_call(
        &mut self,
        callee: &str,
        args: &[Expr],
        op: u16,
        explicit_lod0: bool,
        vec4_out: bool,
    ) -> Result<Option<Val>, WgslError> {
        if args.len() < 4 {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() expects at least 4 arguments, got {}",
                args.len()
            )));
        }
        let img = self.emit_expr(&args[0], None)?;
        if !matches!(img.ty, Type::TextureDepth2d) {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() requires texture_depth_2d or texture_depth_2d_array, got {:?}",
                img.ty
            )));
        }
        if self.is_ms_texture_expr(&args[0]) {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() does not support multisampled textures"
            )));
        }
        let is_array = self.is_arrayed_depth_expr(&args[0]);
        let (min_args, max_args) = if is_array { (5, 6) } else { (4, 5) };
        if args.len() < min_args || args.len() > max_args {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() expects {min_args} or {max_args} arguments, got {}",
                args.len()
            )));
        }
        let smp = self.emit_expr(&args[1], None)?;
        if !matches!(smp.ty, Type::SamplerComparison) {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() requires a sampler_comparison, got {:?}",
                smp.ty
            )));
        }
        let (coord_id, next) = self.emit_sample_coord(args, is_array, false)?;
        let f32_ty = Type::Scalar(Scalar::F32);
        let dref = self.emit_expr(&args[next], Some(&f32_ty))?;
        if !matches!(dref.ty, Type::Scalar(s) if s != Scalar::Bool) {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() depth_ref must be scalar numeric, got {:?}",
                dref.ty
            )));
        }
        let dref = self.coerce(dref, &f32_ty)?;
        let off_id = args.get(next + 1).map(|e| self.emit_const_offset(e, false)).transpose()?;
        let si = self.emit_sampled_image(&args[0], &img, &smp)?;
        let (out_spv, out_ty) = if vec4_out {
            (SpvType::Vec(4, Scalar::F32), Type::Vec(4, Scalar::F32))
        } else {
            (SpvType::F32, f32_ty)
        };
        let (out_tid, id) = (self.b.intern_type(out_spv)?, self.b.alloc_id());
        match (explicit_lod0, off_id) {
            (true, Some(off)) => {
                let lod0 = self.b.intern_const_f32(0.0)?;
                push_inst(
                    &mut self.body,
                    op,
                    &[out_tid, id, si, coord_id, dref.id, IMG_OP_LOD | IMG_OP_CONST_OFFSET, lod0, off],
                );
            }
            (true, None) => {
                let lod0 = self.b.intern_const_f32(0.0)?;
                push_inst(&mut self.body, op, &[out_tid, id, si, coord_id, dref.id, IMG_OP_LOD, lod0]);
            }
            (false, Some(off)) => {
                push_inst(
                    &mut self.body,
                    op,
                    &[out_tid, id, si, coord_id, dref.id, IMG_OP_CONST_OFFSET, off],
                );
            }
            (false, None) => {
                push_inst(&mut self.body, op, &[out_tid, id, si, coord_id, dref.id]);
            }
        }
        Ok(Some(Val { id, ty: out_ty }))
    }

    fn emit_float_sampled_tex(
        &mut self,
        callee: &str,
        args: &[Expr],
        min_2d: usize,
    ) -> Result<(Val, Val, bool, bool), WgslError> {
        if args.len() < min_2d {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() expects at least {min_2d} arguments, got {}",
                args.len()
            )));
        }
        let img = self.emit_expr(&args[0], None)?;
        let (is_array, is_3d) = match img.ty {
            Type::Texture2d(Scalar::F32 | Scalar::F16) => (false, false),
            Type::Texture2dArray(Scalar::F32 | Scalar::F16) => (true, false),
            Type::Texture3d(Scalar::F32 | Scalar::F16) => (false, true),
            _ => {
                return Err(WgslError::msg(format!(
                    "SPIR-V: {callee}() requires texture_2d<f32>, texture_2d_array<f32>, or texture_3d<f32>, got {:?}",
                    img.ty
                )));
            }
        };
        if !is_array && !is_3d && self.is_ms_texture_expr(&args[0]) {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() does not support multisampled textures"
            )));
        }
        let min_args = min_2d + usize::from(is_array);
        let max_args = min_args + 1;
        if args.len() < min_args || args.len() > max_args {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() expects {min_args} or {max_args} arguments, got {}",
                args.len()
            )));
        }
        let smp = self.emit_expr(&args[1], None)?;
        if !matches!(smp.ty, Type::Sampler) {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() requires a sampler, got {:?}",
                smp.ty
            )));
        }
        Ok((img, smp, is_array, is_3d))
    }

    fn emit_sample_bias(&mut self, args: &[Expr]) -> Result<Option<Val>, WgslError> {
        self.require_stage("textureSampleBias", WgslStage::Fragment)?;
        let (img, smp, is_array, is_3d) =
            self.emit_float_sampled_tex("textureSampleBias", args, 4)?;
        let (coord_id, next) = self.emit_sample_coord(args, is_array, is_3d)?;
        let f32_ty = Type::Scalar(Scalar::F32);
        let bias = self.emit_expr(&args[next], Some(&f32_ty))?;
        if !matches!(bias.ty, Type::Scalar(s) if s != Scalar::Bool) {
            return Err(WgslError::msg(format!(
                "SPIR-V: textureSampleBias() bias must be scalar numeric, got {:?}",
                bias.ty
            )));
        }
        let bias = self.coerce(bias, &f32_ty)?;
        let off_id = args.get(next + 1).map(|e| self.emit_const_offset(e, is_3d)).transpose()?;
        let si = self.emit_sampled_image(&args[0], &img, &smp)?;
        let (out_tid, id) = (self.b.intern_type(SpvType::Vec(4, Scalar::F32))?, self.b.alloc_id());
        if let Some(off) = off_id {
            push_inst(
                &mut self.body,
                OP_IMAGE_SAMPLE_IMPLICIT_LOD,
                &[out_tid, id, si, coord_id, IMG_OP_BIAS | IMG_OP_CONST_OFFSET, bias.id, off],
            );
        } else {
            push_inst(
                &mut self.body,
                OP_IMAGE_SAMPLE_IMPLICIT_LOD,
                &[out_tid, id, si, coord_id, IMG_OP_BIAS, bias.id],
            );
        }
        Ok(Some(Val { id, ty: Type::Vec(4, Scalar::F32) }))
    }

    fn emit_sample_grad(&mut self, args: &[Expr]) -> Result<Option<Val>, WgslError> {
        let (img, smp, is_array, is_3d) =
            self.emit_float_sampled_tex("textureSampleGrad", args, 5)?;
        let (coord_id, next) = self.emit_sample_coord(args, is_array, is_3d)?;
        let grad_dim = if is_3d { 3 } else { 2 };
        let grad_ty = Type::Vec(grad_dim, Scalar::F32);
        let ddx = self.emit_expr(&args[next], Some(&grad_ty))?;
        let ddy = self.emit_expr(&args[next + 1], Some(&grad_ty))?;
        if !matches!(ddx.ty, Type::Vec(n, s) if n == grad_dim && s != Scalar::Bool)
            || !matches!(ddy.ty, Type::Vec(n, s) if n == grad_dim && s != Scalar::Bool)
        {
            return Err(WgslError::msg(format!(
                "SPIR-V: textureSampleGrad() gradients must be vec{grad_dim} numeric, got {:?} and {:?}",
                ddx.ty, ddy.ty
            )));
        }
        let (ddx, ddy) = (self.coerce(ddx, &grad_ty)?, self.coerce(ddy, &grad_ty)?);
        let off_id = args.get(next + 2).map(|e| self.emit_const_offset(e, is_3d)).transpose()?;
        let si = self.emit_sampled_image(&args[0], &img, &smp)?;
        let (out_tid, id) = (self.b.intern_type(SpvType::Vec(4, Scalar::F32))?, self.b.alloc_id());
        if let Some(off) = off_id {
            push_inst(
                &mut self.body,
                OP_IMAGE_SAMPLE_EXPLICIT_LOD,
                &[out_tid, id, si, coord_id, IMG_OP_GRAD | IMG_OP_CONST_OFFSET, ddx.id, ddy.id, off],
            );
        } else {
            push_inst(
                &mut self.body,
                OP_IMAGE_SAMPLE_EXPLICIT_LOD,
                &[out_tid, id, si, coord_id, IMG_OP_GRAD, ddx.id, ddy.id],
            );
        }
        Ok(Some(Val { id, ty: Type::Vec(4, Scalar::F32) }))
    }

    fn emit_num_levels(&mut self, args: &[Expr]) -> Result<Option<Val>, WgslError> {
        if args.len() != 1 {
            return Err(WgslError::msg(format!(
                "SPIR-V: textureNumLevels() expects 1 argument, got {}",
                args.len()
            )));
        }
        let img = self.emit_expr(&args[0], None)?;
        if self.is_ms_texture_expr(&args[0]) {
            return Err(WgslError::msg(
                "SPIR-V: textureNumLevels() does not support multisampled textures",
            ));
        }
        if matches!(img.ty, Type::TextureStorage2d { .. }) {
            return Err(WgslError::msg(
                "SPIR-V: textureNumLevels() does not support storage textures",
            ));
        }
        if !matches!(
            img.ty,
            Type::Texture2d(_) | Type::Texture2dArray(_) | Type::Texture3d(_) | Type::TextureDepth2d
        ) {
            return Err(WgslError::msg(format!(
                "SPIR-V: textureNumLevels() requires a sampled 2D, 2D-array, 3D, or depth texture, got {:?}",
                img.ty
            )));
        }
        self.b.need_image_query = true;
        let u32_ty = self.b.intern_type(SpvType::U32)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_IMAGE_QUERY_LEVELS, &[u32_ty, id, img.id]);
        Ok(Some(Val { id, ty: Type::Scalar(Scalar::U32) }))
    }
}
