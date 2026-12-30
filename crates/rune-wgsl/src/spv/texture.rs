//! SPIR-V 1.3 texture type helpers and builtin emission (`textureSample*`, `textureLoad`,
//! `textureGather`, `textureStore`, `textureDimensions`, `textureNumLayers`), including typed
//! 2D, 2D-array (`Arrayed = 1`), 3D (`Dim = 3D`), cube (`Dim = Cube`), storage, and multisampled
//! 2D images (`MS = 1` with `Sample` operand `0x40`).

#![forbid(unsafe_code)]

use super::calls::parse_vec_ctor;
use super::fn_emit::{FnCtx, LocalSlot};
use super::image::module_const_only;
use super::{
    OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_CONSTANT_COMPOSITE, OP_IMAGE_FETCH,
    OP_IMAGE_QUERY_SAMPLES, OP_IMAGE_QUERY_SIZE, OP_IMAGE_QUERY_SIZE_LOD,
    OP_IMAGE_SAMPLE_EXPLICIT_LOD, OP_IMAGE_SAMPLE_IMPLICIT_LOD, OP_SAMPLED_IMAGE, OP_TYPE_IMAGE,
    OP_TYPE_SAMPLED_IMAGE, OP_VECTOR_SHUFFLE, SpvBuilder, SpvType, Val, push_inst,
};
use crate::WgslError;
use crate::ast::{BinOp, Expr, Literal, TypeExpr, UnOp};
use crate::check::{ConstValue, Scalar, Type, ValidatedModule};

pub(super) const MAX_CONST_DEPTH: usize = 64;
#[path = "tex_compare.rs"]
mod tex_compare;
pub(crate) use self::tex_compare::storage_format_info;
#[cfg(test)]
pub(super) use self::tex_compare::{
    IMG_OP_BIAS, IMG_OP_GRAD, OP_IMAGE_DREF_GATHER, OP_IMAGE_QUERY_LEVELS,
    OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD, OP_IMAGE_SAMPLE_DREF_IMPLICIT_LOD,
};

pub(super) const OP_IMAGE_GATHER: u16 = 96;
pub(super) const IMG_OP_LOD: u32 = 0x02;
pub(super) const IMG_OP_CONST_OFFSET: u32 = 0x08;
const IMG_OP_SAMPLE: u32 = 0x40;

#[derive(Clone, Copy)]
pub(super) enum LocalConst {
    I32(i32),
    Vec2I32([i32; 2]),
    Vec3I32([i32; 3]),
}

#[derive(Clone, Copy)]
enum ConstEvalErr {
    NonConst,
    Override,
    Depth,
}

impl ConstEvalErr {
    fn into_wgsl(self, dim: u8) -> WgslError {
        match self {
            Self::NonConst => {
                WgslError::msg(format!("SPIR-V: texture offset must be a constant vec{dim}<i32>"))
            }
            Self::Override => WgslError::msg(format!(
                "SPIR-V: texture offset must be a constant vec{dim}<i32>, not an override"
            )),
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

/// AST-level texture shape qualifiers not distinguished by `check::Type`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HandleFlags {
    pub(crate) arrayed: bool,
    pub(crate) ms: bool,
    pub(crate) is_3d: bool,
}

impl HandleFlags {
    pub(crate) const fn any(self) -> bool {
        self.arrayed || self.ms || self.is_3d
    }
}

pub(crate) fn ast_handle_flags(module: &ValidatedModule, ty: &TypeExpr) -> HandleFlags {
    let mut flags = HandleFlags::default();
    match resolve_ast_alias(module, ty) {
        TypeExpr::Template { name, .. } => match name.as_str() {
            "texture_multisampled_2d" => flags.ms = true,
            "texture_storage_2d_array" | "texture_cube_array" => flags.arrayed = true,
            "texture_storage_3d" => flags.is_3d = true,
            _ => {}
        },
        TypeExpr::Named(n) => match n.as_str() {
            "texture_depth_multisampled_2d" => flags.ms = true,
            "texture_depth_2d_array" => flags.arrayed = true,
            _ => {}
        },
    }
    flags
}

fn spv_tex_scalar(ty: &Type) -> Result<Scalar, WgslError> {
    match ty {
        Type::Texture2d(s)
        | Type::Texture2dArray(s)
        | Type::Texture3d(s)
        | Type::TextureCube(s) => Ok(spv_sampled_scalar(*s)),
        Type::TextureStorage2d { format, .. } => Ok(storage_format_info(format)?.0),
        _ => Ok(Scalar::F32),
    }
}

impl<'a> SpvBuilder<'a> {
    pub(super) fn intern_image(
        &mut self,
        s: Scalar,
        dim: u32,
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
        // Dim=2D(1)|3D(2)|Cube(3), Depth=0|1, Arrayed=0|1, MS=0|1, Sampled=1, Format=Unknown(0)
        push_inst(
            &mut self.types_consts,
            OP_TYPE_IMAGE,
            &[id, elem, dim, u32::from(depth), u32::from(arrayed), u32::from(ms), 1, 0],
        );
        Ok(id)
    }

    pub(super) fn intern_storage_image(
        &mut self,
        s: Scalar,
        fmt: u32,
        dim: u32,
        arrayed: bool,
    ) -> Result<u32, WgslError> {
        if is_extended_storage_format(fmt) {
            self.need_storage_ext_formats = true;
        }
        let elem = self.intern_type(match s {
            Scalar::I32 => SpvType::I32,
            Scalar::U32 => SpvType::U32,
            _ => SpvType::F32,
        })?;
        let id = self.alloc_id();
        // Dim=2D(1)|3D(2), Depth=0, Arrayed=0|1, MS=0, Sampled=2(storage), Format=fmt
        push_inst(
            &mut self.types_consts,
            OP_TYPE_IMAGE,
            &[id, elem, dim, 0, u32::from(arrayed), 0, 2, fmt],
        );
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

    pub(crate) fn global_handle_flags(&self, name: &str) -> HandleFlags {
        self.global_ty_expr(name).map_or_else(HandleFlags::default, |te| {
            ast_handle_flags(self.module, te)
        })
    }

    pub(crate) fn handle_spv_type(
        &self,
        ty: &Type,
        flags: HandleFlags,
    ) -> Result<SpvType, WgslError> {
        match ty {
            Type::Texture2d(s) if flags.ms => {
                Ok(SpvType::Image2dSampled(spv_sampled_scalar(*s), true))
            }
            Type::TextureCube(_) if flags.arrayed => {
                Err(WgslError::msg("SPIR-V emitter: unsupported type texture_cube_array"))
            }
            Type::TextureDepth2d => {
                Ok(SpvType::Image2dDepth { arrayed: flags.arrayed, ms: flags.ms })
            }
            Type::TextureStorage2d { format, .. } => {
                let (scalar, fmt, _) = storage_format_info(format)?;
                let dim = if flags.is_3d { 2 } else { 1 };
                Ok(SpvType::ImageStorage { scalar, fmt, dim, arrayed: flags.arrayed })
            }
            _ => self.spv_type_for(ty, false),
        }
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    fn handle_flags_for(&self, expr: &Expr) -> HandleFlags {
        match self.handle_slot_for(expr) {
            Some(LocalSlot::HandlePtr { flags, .. }) => flags,
            _ => HandleFlags::default(),
        }
    }

    fn is_ms_texture_expr(&self, expr: &Expr) -> bool {
        self.handle_flags_for(expr).ms
    }

    fn is_arrayed_handle_expr(&self, expr: &Expr) -> bool {
        self.handle_flags_for(expr).arrayed
    }

    fn is_3d_handle_expr(&self, expr: &Expr) -> bool {
        self.handle_flags_for(expr).is_3d
    }

    fn emit_sampled_image(&mut self, img_expr: &Expr, img: &Val, smp: &Val) -> Result<u32, WgslError> {
        if self.is_ms_texture_expr(img_expr) {
            return Err(WgslError::msg("SPIR-V: multisampled textures cannot be sampled"));
        }
        let flags = HandleFlags {
            arrayed: matches!(img.ty, Type::TextureDepth2d)
                && self.is_arrayed_handle_expr(img_expr),
            ..HandleFlags::default()
        };
        let img_ty = self.b.handle_spv_type(&img.ty, flags)?;
        let si_ty = self.b.intern_type(SpvType::SampledImage(Box::new(img_ty)))?;
        let si = self.b.alloc_id();
        push_inst(&mut self.body, OP_SAMPLED_IMAGE, &[si_ty, si, img.id, smp.id]);
        self.decorate_sampled_image_if_non_uniform(img_expr, si);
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

    fn coerce_int_coord(&self, coord: Val, dim: u8, callee: &str) -> Result<Val, WgslError> {
        if matches!(coord.ty, Type::Vec(n, Scalar::I32 | Scalar::U32) if n == dim) {
            Ok(coord)
        } else {
            Err(WgslError::msg(format!(
                "SPIR-V: {callee} requires vec{dim}<i32> or vec{dim}<u32> coordinates, got {:?}",
                coord.ty
            )))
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

    fn emit_sample_coord(
        &mut self,
        args: &[Expr],
        is_array: bool,
        is_3d: bool,
    ) -> Result<(u32, usize), WgslError> {
        let dim = if is_3d { 3 } else { 2 };
        let coord_ty = Type::Vec(dim, Scalar::F32);
        let uv = self.emit_expr(&args[2], Some(&coord_ty))?;
        if !matches!(uv.ty, Type::Vec(n, s) if n == dim && s != Scalar::Bool) {
            return Err(WgslError::msg(format!(
                "SPIR-V: texture sample coordinates must be vec{dim} numeric, got {:?}",
                uv.ty
            )));
        }
        if is_array {
            let layer = self.emit_expr(&args[3], Some(&Type::Scalar(Scalar::I32)))?;
            Ok((self.emit_array_coord(uv, layer, Scalar::F32)?.id, 4))
        } else {
            Ok((self.coerce(uv, &coord_ty)?.id, 3))
        }
    }

    pub(super) fn eval_local_const(&self, expr: &Expr) -> Result<Option<LocalConst>, WgslError> {
        for dim in [2, 3] {
            match self.resolve_const_vec_i32(expr, dim) {
                Ok([x, y, _]) if dim == 2 => return Ok(Some(LocalConst::Vec2I32([x, y]))),
                Ok(v) => return Ok(Some(LocalConst::Vec3I32(v))),
                Err(ConstEvalErr::Depth) => return Err(ConstEvalErr::Depth.into_wgsl(dim)),
                Err(ConstEvalErr::NonConst | ConstEvalErr::Override) => {}
            }
        }
        match self.resolve_const_i32(expr, false, 0) {
            Ok(v) => Ok(Some(LocalConst::I32(v))),
            Err(ConstEvalErr::Depth) => Err(ConstEvalErr::Depth.into_wgsl(2)),
            Err(ConstEvalErr::NonConst | ConstEvalErr::Override) => Ok(None),
        }
    }

    fn resolve_const_vec_i32<'e>(
        &'e self,
        mut expr: &'e Expr,
        dim: u8,
    ) -> Result<[i32; 3], ConstEvalErr> {
        let mut from_module = false;
        for depth in 0..MAX_CONST_DEPTH {
            match expr {
                Expr::Ident(name) => {
                    if !from_module && let Some(slot) = self.locals.get(name) {
                        return match slot {
                            LocalSlot::Const { cval: Some(LocalConst::Vec2I32([x, y])), .. }
                                if dim == 2 =>
                            {
                                Ok([*x, *y, 0])
                            }
                            LocalSlot::Const { cval: Some(LocalConst::Vec3I32(v)), .. }
                                if dim == 3 =>
                            {
                                Ok(*v)
                            }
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
                    let Some((n, scalar_opt)) =
                        parse_vec_ctor(callee, template_args, self.b.module)
                    else {
                        return Err(non_const_offset_err());
                    };
                    if n != dim || !matches!(scalar_opt, None | Some(Scalar::I32)) {
                        return Err(non_const_offset_err());
                    }
                    let r = |e| self.resolve_const_i32(e, from_module, depth);
                    return match (dim, args.as_slice()) {
                        (_, []) => Ok([0, 0, 0]),
                        (_, [a]) => {
                            let v = r(a)?;
                            Ok([v, v, v])
                        }
                        (2, [a, b]) => Ok([r(a)?, r(b)?, 0]),
                        (3, [a, b, c]) => Ok([r(a)?, r(b)?, r(c)?]),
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

    fn emit_const_offset(&mut self, expr: &Expr, is_3d: bool) -> Result<u32, WgslError> {
        let dim = if is_3d { 3 } else { 2 };
        let [x, y, z] = self.resolve_const_vec_i32(expr, dim).map_err(|e| e.into_wgsl(dim))?;
        let vec_ty = self.b.intern_type(SpvType::Vec(dim, Scalar::I32))?;
        let (cx, cy) = (self.b.intern_const_i32(x)?, self.b.intern_const_i32(y)?);
        let cz = is_3d.then(|| self.b.intern_const_i32(z)).transpose()?;
        let id = self.b.alloc_id();
        if let Some(cz) = cz {
            push_inst(&mut self.b.types_consts, OP_CONSTANT_COMPOSITE, &[vec_ty, id, cx, cy, cz]);
        } else {
            push_inst(&mut self.b.types_consts, OP_CONSTANT_COMPOSITE, &[vec_ty, id, cx, cy]);
        }
        Ok(id)
    }

    fn emit_query_size_vec3(&mut self, img_id: u32, lod_id: Option<u32>) -> Result<u32, WgslError> {
        let vec3_ty = self.b.intern_type(SpvType::Vec(3, Scalar::U32))?;
        let id = self.b.alloc_id();
        if let Some(lod) = lod_id {
            push_inst(&mut self.body, OP_IMAGE_QUERY_SIZE_LOD, &[vec3_ty, id, img_id, lod]);
        } else {
            push_inst(&mut self.body, OP_IMAGE_QUERY_SIZE, &[vec3_ty, id, img_id]);
        }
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
                    || (is_depth && self.is_arrayed_handle_expr(&args[0]));
                if is_array && args.len() < 4 {
                    return Err(WgslError::msg(
                        "SPIR-V: textureSample on texture_2d_array requires array index",
                    ));
                }
                let is_3d = matches!(img.ty, Type::Texture3d(_));
                let is_cube = matches!(img.ty, Type::TextureCube(_));
                let smp = self.emit_expr(&args[1], None)?;
                let (coord_id, next) = self.emit_sample_coord(args, is_array, is_3d || is_cube)?;
                if is_cube && args.get(next).is_some() {
                    return Err(WgslError::msg(
                        "SPIR-V: textureSample on texture_cube does not support an offset",
                    ));
                }
                let off_id = args.get(next).map(|e| self.emit_const_offset(e, is_3d)).transpose()?;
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
                    || (is_depth && self.is_arrayed_handle_expr(&args[0]));
                if is_array && args.len() < 5 {
                    return Err(WgslError::msg(
                        "SPIR-V: textureSampleLevel on texture_2d_array requires array index and level",
                    ));
                }
                let is_3d = matches!(img.ty, Type::Texture3d(_));
                let is_cube = matches!(img.ty, Type::TextureCube(_));
                let smp = self.emit_expr(&args[1], None)?;
                let (coord_id, next) = self.emit_sample_coord(args, is_array, is_3d || is_cube)?;
                let lod = self.emit_expr(&args[next], Some(&Type::Scalar(Scalar::F32)))?;
                let lod = self.coerce(lod, &Type::Scalar(Scalar::F32))?;
                if is_cube && args.get(next + 1).is_some() {
                    return Err(WgslError::msg(
                        "SPIR-V: textureSampleLevel on texture_cube does not support an offset",
                    ));
                }
                let off_id =
                    args.get(next + 1).map(|e| self.emit_const_offset(e, is_3d)).transpose()?;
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
            "textureLoad" if args.len() >= 2 => {
                let img = self.emit_expr(&args[0], None)?;
                if matches!(img.ty, Type::TextureStorage2d { .. }) {
                    return self.emit_storage_load(img, args);
                }
                if args.len() == 2 {
                    return Err(WgslError::msg(
                        "SPIR-V: 2-argument textureLoad requires a storage texture",
                    ));
                }
                if matches!(img.ty, Type::TextureCube(_)) {
                    return Err(WgslError::msg(
                        "SPIR-V: textureLoad does not support texture_cube",
                    ));
                }
                let is_depth = matches!(img.ty, Type::TextureDepth2d);
                let is_array = matches!(img.ty, Type::Texture2dArray(_))
                    || (is_depth && self.is_arrayed_handle_expr(&args[0]));
                if is_array && args.len() < 4 {
                    return Err(WgslError::msg(
                        "SPIR-V: textureLoad on texture_2d_array requires array index and level",
                    ));
                }
                let is_3d = matches!(img.ty, Type::Texture3d(_));
                let coord_dim = if is_3d { 3 } else { 2 };
                let coord = self.emit_expr(&args[1], Some(&Type::Vec(coord_dim, Scalar::I32)))?;
                if is_3d && !matches!(coord.ty, Type::Vec(3, Scalar::I32 | Scalar::U32)) {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: textureLoad on texture_3d requires vec3<i32> or vec3<u32> coordinates, got {:?}",
                        coord.ty
                    )));
                }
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
            "textureDimensions" if !args.is_empty() => {
                self.b.need_image_query = true;
                let img = self.emit_expr(&args[0], None)?;
                let is_storage = matches!(img.ty, Type::TextureStorage2d { .. });
                let is_3d = matches!(img.ty, Type::Texture3d(_))
                    || (is_storage && self.is_3d_handle_expr(&args[0]));
                let dim = if is_3d { 3 } else { 2 };
                let out_ty = Type::Vec(dim, Scalar::U32);
                let out_id_ty = self.b.intern_type(SpvType::Vec(dim, Scalar::U32))?;
                let id = self.b.alloc_id();
                if is_storage || self.is_ms_texture_expr(&args[0]) {
                    if is_storage && args.len() > 1 {
                        return Err(WgslError::msg(
                            "SPIR-V: textureDimensions on storage textures does not accept a level argument",
                        ));
                    }
                    if is_storage && self.is_arrayed_handle_expr(&args[0]) {
                        // SPIR-V requires vec3<u32> (w, h, layers) for arrayed 2D images; drop .z.
                        let size3 = self.emit_query_size_vec3(img.id, None)?;
                        push_inst(
                            &mut self.body,
                            OP_VECTOR_SHUFFLE,
                            &[out_id_ty, id, size3, size3, 0, 1],
                        );
                    } else {
                        push_inst(&mut self.body, OP_IMAGE_QUERY_SIZE, &[out_id_ty, id, img.id]);
                    }
                } else {
                    let lod_id = if let Some(level_expr) = args.get(1) {
                        let lv = self.emit_expr(level_expr, Some(&Type::Scalar(Scalar::I32)))?;
                        self.coerce(lv, &Type::Scalar(Scalar::I32))?.id
                    } else {
                        self.b.intern_const_i32(0)?
                    };
                    if matches!(img.ty, Type::Texture2dArray(_))
                        || (matches!(img.ty, Type::TextureDepth2d)
                            && self.is_arrayed_handle_expr(&args[0]))
                    {
                        // SPIR-V requires vec3<u32> (w, h, layers) for arrayed 2D images; drop .z.
                        let size3 = self.emit_query_size_vec3(img.id, Some(lod_id))?;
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
                let is_storage_arr = matches!(img.ty, Type::TextureStorage2d { .. })
                    && self.is_arrayed_handle_expr(&args[0]);
                let size3 = if matches!(img.ty, Type::Texture2dArray(_)) {
                    let lod0 = self.b.intern_const_i32(0)?;
                    self.emit_query_size_vec3(img.id, Some(lod0))?
                } else if is_storage_arr {
                    self.emit_query_size_vec3(img.id, None)?
                } else {
                    return Err(WgslError::msg(
                        "SPIR-V: textureNumLayers only supports texture_2d_array and texture_storage_2d_array",
                    ));
                };
                let u32_ty = self.b.intern_type(SpvType::U32)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[u32_ty, id, size3, 2]);
                Ok(Some(Val { id, ty: Type::Scalar(Scalar::U32) }))
            }
            _ => self.emit_texture_ext_call(callee, args),
        }
    }
}
