//! SPIR-V 1.3 texture type helpers and builtin emission (`textureSample*`, `textureLoad`,
//! `textureGather`, `textureStore`, `textureDimensions`, `textureNumLayers`), including typed
//! 2D, 2D-array (`Arrayed = 1`), and multisampled 2D images (`MS = 1` with `Sample` operand
//! `0x40`).

#![forbid(unsafe_code)]

use super::calls::parse_vec_ctor;
use super::fn_emit::{FnCtx, LocalSlot};
use super::image::module_const_only;
use super::{
    OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_CONSTANT_COMPOSITE, OP_IMAGE_FETCH,
    OP_IMAGE_QUERY_SAMPLES, OP_IMAGE_QUERY_SIZE, OP_IMAGE_QUERY_SIZE_LOD, OP_IMAGE_READ,
    OP_IMAGE_SAMPLE_EXPLICIT_LOD,
    OP_IMAGE_SAMPLE_IMPLICIT_LOD, OP_IMAGE_WRITE, OP_SAMPLED_IMAGE, OP_TYPE_IMAGE,
    OP_TYPE_SAMPLED_IMAGE, OP_VECTOR_SHUFFLE, SpvBuilder, SpvType, Val, push_inst,
};
use crate::wgsl::WgslError;
use crate::wgsl::ast::{AccessMode, BinOp, Expr, Literal, TypeExpr, UnOp};
use crate::wgsl::check::{ConstValue, Scalar, Type, ValidatedModule};

pub(super) const MAX_CONST_DEPTH: usize = 64;
pub(super) const OP_IMAGE_GATHER: u16 = 96;
const IMG_OP_LOD: u32 = 0x02;
const IMG_OP_CONST_OFFSET: u32 = 0x08;
const IMG_OP_SAMPLE: u32 = 0x40;

#[derive(Clone, Copy)]
pub(super) enum LocalConst {
    I32(i32),
    Vec2I32([i32; 2]),
}

#[derive(Clone, Copy)]
enum ConstEvalErr {
    NonConst,
    Override,
    Depth,
}

impl ConstEvalErr {
    fn into_wgsl(self) -> WgslError {
        match self {
            Self::NonConst => WgslError::msg("SPIR-V: texture offset must be a constant vec2<i32>"),
            Self::Override => WgslError::msg(
                "SPIR-V: texture offset must be a constant vec2<i32>, not an override",
            ),
            Self::Depth => {
                WgslError::msg("SPIR-V: constant texture offset exceeded maximum resolution depth")
            }
        }
    }
}

const fn non_const_offset_err() -> ConstEvalErr {
    ConstEvalErr::NonConst
}

const fn const_depth_err() -> ConstEvalErr {
    ConstEvalErr::Depth
}

pub(crate) fn spv_sampled_scalar(s: Scalar) -> Scalar {
    match s {
        Scalar::I32 | Scalar::U32 => s,
        _ => Scalar::F32,
    }
}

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

const fn is_extended_storage_format(fmt: u32) -> bool {
    matches!(fmt, 6..=20 | 25..=29 | 34..=39)
}

fn resolve_ast_alias<'a>(module: &'a ValidatedModule, mut ty: &'a TypeExpr) -> &'a TypeExpr {
    for _ in 0..=module.ast.aliases.len() {
        let TypeExpr::Named(n) = ty else { break };
        let Some(a) = module.ast.aliases.iter().find(|a| a.name == *n) else { break };
        ty = &a.ty;
    }
    ty
}

pub(crate) fn is_ast_ms_2d<'a>(module: &'a ValidatedModule, ty: &'a TypeExpr) -> bool {
    match resolve_ast_alias(module, ty) {
        TypeExpr::Template { name, .. } => name == "texture_multisampled_2d",
        TypeExpr::Named(n) => n == "texture_depth_multisampled_2d",
    }
}

pub(crate) fn is_ast_depth_array_2d<'a>(module: &'a ValidatedModule, ty: &'a TypeExpr) -> bool {
    matches!(resolve_ast_alias(module, ty), TypeExpr::Named(n) if n == "texture_depth_2d_array")
}

fn spv_tex_scalar(ty: &Type) -> Result<Scalar, WgslError> {
    match ty {
        Type::Texture2d(s) | Type::Texture2dArray(s) => Ok(spv_sampled_scalar(*s)),
        Type::TextureStorage2d { format, .. } => Ok(storage_format_info(format)?.0),
        _ => Ok(Scalar::F32),
    }
}

impl<'a> SpvBuilder<'a> {
    pub(super) fn intern_image_2d(
        &mut self,
        s: Scalar,
        depth: bool,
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
        // Dim=2D(1), Depth=0|1, Arrayed=0|1, MS=0|1, Sampled=1, Format=Unknown(0)
        push_inst(
            &mut self.types_consts,
            OP_TYPE_IMAGE,
            &[id, elem, 1, u32::from(depth), u32::from(arrayed), u32::from(ms), 1, 0],
        );
        Ok(id)
    }

    pub(super) fn intern_storage_image_2d(&mut self, s: Scalar, fmt: u32) -> Result<u32, WgslError> {
        if is_extended_storage_format(fmt) {
            self.need_storage_ext_formats = true;
        }
        let elem = self.intern_type(match s {
            Scalar::I32 => SpvType::I32,
            Scalar::U32 => SpvType::U32,
            _ => SpvType::F32,
        })?;
        let id = self.alloc_id();
        // Dim=2D(1), Depth=0, Arrayed=0, MS=0, Sampled=2(storage), Format=fmt
        push_inst(&mut self.types_consts, OP_TYPE_IMAGE, &[id, elem, 1, 0, 0, 0, 2, fmt]);
        Ok(id)
    }

    pub(super) fn intern_sampled_image(&mut self, img_ty: SpvType) -> Result<u32, WgslError> {
        let img = self.intern_type(img_ty)?;
        let id = self.alloc_id();
        push_inst(&mut self.types_consts, OP_TYPE_SAMPLED_IMAGE, &[id, img]);
        Ok(id)
    }

    fn global_ty_expr(&self, name: &str) -> Option<&'a TypeExpr> {
        self.module.ast.globals.iter().find(|g| g.name == name).and_then(|g| g.ty.as_ref())
    }

    pub(crate) fn global_is_ms_2d(&self, name: &str) -> bool {
        self.global_ty_expr(name).is_some_and(|te| is_ast_ms_2d(self.module, te))
    }

    pub(crate) fn global_is_depth_array_2d(&self, name: &str) -> bool {
        self.global_ty_expr(name).is_some_and(|te| is_ast_depth_array_2d(self.module, te))
    }

    pub(crate) fn handle_spv_type(
        &self,
        ty: &Type,
        arrayed: bool,
        ms: bool,
    ) -> Result<SpvType, WgslError> {
        match *ty {
            Type::Texture2d(s) if ms => Ok(SpvType::Image2dSampled(spv_sampled_scalar(s), true)),
            Type::TextureDepth2d => Ok(SpvType::Image2dDepth { arrayed, ms }),
            _ => self.spv_type_for(ty, false),
        }
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    fn is_ms_texture_expr(&self, expr: &Expr) -> bool {
        matches!(self.handle_slot_for(expr), Some(LocalSlot::HandlePtr { ms: true, .. }))
    }

    fn is_arrayed_depth_expr(&self, expr: &Expr) -> bool {
        matches!(self.handle_slot_for(expr), Some(LocalSlot::HandlePtr { arrayed: true, .. }))
    }

    fn emit_sampled_image(&mut self, img_expr: &Expr, img: &Val, smp: &Val) -> Result<u32, WgslError> {
        if self.is_ms_texture_expr(img_expr) {
            return Err(WgslError::msg("SPIR-V: multisampled textures cannot be sampled"));
        }
        let arrayed = matches!(img.ty, Type::TextureDepth2d) && self.is_arrayed_depth_expr(img_expr);
        let img_ty = self.b.handle_spv_type(&img.ty, arrayed, false)?;
        let si_ty = self.b.intern_type(SpvType::SampledImage(Box::new(img_ty)))?;
        let si = self.b.alloc_id();
        push_inst(&mut self.body, OP_SAMPLED_IMAGE, &[si_ty, si, img.id, smp.id]);
        Ok(si)
    }

    fn finish_image_sample(&mut self, id: u32, scalar: Scalar, is_depth: bool) -> Result<Option<Val>, WgslError> {
        if is_depth {
            let f32_ty = self.b.intern_type(SpvType::F32)?;
            let d_id = self.b.alloc_id();
            push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[f32_ty, d_id, id, 0]);
            return Ok(Some(Val { id: d_id, ty: Type::Scalar(Scalar::F32) }));
        }
        Ok(Some(Val { id, ty: Type::Vec(4, scalar) }))
    }

    fn coerce_int_coord_2d(&mut self, coord: Val) -> Result<Val, WgslError> {
        if matches!(coord.ty, Type::Vec(2, Scalar::I32 | Scalar::U32)) {
            Ok(coord)
        } else {
            self.coerce(coord, &Type::Vec(2, Scalar::I32))
        }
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

    pub(super) fn eval_local_const(&self, expr: &Expr) -> Result<Option<LocalConst>, WgslError> {
        match self.resolve_const_vec2_i32(expr) {
            Ok(v) => return Ok(Some(LocalConst::Vec2I32(v))),
            Err(ConstEvalErr::Depth) => return Err(ConstEvalErr::Depth.into_wgsl()),
            Err(ConstEvalErr::NonConst | ConstEvalErr::Override) => {}
        }
        match self.resolve_const_i32(expr, false, 0) {
            Ok(v) => Ok(Some(LocalConst::I32(v))),
            Err(ConstEvalErr::Depth) => Err(ConstEvalErr::Depth.into_wgsl()),
            Err(ConstEvalErr::NonConst | ConstEvalErr::Override) => Ok(None),
        }
    }

    fn resolve_const_vec2_i32<'e>(&'e self, mut expr: &'e Expr) -> Result<[i32; 2], ConstEvalErr> {
        let mut from_module = false;
        for depth in 0..MAX_CONST_DEPTH {
            match expr {
                Expr::Ident(name) => {
                    if !from_module && let Some(slot) = self.locals.get(name) {
                        return match slot {
                            LocalSlot::Const { cval: Some(LocalConst::Vec2I32(v)), .. } => Ok(*v),
                            _ => Err(non_const_offset_err()),
                        };
                    }
                    if self.b.module.overrides.contains_key(name.as_str()) {
                        return Err(ConstEvalErr::Override);
                    }
                    if self.b.module.const_value(name).is_some() {
                        return Err(non_const_offset_err());
                    }
                    let Some(decl) = self.b.module.ast.consts.iter().find(|c| c.name == *name)
                    else {
                        return Err(non_const_offset_err());
                    };
                    expr = &decl.init;
                    from_module = true;
                }
                Expr::Call { callee, template_args, args } => {
                    let Some((2, scalar_opt)) =
                        parse_vec_ctor(callee, template_args, self.b.module)
                    else {
                        return Err(non_const_offset_err());
                    };
                    if !matches!(scalar_opt, None | Some(Scalar::I32)) {
                        return Err(non_const_offset_err());
                    }
                    return match args.as_slice() {
                        [] => Ok([0, 0]),
                        [a] => {
                            let v = self.resolve_const_i32(a, from_module, depth)?;
                            Ok([v, v])
                        }
                        [a, b] => Ok([
                            self.resolve_const_i32(a, from_module, depth)?,
                            self.resolve_const_i32(b, from_module, depth)?,
                        ]),
                        _ => Err(non_const_offset_err()),
                    };
                }
                _ => return Err(non_const_offset_err()),
            }
        }
        Err(const_depth_err())
    }

    fn resolve_const_i32(
        &self,
        root: &Expr,
        from_module: bool,
        base_depth: usize,
    ) -> Result<i32, ConstEvalErr> {
        enum Task<'t> {
            Eval(&'t Expr, bool, usize),
            Neg,
            BitNot,
            Bin(BinOp),
            CastI32,
        }
        let mut tasks = vec![Task::Eval(root, from_module, base_depth)];
        let mut vals: Vec<i64> = Vec::new();
        while let Some(task) = tasks.pop() {
            match task {
                Task::Eval(expr, in_mod, depth) => {
                    if depth >= MAX_CONST_DEPTH {
                        return Err(const_depth_err());
                    }
                    match expr {
                        Expr::Lit(Literal::Int(v, Some('u'))) => {
                            vals.push(i64::from(u32::try_from(*v).map_err(|_| non_const_offset_err())?));
                        }
                        Expr::Lit(Literal::Int(v, Some('i'))) => {
                            vals.push(i64::from(i32::try_from(*v).map_err(|_| non_const_offset_err())?));
                        }
                        Expr::Lit(Literal::Int(v, None)) => vals.push(*v),
                        Expr::Ident(name) => {
                            if !in_mod && let Some(slot) = self.locals.get(name) {
                                let LocalSlot::Const { cval: Some(LocalConst::I32(v)), .. } = slot
                                else {
                                    return Err(non_const_offset_err());
                                };
                                vals.push(i64::from(*v));
                                continue;
                            }
                            if self.b.module.overrides.contains_key(name.as_str()) {
                                return Err(ConstEvalErr::Override);
                            }
                            let v = match module_const_only(self.b.module, name)
                                .ok_or_else(non_const_offset_err)?
                            {
                                ConstValue::I32(v) => i64::from(v),
                                ConstValue::U32(v) => i64::from(v),
                                ConstValue::AbstractInt(v) => v,
                                _ => return Err(non_const_offset_err()),
                            };
                            vals.push(v);
                        }
                        Expr::Unary { op: UnOp::Neg, expr: inner } => {
                            if matches!(inner.as_ref(), Expr::Lit(Literal::Int(_, Some('u'))))
                                || matches!(
                                    inner.as_ref(),
                                    Expr::Ident(n)
                                        if matches!(
                                            module_const_only(self.b.module, n),
                                            Some(ConstValue::U32(_))
                                        ) && (in_mod || !self.locals.contains_key(n))
                                )
                            {
                                return Err(non_const_offset_err());
                            }
                            tasks.push(Task::Neg);
                            tasks.push(Task::Eval(inner, in_mod, depth + 1));
                        }
                        Expr::Unary { op: UnOp::BitNot, expr: inner } => {
                            tasks.push(Task::BitNot);
                            tasks.push(Task::Eval(inner, in_mod, depth + 1));
                        }
                        Expr::Binary { op, left, right } => {
                            tasks.push(Task::Bin(*op));
                            tasks.push(Task::Eval(right, in_mod, depth + 1));
                            tasks.push(Task::Eval(left, in_mod, depth + 1));
                        }
                        Expr::Call { callee, args, .. } if args.len() == 1 && callee == "i32" => {
                            tasks.push(Task::CastI32);
                            tasks.push(Task::Eval(&args[0], in_mod, depth + 1));
                        }
                        _ => return Err(non_const_offset_err()),
                    }
                }
                Task::Neg => {
                    let v = vals.pop().ok_or_else(non_const_offset_err)?;
                    vals.push(v.checked_neg().ok_or_else(non_const_offset_err)?);
                }
                Task::BitNot => {
                    let v = vals.pop().ok_or_else(non_const_offset_err)?;
                    vals.push(!v);
                }
                Task::CastI32 => {
                    let v = vals.pop().ok_or_else(non_const_offset_err)?;
                    vals.push(i64::from(i32::try_from(v).map_err(|_| non_const_offset_err())?));
                }
                Task::Bin(op) => {
                    let r = vals.pop().ok_or_else(non_const_offset_err)?;
                    let l = vals.pop().ok_or_else(non_const_offset_err)?;
                    let out = match op {
                        BinOp::Add => l.checked_add(r),
                        BinOp::Sub => l.checked_sub(r),
                        BinOp::Mul => l.checked_mul(r),
                        BinOp::Div => l.checked_div(r),
                        BinOp::Mod => l.checked_rem(r),
                        BinOp::BitAnd => Some(l & r),
                        BinOp::BitOr => Some(l | r),
                        BinOp::BitXor => Some(l ^ r),
                        BinOp::Shl => {
                            u32::try_from(r).ok().filter(|&s| s < 32).and_then(|s| l.checked_shl(s))
                        }
                        BinOp::Shr => {
                            u32::try_from(r).ok().filter(|&s| s < 32).and_then(|s| l.checked_shr(s))
                        }
                        _ => None,
                    }
                    .ok_or_else(non_const_offset_err)?;
                    vals.push(out);
                }
            }
        }
        let [v] = vals.as_slice() else { return Err(non_const_offset_err()) };
        i32::try_from(*v).map_err(|_| non_const_offset_err())
    }

    fn emit_const_offset_2d(&mut self, expr: &Expr) -> Result<u32, WgslError> {
        let [x, y] = self.resolve_const_vec2_i32(expr).map_err(ConstEvalErr::into_wgsl)?;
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
                let is_depth = matches!(img.ty, Type::TextureDepth2d);
                let is_array = matches!(img.ty, Type::Texture2dArray(_))
                    || (is_depth && self.is_arrayed_depth_expr(&args[0]));
                if is_array && args.len() < 4 {
                    return Err(WgslError::msg(
                        "SPIR-V: textureSample on texture_2d_array requires array index",
                    ));
                }
                let smp = self.emit_expr(&args[1], None)?;
                let (coord_id, next) = self.emit_sample_coord(args, is_array)?;
                let off_id = args.get(next).map(|e| self.emit_const_offset_2d(e)).transpose()?;
                let si = self.emit_sampled_image(&args[0], &img, &smp)?;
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
                self.finish_image_sample(id, Scalar::F32, is_depth)
            }
            "textureSampleLevel" if args.len() >= 4 => {
                let img = self.emit_expr(&args[0], None)?;
                let is_depth = matches!(img.ty, Type::TextureDepth2d);
                let is_array = matches!(img.ty, Type::Texture2dArray(_))
                    || (is_depth && self.is_arrayed_depth_expr(&args[0]));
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
                let si = self.emit_sampled_image(&args[0], &img, &smp)?;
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
                self.finish_image_sample(id, Scalar::F32, is_depth)
            }
            "textureLoad" if args.len() == 2 => {
                let img = self.emit_expr(&args[0], None)?;
                let Type::TextureStorage2d { format, access } = &img.ty else {
                    return Err(WgslError::msg(
                        "SPIR-V: 2-argument textureLoad requires a texture_storage_2d",
                    ));
                };
                if *access == AccessMode::Write {
                    return Err(WgslError::msg(
                        "SPIR-V: textureLoad cannot read from a write-only storage texture",
                    ));
                }
                let (scalar, spv_fmt, _) = storage_format_info(format)?;
                if spv_fmt == 0 {
                    self.b.need_storage_read_without_fmt = true;
                }
                let coord = self.emit_expr(&args[1], Some(&Type::Vec(2, Scalar::I32)))?;
                let coord = self.coerce_int_coord_2d(coord)?;
                let (out_id_ty, id) =
                    (self.b.intern_type(SpvType::Vec(4, scalar))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_IMAGE_READ, &[out_id_ty, id, img.id, coord.id]);
                Ok(Some(Val { id, ty: Type::Vec(4, scalar) }))
            }
            "textureLoad" if args.len() >= 3 => {
                let img = self.emit_expr(&args[0], None)?;
                if matches!(img.ty, Type::TextureStorage2d { .. }) {
                    return Err(WgslError::msg(
                        "SPIR-V: textureLoad on texture_storage_2d takes 2 arguments",
                    ));
                }
                let is_depth = matches!(img.ty, Type::TextureDepth2d);
                let is_array = matches!(img.ty, Type::Texture2dArray(_))
                    || (is_depth && self.is_arrayed_depth_expr(&args[0]));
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
                let scalar = spv_tex_scalar(&img.ty)?;
                let (out_id_ty, id) =
                    (self.b.intern_type(SpvType::Vec(4, scalar))?, self.b.alloc_id());
                push_inst(
                    &mut self.body,
                    OP_IMAGE_FETCH,
                    &[out_id_ty, id, img.id, coord_id, op_mask, idx.id],
                );
                self.finish_image_sample(id, scalar, is_depth)
            }
            "textureGather" if (4..=6).contains(&args.len()) => {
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
                let comp_id = self.b.intern_const_i32(comp_val)?;
                let img = self.emit_expr(&args[1], None)?;
                let (s, is_array) = match img.ty {
                    Type::Texture2d(s) => (s, false),
                    Type::Texture2dArray(s) => (s, true),
                    _ => {
                        return Err(WgslError::msg(
                            "SPIR-V: textureGather only supports texture_2d and texture_2d_array",
                        ));
                    }
                };
                if !is_array && self.is_ms_texture_expr(&args[1]) {
                    return Err(WgslError::msg(
                        "SPIR-V: textureGather does not support multisampled textures",
                    ));
                }
                let smp = self.emit_expr(&args[2], None)?;
                let uv = self.emit_expr(&args[3], Some(&Type::Vec(2, Scalar::F32)))?;
                let (coord_id, off_expr) = if is_array {
                    if args.len() < 5 {
                        return Err(WgslError::msg(
                            "SPIR-V: textureGather on texture_2d_array requires array index",
                        ));
                    }
                    let layer = self.emit_expr(&args[4], Some(&Type::Scalar(Scalar::I32)))?;
                    (self.emit_array_coord(uv, layer, Scalar::F32)?.id, args.get(5))
                } else {
                    if args.len() > 5 {
                        return Err(WgslError::msg(
                            "SPIR-V: textureGather on texture_2d takes 4 or 5 arguments",
                        ));
                    }
                    (self.coerce(uv, &Type::Vec(2, Scalar::F32))?.id, args.get(4))
                };
                let off_id = off_expr.map(|e| self.emit_const_offset_2d(e)).transpose()?;
                let si = self.emit_sampled_image(&args[1], &img, &smp)?;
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
            "textureStore" if args.len() == 3 => {
                let img = self.emit_expr(&args[0], None)?;
                let Type::TextureStorage2d { format, access } = &img.ty else {
                    return Err(WgslError::msg("SPIR-V: textureStore requires a texture_storage_2d"));
                };
                if *access == AccessMode::Read {
                    return Err(WgslError::msg(
                        "SPIR-V: textureStore cannot write to a read-only storage texture",
                    ));
                }
                let (scalar, spv_fmt, _) = storage_format_info(format)?;
                if spv_fmt == 0 {
                    self.b.need_storage_write_without_fmt = true;
                }
                let coord = self.emit_expr(&args[1], Some(&Type::Vec(2, Scalar::I32)))?;
                let coord = self.coerce_int_coord_2d(coord)?;
                let val_ty = Type::Vec(4, scalar);
                let val = self.emit_expr(&args[2], Some(&val_ty))?;
                let val = self.coerce(val, &val_ty)?;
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
                    if matches!(img.ty, Type::Texture2dArray(_))
                        || (matches!(img.ty, Type::TextureDepth2d)
                            && self.is_arrayed_depth_expr(&args[0]))
                    {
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
            "textureNumSamples" if args.len() == 1 => {
                if !self.is_ms_texture_expr(&args[0]) {
                    return Err(WgslError::msg(
                        "SPIR-V: textureNumSamples requires a multisampled texture",
                    ));
                }
                self.b.need_image_query = true;
                let img = self.emit_expr(&args[0], None)?;
                let u32_ty = self.b.intern_type(SpvType::U32)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_IMAGE_QUERY_SAMPLES, &[u32_ty, id, img.id]);
                Ok(Some(Val { id, ty: Type::Scalar(Scalar::U32) }))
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
