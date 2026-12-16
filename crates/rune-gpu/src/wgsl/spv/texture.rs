//! SPIR-V 1.3 texture type helpers and builtin emission (`textureSample*`, `textureLoad`,
//! `textureGather`, `textureStore`, `textureDimensions`, `textureNumLayers`), including typed
//! 2D, 2D-array (`Arrayed = 1`), and multisampled 2D images (`MS = 1` with `Sample` operand
//! `0x40`).

#![forbid(unsafe_code)]

use super::calls::parse_vec_ctor;
use super::fn_emit::{FnCtx, LocalSlot};
use super::matrix::eval_switch_selector;
use super::{
    OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_IMAGE_FETCH, OP_IMAGE_QUERY_SIZE,
    OP_IMAGE_QUERY_SIZE_LOD, OP_IMAGE_SAMPLE_EXPLICIT_LOD, OP_IMAGE_SAMPLE_IMPLICIT_LOD,
    OP_IMAGE_WRITE, OP_SAMPLED_IMAGE, OP_TYPE_IMAGE, OP_TYPE_SAMPLED_IMAGE, OP_VECTOR_SHUFFLE,
    SpvBuilder, SpvType, Val, push_inst,
};
use crate::wgsl::WgslError;
use crate::wgsl::ast::{Expr, TypeExpr};
use crate::wgsl::check::{Scalar, Type, ValidatedModule};

const OP_CONSTANT_COMPOSITE: u16 = 44;
const OP_IMAGE_GATHER: u16 = 96;
const IMG_OP_LOD: u32 = 0x02;
const IMG_OP_CONST_OFFSET: u32 = 0x08;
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
    // `spv/mod.rs` emits typed 2D/2D-array sampled images; storage images stay float.
    match ty {
        Type::Texture2d(s) | Type::Texture2dArray(s) => spv_sampled_scalar(*s),
        _ => Scalar::F32,
    }
}

fn sampled_image_spv_type(ty: &Type) -> SpvType {
    let scalar = spv_tex_scalar(ty);
    if matches!(ty, Type::Texture2dArray(_)) {
        SpvType::SampledImage2dArray(scalar)
    } else {
        SpvType::SampledImage2d(scalar)
    }
}

fn eval_const_vec2_i32(module: &ValidatedModule, expr: &Expr, depth: usize) -> Option<[i32; 2]> {
    if depth > module.ast.consts.len() {
        return None;
    }
    match expr {
        Expr::Ident(name) => {
            let decl = module.ast.consts.iter().find(|c| c.name == *name)?;
            eval_const_vec2_i32(module, &decl.init, depth + 1)
        }
        Expr::Call { callee, template_args, args } => {
            let (2, scalar_opt) = parse_vec_ctor(callee, template_args, module)? else {
                return None;
            };
            if !matches!(scalar_opt, None | Some(Scalar::I32)) {
                return None;
            }
            let eval_i = |e: &Expr| eval_switch_selector(module, e, true).ok().map(|v| v as i32);
            match args.as_slice() {
                [] => Some([0, 0]),
                [a] => {
                    let v = eval_i(a)?;
                    Some([v, v])
                }
                [a, b] => Some([eval_i(a)?, eval_i(b)?]),
                _ => None,
            }
        }
        _ => None,
    }
}

impl<'a> SpvBuilder<'a> {
    pub(super) fn intern_image_2d(
        &mut self,
        s: Scalar,
        arrayed: bool,
        ms: bool,
    ) -> Result<u32, WgslError> {
        let st = match s {
            Scalar::I32 => SpvType::I32,
            Scalar::U32 => SpvType::U32,
            _ => SpvType::F32,
        };
        let elem = self.intern_type(st)?;
        let id = self.alloc_id();
        // Dim=2D(1), Depth=0, Arrayed=0|1, MS=0|1, Sampled=1, Format=Unknown(0)
        push_inst(
            &mut self.types_consts,
            OP_TYPE_IMAGE,
            &[id, elem, 1, 0, u32::from(arrayed), u32::from(ms), 1, 0],
        );
        Ok(id)
    }

    pub(super) fn intern_sampled_image(&mut self, img_ty: SpvType) -> Result<u32, WgslError> {
        let img = self.intern_type(img_ty)?;
        let id = self.alloc_id();
        push_inst(&mut self.types_consts, OP_TYPE_SAMPLED_IMAGE, &[id, img]);
        Ok(id)
    }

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

    fn emit_sampled_image(&mut self, img: &Val, smp: &Val) -> Result<u32, WgslError> {
        let si_ty = self.b.intern_type(sampled_image_spv_type(&img.ty))?;
        let si = self.b.alloc_id();
        push_inst(&mut self.body, OP_SAMPLED_IMAGE, &[si_ty, si, img.id, smp.id]);
        Ok(si)
    }

    fn emit_array_coord(&mut self, xy: Val, layer: Val, scalar: Scalar) -> Result<Val, WgslError> {
        let xy = self.coerce(xy, &Type::Vec(2, scalar))?;
        let z = self.convert_value(layer, &Type::Scalar(scalar))?;
        let ty = Type::Vec(3, scalar);
        let tid = self.b.intern_type(SpvType::Vec(3, scalar))?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &[tid, id, xy.id, z.id]);
        Ok(Val { id, ty })
    }

    fn emit_sample_coord(&mut self, args: &[Expr], is_array: bool) -> Result<(u32, usize), WgslError> {
        let uv = self.emit_expr(&args[2], Some(&Type::Vec(2, Scalar::F32)))?;
        if is_array {
            let layer = self.emit_expr(&args[3], Some(&Type::Scalar(Scalar::I32)))?;
            Ok((self.emit_array_coord(uv, layer, Scalar::F32)?.id, 4))
        } else {
            Ok((self.coerce(uv, &Type::Vec(2, Scalar::F32))?.id, 3))
        }
    }

    fn emit_const_offset_2d(&mut self, expr: &Expr) -> Result<u32, WgslError> {
        let [x, y] = eval_const_vec2_i32(self.b.module, expr, 0)
            .ok_or_else(|| WgslError::msg("SPIR-V: texture offset must be a constant vec2<i32>"))?;
        let vec_ty = self.b.intern_type(SpvType::Vec(2, Scalar::I32))?;
        let cx = self.b.intern_const_i32(x)?;
        let cy = self.b.intern_const_i32(y)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.b.types_consts, OP_CONSTANT_COMPOSITE, &[vec_ty, id, cx, cy]);
        Ok(id)
    }

    fn emit_query_size_lod_2d_array(&mut self, img_id: u32, lod_id: u32) -> Result<u32, WgslError> {
        let vec3_ty = self.b.intern_type(SpvType::Vec(3, Scalar::U32))?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_IMAGE_QUERY_SIZE_LOD, &[vec3_ty, id, img_id, lod_id]);
        Ok(id)
    }

    pub(super) fn emit_texture_call(
        &mut self,
        callee: &str,
        args: &[Expr],
    ) -> Result<Option<Val>, WgslError> {
        match callee {
            "textureSample" if args.len() >= 3 => {
                let img = self.emit_expr(&args[0], None)?;
                let is_array = matches!(img.ty, Type::Texture2dArray(_));
                if is_array && args.len() < 4 {
                    return Err(WgslError::msg(
                        "SPIR-V: textureSample on texture_2d_array requires array index",
                    ));
                }
                let smp = self.emit_expr(&args[1], None)?;
                let (coord_id, next) = self.emit_sample_coord(args, is_array)?;
                let off_id = args.get(next).map(|e| self.emit_const_offset_2d(e)).transpose()?;
                let si = self.emit_sampled_image(&img, &smp)?;
                let (out_id_ty, id) =
                    (self.b.intern_type(SpvType::Vec(4, Scalar::F32))?, self.b.alloc_id());
                if let Some(off) = off_id {
                    push_inst(
                        &mut self.body,
                        OP_IMAGE_SAMPLE_IMPLICIT_LOD,
                        &[out_id_ty, id, si, coord_id, IMG_OP_CONST_OFFSET, off],
                    );
                } else {
                    push_inst(
                        &mut self.body,
                        OP_IMAGE_SAMPLE_IMPLICIT_LOD,
                        &[out_id_ty, id, si, coord_id],
                    );
                }
                Ok(Some(Val { id, ty: Type::Vec(4, Scalar::F32) }))
            }
            "textureSampleLevel" if args.len() >= 4 => {
                let img = self.emit_expr(&args[0], None)?;
                let is_array = matches!(img.ty, Type::Texture2dArray(_));
                if is_array && args.len() < 5 {
                    return Err(WgslError::msg(
                        "SPIR-V: textureSampleLevel on texture_2d_array requires array index and level",
                    ));
                }
                let smp = self.emit_expr(&args[1], None)?;
                let (coord_id, next) = self.emit_sample_coord(args, is_array)?;
                let lod = self.emit_expr(&args[next], Some(&Type::Scalar(Scalar::F32)))?;
                let lod = self.coerce(lod, &Type::Scalar(Scalar::F32))?;
                let off_id = args.get(next + 1).map(|e| self.emit_const_offset_2d(e)).transpose()?;
                let si = self.emit_sampled_image(&img, &smp)?;
                let (out_id_ty, id) =
                    (self.b.intern_type(SpvType::Vec(4, Scalar::F32))?, self.b.alloc_id());
                if let Some(off) = off_id {
                    push_inst(
                        &mut self.body,
                        OP_IMAGE_SAMPLE_EXPLICIT_LOD,
                        &[out_id_ty, id, si, coord_id, IMG_OP_LOD | IMG_OP_CONST_OFFSET, lod.id, off],
                    );
                } else {
                    push_inst(
                        &mut self.body,
                        OP_IMAGE_SAMPLE_EXPLICIT_LOD,
                        &[out_id_ty, id, si, coord_id, IMG_OP_LOD, lod.id],
                    );
                }
                Ok(Some(Val { id, ty: Type::Vec(4, Scalar::F32) }))
            }
            "textureLoad" if args.len() >= 3 => {
                let img = self.emit_expr(&args[0], None)?;
                let is_array = matches!(img.ty, Type::Texture2dArray(_));
                if is_array && args.len() < 4 {
                    return Err(WgslError::msg(
                        "SPIR-V: textureLoad on texture_2d_array requires array index and level",
                    ));
                }
                let coord = self.emit_expr(&args[1], Some(&Type::Vec(2, Scalar::I32)))?;
                let (coord_id, idx_expr, op_mask) = if is_array {
                    let layer = self.emit_expr(&args[2], Some(&Type::Scalar(Scalar::I32)))?;
                    (self.emit_array_coord(coord, layer, Scalar::I32)?.id, &args[3], IMG_OP_LOD)
                } else {
                    let mask =
                        if self.is_ms_texture_expr(&args[0]) { IMG_OP_SAMPLE } else { IMG_OP_LOD };
                    (coord.id, &args[2], mask)
                };
                let idx = self.emit_expr(idx_expr, Some(&Type::Scalar(Scalar::I32)))?;
                let idx = self.coerce(idx, &Type::Scalar(Scalar::I32))?;
                let scalar = spv_tex_scalar(&img.ty);
                let (out_id_ty, id) =
                    (self.b.intern_type(SpvType::Vec(4, scalar))?, self.b.alloc_id());
                push_inst(
                    &mut self.body,
                    OP_IMAGE_FETCH,
                    &[out_id_ty, id, img.id, coord_id, op_mask, idx.id],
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
                    if matches!(img.ty, Type::Texture2dArray(_)) {
                        // SPIR-V requires vec3<u32> (w, h, layers) for arrayed 2D images; drop .z.
                        let size3 = self.emit_query_size_lod_2d_array(img.id, lod_id)?;
                        push_inst(
                            &mut self.body,
                            OP_VECTOR_SHUFFLE,
                            &[out_id_ty, id, size3, size3, 0, 1],
                        );
                    } else {
                        push_inst(
                            &mut self.body,
                            OP_IMAGE_QUERY_SIZE_LOD,
                            &[out_id_ty, id, img.id, lod_id],
                        );
                    }
                }
                Ok(Some(Val { id, ty: out_ty }))
            }
            "textureNumLayers" if args.len() == 1 => {
                self.b.need_image_query = true;
                let img = self.emit_expr(&args[0], None)?;
                if !matches!(img.ty, Type::Texture2dArray(_)) {
                    return Err(WgslError::msg(
                        "SPIR-V: textureNumLayers only supports texture_2d_array",
                    ));
                }
                let lod0 = self.b.intern_const_i32(0)?;
                let size3 = self.emit_query_size_lod_2d_array(img.id, lod0)?;
                let u32_ty = self.b.intern_type(SpvType::U32)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[u32_ty, id, size3, 2]);
                Ok(Some(Val { id, ty: Type::Scalar(Scalar::U32) }))
            }
            _ => Ok(None),
        }
    }
}
