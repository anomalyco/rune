//! SPIR-V 1.3 call, constructor, texture, and GLSL.std.450 builtin emission.

#![forbid(unsafe_code)]

use super::*;
use super::fn_emit::{FnCtx, LocalSlot};
use crate::wgsl::check::{Scalar, Type};
use crate::wgsl::WgslError;

const OP_IMAGE_GATHER: u16 = 96;

// GLSL.std.450 instruction numbers
const GLSL_F_ABS: u32 = 4;
const GLSL_S_ABS: u32 = 5;
pub(super) const GLSL_F_SIGN: u32 = 6;
pub(super) const GLSL_S_SIGN: u32 = 7;
const GLSL_FLOOR: u32 = 8;
const GLSL_CEIL: u32 = 9;
const GLSL_FRACT: u32 = 10;
const GLSL_SIN: u32 = 13;
const GLSL_COS: u32 = 14;
pub(super) const GLSL_ATAN2: u32 = 25;
const GLSL_POW: u32 = 26;
const GLSL_EXP: u32 = 27;
const GLSL_LOG: u32 = 28;
const GLSL_SQRT: u32 = 31;
const GLSL_INV_SQRT: u32 = 32;
const GLSL_F_MIN: u32 = 37;
const GLSL_U_MIN: u32 = 38;
const GLSL_S_MIN: u32 = 39;
const GLSL_F_MAX: u32 = 40;
const GLSL_U_MAX: u32 = 41;
const GLSL_S_MAX: u32 = 42;
const GLSL_F_CLAMP: u32 = 43;
const GLSL_U_CLAMP: u32 = 44;
const GLSL_S_CLAMP: u32 = 45;
const GLSL_F_MIX: u32 = 46;
const GLSL_LENGTH: u32 = 66;
const GLSL_NORMALIZE: u32 = 69;

fn spv_tex_scalar(ty: &Type) -> Scalar {
    // `spv/mod.rs` only emits typed `Image2dSampled(Scalar)`; storage images stay float.
    match ty {
        Type::Texture2d(s) => spv_sampled_scalar(*s),
        _ => Scalar::F32,
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn emit_call(
        &mut self,
        callee: &str,
        template_args: &[TemplateArg],
        args: &[Expr],
    ) -> Result<Val, WgslError> {
        // Struct constructor
        if let Some(sl) = self.b.module.struct_layout(callee).cloned() {
            if args.is_empty() {
                return self.zero_value(&Type::Struct(callee.to_owned()));
            }
            if args.len() != sl.fields.len() {
                return Err(WgslError::msg(format!(
                    "SPIR-V: struct '{callee}' expects {} fields, got {}",
                    sl.fields.len(),
                    args.len()
                )));
            }
            let mut vals = Vec::with_capacity(args.len());
            for (a, fl) in args.iter().zip(&sl.fields) {
                let v = self.emit_expr(a, Some(&fl.ty))?;
                vals.push(self.coerce(v, &fl.ty)?.id);
            }
            let st_id = self.b.intern_type(SpvType::Struct { name: callee.to_owned(), mode: StructLayoutMode::Plain })?;
            let id = self.b.alloc_id();
            let mut w = vec![st_id, id];
            w.extend_from_slice(&vals);
            push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
            return Ok(Val { id, ty: Type::Struct(callee.to_owned()) });
        }

        // Scalar constructors & casts: f32/f16/u32/i32/bool (0-arg zero or 1-arg cast)
        if matches!(callee, "f32" | "f16" | "u32" | "i32" | "bool") && args.len() <= 1 {
            let target = match callee {
                "f32" | "f16" => Type::Scalar(Scalar::F32),
                "u32" => Type::Scalar(Scalar::U32),
                "i32" => Type::Scalar(Scalar::I32),
                _ => Type::Scalar(Scalar::Bool),
            };
            if args.is_empty() {
                return self.zero_value(&target);
            }
            let v = self.emit_expr(&args[0], Some(&target))?;
            return self.convert_value(v, &target);
        }

        // Vector constructors: vec2/vec3/vec4 / vec2f / vec2u / vec2i ...
        if let Some((n, scalar_opt)) = parse_vec_ctor(callee, template_args, self.b.module) {
            if args.is_empty() {
                return self.zero_value(&Type::Vec(n, scalar_opt.unwrap_or(Scalar::F32)));
            }
            let mut evals = Vec::with_capacity(args.len());
            let hint = scalar_opt.map(Type::Scalar);
            for a in args {
                evals.push(self.emit_expr(a, hint.as_ref())?);
            }
            let s = scalar_opt.unwrap_or_else(|| {
                evals.first().map_or(Scalar::F32, |v| scalar_of(&v.ty))
            });
            let target = Type::Vec(n, s);
            let target_id = self.b.intern_type(self.b.spv_type_for(&target, false)?)?;
            // Single vector conversion: vec2<f32>(vec2<u32>)
            if evals.len() == 1 && matches!(evals[0].ty, Type::Vec(m, _) if m == n) {
                return self.convert_value(evals.pop().unwrap(), &target);
            }
            // Single scalar splat: vec3<f32>(0.0)
            if evals.len() == 1 && matches!(evals[0].ty, Type::Scalar(_)) {
                let sv = self.convert_value(evals.pop().unwrap(), &Type::Scalar(s))?;
                let id = self.b.alloc_id();
                let mut w = vec![target_id, id];
                for _ in 0..n {
                    w.push(sv.id);
                }
                push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
                return Ok(Val { id, ty: target });
            }
            let mut comps = Vec::with_capacity(n as usize);
            for v in evals {
                match v.ty {
                    Type::Scalar(_) => comps.push(self.convert_value(v, &Type::Scalar(s))?.id),
                    Type::Vec(m, vs) => {
                        let cv = if vs == s { v } else { self.convert_value(v, &Type::Vec(m, s))? };
                        comps.push(cv.id);
                    }
                    _ => comps.push(v.id),
                }
            }
            let id = self.b.alloc_id();
            let mut w = vec![target_id, id];
            w.extend_from_slice(&comps);
            push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
            return Ok(Val { id, ty: target });
        }

        // Matrix constructors (including aliases): matCxR / matCxRf / matCxRh
        if let Some(mat_val) = self.try_emit_mat_ctor(callee, args)? {
            return Ok(mat_val);
        }

        // Fixed array constructor: array(a, b, c) / array<T, N>(...) / array<T, N>()
        if callee == "array" {
            let elem_hint = match template_args.first() {
                Some(TemplateArg::Type(t)) => Some(resolve_ast_type(self.b.module, t)?),
                _ => None,
            };
            let tpl_len = matrix::resolve_array_len(self.b.module, template_args.get(1))?;
            if args.is_empty() {
                let (Some(elem_ty), Some(n)) = (elem_hint, tpl_len) else {
                    return Err(WgslError::msg(
                        "SPIR-V: zero-value array constructor requires element type and length",
                    ));
                };
                return self.zero_value(&Type::Array { elem: Box::new(elem_ty), len: Some(n), stride: 0 });
            }
            if let Some(n) = tpl_len && args.len() != n as usize {
                return Err(WgslError::msg(format!(
                    "SPIR-V: array constructor expects {n} elements, got {}",
                    args.len()
                )));
            }
            if args.len() > layout::MAX_COMPOSITE_CONSTITUENTS as usize {
                return Err(WgslError::msg(format!(
                    "SPIR-V: array constructor with {} elements exceeds OpCompositeConstruct limit",
                    args.len()
                )));
            }
            let mut elems = Vec::with_capacity(args.len());
            for a in args {
                elems.push(self.emit_expr(a, elem_hint.as_ref())?);
            }
            let elem_ty = elem_hint.unwrap_or_else(|| {
                elems.first().map_or(Type::Scalar(Scalar::F32), |v| v.ty.clone())
            });
            let arr_ty = Type::Array { elem: Box::new(elem_ty.clone()), len: Some(elems.len() as u32), stride: 0 };
            let arr_id = self.b.intern_type(self.b.spv_type_for(&arr_ty, false)?)?;
            let id = self.b.alloc_id();
            let mut w = vec![arr_id, id];
            for e in elems {
                w.push(self.coerce(e, &elem_ty)?.id);
            }
            push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
            return Ok(Val { id, ty: arr_ty });
        }

        // Bitcast
        if callee == "bitcast" && args.len() == 1 {
            let target = match template_args.first() {
                Some(TemplateArg::Type(t)) => resolve_ast_type(self.b.module, t)?,
                _ => Type::Scalar(Scalar::F32),
            };
            let v = self.emit_expr(&args[0], None)?;
            let tid = self.b.intern_type(self.b.spv_type_for(&target, false)?)?;
            let id = self.b.alloc_id();
            push_inst(&mut self.body, OP_BITCAST, &[tid, id, v.id]);
            return Ok(Val { id, ty: target });
        }

        // Builtin texture & math functions
        match callee {
            "textureSample" if args.len() >= 3 => {
                let img = self.emit_expr(&args[0], None)?;
                let smp = self.emit_expr(&args[1], None)?;
                let uv = self.emit_expr(&args[2], Some(&Type::Vec(2, Scalar::F32)))?;
                let (si_ty, si) = (self.b.intern_type(SpvType::SampledImage2d(spv_tex_scalar(&img.ty)))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_SAMPLED_IMAGE, &[si_ty, si, img.id, smp.id]);
                let (out_id_ty, id) = (self.b.intern_type(SpvType::Vec(4, Scalar::F32))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_IMAGE_SAMPLE_IMPLICIT_LOD, &[out_id_ty, id, si, uv.id]);
                return Ok(Val { id, ty: Type::Vec(4, Scalar::F32) });
            }
            "textureSampleLevel" if args.len() >= 4 => {
                let img = self.emit_expr(&args[0], None)?;
                let smp = self.emit_expr(&args[1], None)?;
                let uv = self.emit_expr(&args[2], Some(&Type::Vec(2, Scalar::F32)))?;
                let lod = self.emit_expr(&args[3], Some(&Type::Scalar(Scalar::F32)))?;
                let (si_ty, si) = (self.b.intern_type(SpvType::SampledImage2d(spv_tex_scalar(&img.ty)))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_SAMPLED_IMAGE, &[si_ty, si, img.id, smp.id]);
                let (out_id_ty, id) = (self.b.intern_type(SpvType::Vec(4, Scalar::F32))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_IMAGE_SAMPLE_EXPLICIT_LOD, &[out_id_ty, id, si, uv.id, 2, lod.id]);
                return Ok(Val { id, ty: Type::Vec(4, Scalar::F32) });
            }
            "textureLoad" if args.len() >= 3 => {
                let img = self.emit_expr(&args[0], None)?;
                let coord = self.emit_expr(&args[1], Some(&Type::Vec(2, Scalar::I32)))?;
                let lod = self.emit_expr(&args[2], Some(&Type::Scalar(Scalar::I32)))?;
                let scalar = spv_tex_scalar(&img.ty);
                let (out_id_ty, id) = (self.b.intern_type(SpvType::Vec(4, scalar))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_IMAGE_FETCH, &[out_id_ty, id, img.id, coord.id, 2, lod.id]);
                return Ok(Val { id, ty: Type::Vec(4, scalar) });
            }
            "textureGather" if args.len() == 4 => {
                let comp = self.emit_expr(&args[0], Some(&Type::Scalar(Scalar::I32)))?;
                let img = self.emit_expr(&args[1], None)?;
                let Type::Texture2d(s) = img.ty else {
                    return Err(WgslError::msg("SPIR-V: textureGather only supports texture_2d"));
                };
                let smp = self.emit_expr(&args[2], None)?;
                let uv = self.emit_expr(&args[3], Some(&Type::Vec(2, Scalar::F32)))?;
                let scalar = spv_sampled_scalar(s);
                let (si_ty, si) = (self.b.intern_type(SpvType::SampledImage2d(scalar))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_SAMPLED_IMAGE, &[si_ty, si, img.id, smp.id]);
                let (out_id_ty, id) = (self.b.intern_type(SpvType::Vec(4, scalar))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_IMAGE_GATHER, &[out_id_ty, id, si, uv.id, comp.id]);
                return Ok(Val { id, ty: Type::Vec(4, scalar) });
            }
            "textureStore" if args.len() >= 3 => {
                let img = self.emit_expr(&args[0], None)?;
                let coord = self.emit_expr(&args[1], Some(&Type::Vec(2, Scalar::I32)))?;
                let val = self.emit_expr(&args[2], Some(&Type::Vec(4, Scalar::F32)))?;
                push_inst(&mut self.body, OP_IMAGE_WRITE, &[img.id, coord.id, val.id]);
                return Ok(Val { id: 0, ty: Type::Void });
            }
            "textureDimensions" if !args.is_empty() => {
                self.b.need_image_query = true;
                let img = self.emit_expr(&args[0], None)?;
                let out_ty = Type::Vec(2, Scalar::U32);
                let out_id_ty = self.b.intern_type(SpvType::Vec(2, Scalar::U32))?;
                let id = self.b.alloc_id();
                if matches!(img.ty, Type::TextureStorage2d { .. }) {
                    push_inst(&mut self.body, OP_IMAGE_QUERY_SIZE, &[out_id_ty, id, img.id]);
                } else {
                    let lod_id = if let Some(level_expr) = args.get(1) {
                        let lv = self.emit_expr(level_expr, Some(&Type::Scalar(Scalar::I32)))?;
                        self.coerce(lv, &Type::Scalar(Scalar::I32))?.id
                    } else {
                        self.b.intern_const_i32(0)?
                    };
                    push_inst(&mut self.body, OP_IMAGE_QUERY_SIZE_LOD, &[out_id_ty, id, img.id, lod_id]);
                }
                return Ok(Val { id, ty: out_ty });
            }
            "select" if args.len() == 3 => {
                let f = self.emit_expr(&args[0], None)?;
                let t = self.emit_expr(&args[1], Some(&f.ty))?;
                let t = self.coerce(t, &f.ty)?;
                let mut c = self.emit_expr(&args[2], Some(&Type::Scalar(Scalar::Bool)))?;
                if let Type::Vec(n, _) = f.ty
                    && c.ty == Type::Scalar(Scalar::Bool)
                {
                    let bvec_id = self.b.intern_type(SpvType::Vec(n, Scalar::Bool))?;
                    let cid = self.b.alloc_id();
                    let mut w = vec![bvec_id, cid];
                    for _ in 0..n { w.push(c.id); }
                    push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
                    c = Val { id: cid, ty: Type::Vec(n, Scalar::Bool) };
                }
                let res_id_ty = self.b.intern_type(self.b.spv_type_for(&f.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_SELECT, &[res_id_ty, id, c.id, t.id, f.id]);
                return Ok(Val { id, ty: f.ty });
            }
            "any" | "all" if args.len() == 1 => {
                let v = self.emit_expr(&args[0], None)?;
                let bool_ty = self.b.intern_type(SpvType::Bool)?;
                let id = self.b.alloc_id();
                let op = if callee == "any" { OP_ANY } else { OP_ALL };
                push_inst(&mut self.body, op, &[bool_ty, id, v.id]);
                return Ok(Val { id, ty: Type::Scalar(Scalar::Bool) });
            }
            "dot" if args.len() == 2 => {
                let a = self.emit_expr(&args[0], None)?;
                let b = self.emit_expr(&args[1], Some(&a.ty))?;
                let f32_ty = self.b.intern_type(SpvType::F32)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_DOT, &[f32_ty, id, a.id, b.id]);
                return Ok(Val { id, ty: Type::Scalar(Scalar::F32) });
            }
            "transpose" if args.len() == 1 => return self.emit_transpose(&args[0]),
            "determinant" if args.len() == 1 => return self.emit_determinant(&args[0]),
            "length" if args.len() == 1 => {
                let a = self.emit_expr(&args[0], None)?;
                let f32_ty = self.b.intern_type(SpvType::F32)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_EXT_INST, &[f32_ty, id, self.b.glsl_ext_id, GLSL_LENGTH, a.id]);
                return Ok(Val { id, ty: Type::Scalar(Scalar::F32) });
            }
            "abs" | "sign" | "floor" | "ceil" | "fract" | "sin" | "cos" | "exp" | "log" | "sqrt"
            | "inverseSqrt" | "normalize" if args.len() == 1 => {
                let a = self.emit_expr(&args[0], None)?;
                let inst = match callee {
                    "abs" => if is_float(&a.ty) { GLSL_F_ABS } else { GLSL_S_ABS },
                    "sign" => match scalar_of(&a.ty) {
                        Scalar::F32 | Scalar::F16 => GLSL_F_SIGN,
                        Scalar::I32 => GLSL_S_SIGN,
                        other => {
                            return Err(WgslError::msg(format!(
                                "SPIR-V: sign() requires float or signed integer operand, got {other:?}"
                            )));
                        }
                    },
                    "floor" => GLSL_FLOOR,
                    "ceil" => GLSL_CEIL,
                    "fract" => GLSL_FRACT,
                    "sin" => GLSL_SIN,
                    "cos" => GLSL_COS,
                    "exp" => GLSL_EXP,
                    "log" => GLSL_LOG,
                    "sqrt" => GLSL_SQRT,
                    "inverseSqrt" => GLSL_INV_SQRT,
                    _ => GLSL_NORMALIZE,
                };
                let tid = self.b.intern_type(self.b.spv_type_for(&a.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_EXT_INST, &[tid, id, self.b.glsl_ext_id, inst, a.id]);
                return Ok(Val { id, ty: a.ty });
            }
            "min" | "max" if args.len() == 2 => {
                let a = self.emit_expr(&args[0], None)?;
                let b = self.emit_expr(&args[1], Some(&a.ty))?;
                let (a, b) = self.match_vec_pair(a, b)?;
                let inst = match (callee, scalar_of(&a.ty)) {
                    ("min", Scalar::F32) => GLSL_F_MIN,
                    ("min", Scalar::U32) => GLSL_U_MIN,
                    ("min", _) => GLSL_S_MIN,
                    ("max", Scalar::F32) => GLSL_F_MAX,
                    ("max", Scalar::U32) => GLSL_U_MAX,
                    _ => GLSL_S_MAX,
                };
                let tid = self.b.intern_type(self.b.spv_type_for(&a.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_EXT_INST, &[tid, id, self.b.glsl_ext_id, inst, a.id, b.id]);
                return Ok(Val { id, ty: a.ty });
            }
            "pow" | "atan2" if args.len() == 2 => {
                let f32_ty = Type::Scalar(Scalar::F32);
                let a = self.emit_expr(&args[0], Some(&f32_ty))?;
                let b_hint = match a.ty {
                    Type::Vec(n, _) => Type::Vec(n, Scalar::F32),
                    _ => f32_ty.clone(),
                };
                let b = self.emit_expr(&args[1], Some(&b_hint))?;
                let target = match (&a.ty, &b.ty) {
                    (Type::Vec(n, _), _) | (_, Type::Vec(n, _)) => Type::Vec(*n, Scalar::F32),
                    _ => f32_ty,
                };
                let a = self.splat_or_coerce(a, &target)?;
                let b = self.splat_or_coerce(b, &target)?;
                let inst = if callee == "atan2" { GLSL_ATAN2 } else { GLSL_POW };
                let tid = self.b.intern_type(self.b.spv_type_for(&target, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_EXT_INST, &[tid, id, self.b.glsl_ext_id, inst, a.id, b.id]);
                return Ok(Val { id, ty: target });
            }
            "clamp" | "mix" if args.len() == 3 => {
                let a = self.emit_expr(&args[0], None)?;
                let b = self.emit_expr(&args[1], Some(&a.ty))?;
                let c = self.emit_expr(&args[2], Some(&a.ty))?;
                let target_ty = a.ty.clone();
                let b = self.splat_or_coerce(b, &target_ty)?;
                let c = self.splat_or_coerce(c, &target_ty)?;
                let inst = match (callee, scalar_of(&target_ty)) {
                    ("clamp", Scalar::F32) => GLSL_F_CLAMP,
                    ("clamp", Scalar::U32) => GLSL_U_CLAMP,
                    ("clamp", _) => GLSL_S_CLAMP,
                    _ => GLSL_F_MIX,
                };
                let tid = self.b.intern_type(self.b.spv_type_for(&target_ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_EXT_INST, &[tid, id, self.b.glsl_ext_id, inst, a.id, b.id, c.id]);
                return Ok(Val { id, ty: target_ty });
            }
            _ => {}
        }

        // User-defined helper function call
        if let Some((fn_id, ret_ty, param_tys)) = self.b.helper_fns.get(callee).cloned() {
            let mut arg_ids = Vec::with_capacity(args.len());
            for (a, pt) in args.iter().zip(&param_tys) {
                if is_handle_type(pt) {
                    arg_ids.push(self.emit_handle_ptr(a)?);
                } else {
                    let v = self.emit_expr(a, Some(pt))?;
                    arg_ids.push(self.coerce(v, pt)?.id);
                }
            }
            let rty_id = self.b.intern_type(self.b.spv_type_for(&ret_ty, false)?)?;
            let id = self.b.alloc_id();
            let mut w = vec![rty_id, id, fn_id];
            w.extend_from_slice(&arg_ids);
            push_inst(&mut self.body, OP_FUNCTION_CALL, &w);
            return Ok(Val { id, ty: ret_ty });
        }

        Err(WgslError::msg(format!("SPIR-V: unsupported call '{callee}'")))
    }

    pub(super) fn emit_binary_vals(&mut self, op: BinOp, l: Val, r: Val) -> Result<Val, WgslError> {
        if matches!(l.ty, Type::Mat(..)) || matches!(r.ty, Type::Mat(..)) {
            return self.emit_matrix_binary(op, l, r);
        }
        let (l, r) = self.match_vec_pair(l, r)?;
        let s = scalar_of(&l.ty);
        let is_cmp = matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
        let res_ty = if is_cmp {
            match l.ty {
                Type::Vec(n, _) => Type::Vec(n, Scalar::Bool),
                _ => Type::Scalar(Scalar::Bool),
            }
        } else {
            l.ty.clone()
        };
        let spv_op = match (op, s) {
            (BinOp::Add, Scalar::F32) => OP_F_ADD,
            (BinOp::Add, _) => OP_I_ADD,
            (BinOp::Sub, Scalar::F32) => OP_F_SUB,
            (BinOp::Sub, _) => OP_I_SUB,
            (BinOp::Mul, Scalar::F32) => OP_F_MUL,
            (BinOp::Mul, _) => OP_I_MUL,
            (BinOp::Div, Scalar::F32) => OP_F_DIV,
            (BinOp::Div, Scalar::U32) => OP_U_DIV,
            (BinOp::Div, _) => OP_S_DIV,
            (BinOp::Mod, Scalar::F32) => OP_F_REM,
            (BinOp::Mod, Scalar::U32) => OP_U_MOD,
            (BinOp::Mod, _) => OP_S_REM,
            (BinOp::BitAnd, _) => OP_BITWISE_AND,
            (BinOp::BitOr, _) => OP_BITWISE_OR,
            (BinOp::BitXor, _) => OP_BITWISE_XOR,
            (BinOp::Shl, _) => OP_SHIFT_LEFT_LOGICAL,
            (BinOp::Shr, Scalar::U32) => OP_SHIFT_RIGHT_LOGICAL,
            (BinOp::Shr, _) => OP_SHIFT_RIGHT_ARITHMETIC,
            (BinOp::LogAnd, _) => OP_LOGICAL_AND,
            (BinOp::LogOr, _) => OP_LOGICAL_OR,
            (BinOp::Eq, Scalar::F32) => OP_F_ORD_EQUAL,
            (BinOp::Eq, _) => OP_I_EQUAL,
            (BinOp::Ne, Scalar::F32) => OP_F_UNORD_NOT_EQUAL,
            (BinOp::Ne, _) => OP_I_NOT_EQUAL,
            (BinOp::Lt, Scalar::F32) => OP_F_ORD_LESS_THAN,
            (BinOp::Lt, Scalar::U32) => OP_U_LESS_THAN,
            (BinOp::Lt, _) => OP_S_LESS_THAN,
            (BinOp::Le, Scalar::F32) => OP_F_ORD_LESS_THAN_EQUAL,
            (BinOp::Le, Scalar::U32) => OP_U_LESS_THAN_EQUAL,
            (BinOp::Le, _) => OP_S_LESS_THAN_EQUAL,
            (BinOp::Gt, Scalar::F32) => OP_F_ORD_GREATER_THAN,
            (BinOp::Gt, Scalar::U32) => OP_U_GREATER_THAN,
            (BinOp::Gt, _) => OP_S_GREATER_THAN,
            (BinOp::Ge, Scalar::F32) => OP_F_ORD_GREATER_THAN_EQUAL,
            (BinOp::Ge, Scalar::U32) => OP_U_GREATER_THAN_EQUAL,
            (BinOp::Ge, _) => OP_S_GREATER_THAN_EQUAL,
        };
        let res_ty_id = self.b.intern_type(self.b.spv_type_for(&res_ty, false)?)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, spv_op, &[res_ty_id, id, l.id, r.id]);
        Ok(Val { id, ty: res_ty })
    }

    pub(super) fn match_vec_pair(&mut self, l: Val, r: Val) -> Result<(Val, Val), WgslError> {
        match (&l.ty, &r.ty) {
            (Type::Vec(n, ls), Type::Scalar(_)) => {
                let target = Type::Vec(*n, *ls);
                let r = self.splat_or_coerce(r, &target)?;
                Ok((l, r))
            }
            (Type::Scalar(_), Type::Vec(n, rs)) => {
                let target = Type::Vec(*n, *rs);
                let l = self.splat_or_coerce(l, &target)?;
                Ok((l, r))
            }
            _ => {
                let r = self.coerce(r, &l.ty)?;
                Ok((l, r))
            }
        }
    }

    pub(super) fn splat_or_coerce(&mut self, v: Val, target: &Type) -> Result<Val, WgslError> {
        if let Type::Vec(n, ts) = *target
            && matches!(v.ty, Type::Scalar(_))
        {
            let sv = self.convert_value(v, &Type::Scalar(ts))?;
            let tid = self.b.intern_type(SpvType::Vec(n, ts))?;
            let id = self.b.alloc_id();
            let mut w = vec![tid, id];
            for _ in 0..n { w.push(sv.id); }
            push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
            return Ok(Val { id, ty: target.clone() });
        }
        self.coerce(v, target)
    }

    pub(super) fn coerce(&mut self, v: Val, target: &Type) -> Result<Val, WgslError> {
        if &v.ty == target {
            return Ok(v);
        }
        self.convert_value(v, target)
    }

    pub(super) fn convert_value(&mut self, v: Val, target: &Type) -> Result<Val, WgslError> {
        if &v.ty == target {
            return Ok(v);
        }
        let from_s = match scalar_of(&v.ty) { Scalar::F16 => Scalar::F32, s => s };
        let to_s = match scalar_of(target) { Scalar::F16 => Scalar::F32, s => s };
        let op = match (from_s, to_s) {
            (Scalar::Bool, Scalar::F32 | Scalar::U32 | Scalar::I32)
            | (Scalar::F32 | Scalar::U32 | Scalar::I32, Scalar::Bool) => {
                return self.convert_bool_value(v, target, from_s, to_s);
            }
            (Scalar::F32, Scalar::U32) => OP_CONVERT_F_TO_U,
            (Scalar::F32, Scalar::I32) => OP_CONVERT_F_TO_S,
            (Scalar::U32, Scalar::F32) => OP_CONVERT_U_TO_F,
            (Scalar::I32, Scalar::F32) => OP_CONVERT_S_TO_F,
            (Scalar::I32, Scalar::U32) | (Scalar::U32, Scalar::I32) => OP_BITCAST,
            _ if matches!((&v.ty, target), (Type::Scalar(Scalar::F16), Type::Scalar(Scalar::F32))) => {
                return Ok(Val { id: v.id, ty: Type::Scalar(Scalar::F32) });
            }
            _ => return Ok(v),
        };
        let tid = self.b.intern_type(self.b.spv_type_for(target, false)?)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, op, &[tid, id, v.id]);
        Ok(Val { id, ty: target.clone() })
    }

    pub(super) fn zero_value(&mut self, ty: &Type) -> Result<Val, WgslError> {
        match ty {
            Type::Scalar(Scalar::F32 | Scalar::F16) => {
                Ok(Val { id: self.b.intern_const_f32(0.0)?, ty: Type::Scalar(Scalar::F32) })
            }
            Type::Scalar(Scalar::U32) => Ok(Val { id: self.b.intern_const_u32(0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::I32) => Ok(Val { id: self.b.intern_const_i32(0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::Bool) => Ok(Val { id: self.b.intern_const_bool(false)?, ty: ty.clone() }),
            Type::Vec(n, s) => {
                let s = if *s == Scalar::F16 { Scalar::F32 } else { *s };
                let z = self.zero_value(&Type::Scalar(s))?;
                let tid = self.b.intern_type(SpvType::Vec(*n, s))?;
                let id = self.b.alloc_id();
                let mut w = vec![tid, id];
                for _ in 0..*n { w.push(z.id); }
                push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
                Ok(Val { id, ty: Type::Vec(*n, s) })
            }
            Type::Mat(c, r, _) => {
                let col = self.zero_value(&Type::Vec(*r, Scalar::F32))?;
                let tid = self.b.intern_type(SpvType::Mat(*c, *r, Scalar::F32))?;
                let id = self.b.alloc_id();
                let mut w = vec![tid, id];
                for _ in 0..*c { w.push(col.id); }
                push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
                Ok(Val { id, ty: Type::Mat(*c, *r, Scalar::F32) })
            }
            Type::Struct(_) | Type::Array { len: Some(_), .. } => self.zero_composite_null(ty),
            _ => Err(WgslError::msg(format!("SPIR-V: cannot zero-init {ty:?}"))),
        }
    }

    pub(super) fn emit_handle_ptr(&self, expr: &Expr) -> Result<u32, WgslError> {
        if let Expr::Ident(name) = expr {
            if let Some(LocalSlot::HandlePtr { ptr_id, .. }) = self.locals.get(name) {
                return Ok(*ptr_id);
            }
            if let Some(g) = self.b.globals.get(name) {
                return Ok(g.var_id);
            }
        }
        Err(WgslError::msg("SPIR-V: texture/sampler argument must be a resource variable or parameter"))
    }

    pub(super) fn load_from_ptr(&mut self, ptr_id: u32, ty: &Type, sc: u32) -> Result<Val, WgslError> {
        if sc == SC_UNIFORM && let Type::Mat(c, 2, _) = *ty {
            return self.load_split_uniform_mat(ptr_id, 0, c);
        }
        let is_block = matches!(sc, SC_UNIFORM | SC_STORAGE_BUFFER | SC_PUSH_CONSTANT);
        if is_block && let Type::Array { elem, len, .. } = ty {
            let n = len.ok_or_else(|| {
                WgslError::msg("SPIR-V: cannot load runtime-sized array by value")
            })?;
            return self.load_block_array(ptr_id, elem, n, sc);
        }
        if is_block && let Type::Struct(sn) = ty {
            let sl = self.b.module.struct_layout_for(sn, sc == SC_UNIFORM).cloned()
                .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
            let mut field_vals = Vec::with_capacity(sl.fields.len());
            let mut spv_idx = 0u32;
            for fl in &sl.fields {
                if sc == SC_UNIFORM && let Type::Mat(c, 2, _) = fl.ty {
                    field_vals.push(self.load_split_uniform_mat(ptr_id, spv_idx, c)?.id);
                    spv_idx += u32::from(c);
                } else {
                    let idx_id = self.b.intern_const_i32(spv_idx as i32)?;
                    let fspv = self.b.spv_type_for_sc(&fl.ty, sc)?;
                    let fptr_ty = self.b.intern_type(SpvType::Ptr(sc, Box::new(fspv)))?;
                    let ac = self.b.alloc_id();
                    push_inst(&mut self.body, OP_ACCESS_CHAIN, &[fptr_ty, ac, ptr_id, idx_id]);
                    field_vals.push(self.load_from_ptr(ac, &fl.ty, sc)?.id);
                    spv_idx += 1;
                }
            }
            let plain_st = self.b.intern_type(SpvType::Struct {
                name: sn.clone(),
                mode: StructLayoutMode::Plain,
            })?;
            let id = self.b.alloc_id();
            let mut w = vec![plain_st, id];
            w.extend_from_slice(&field_vals);
            push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
            return Ok(Val { id, ty: ty.clone() });
        }
        let spv_ty = self.b.intern_type(self.b.spv_type_for(ty, false)?)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_LOAD, &[spv_ty, id, ptr_id]);
        Ok(Val { id, ty: ty.clone() })
    }
}

pub(super) fn is_handle_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Texture2d(_)
            | Type::Texture3d(_)
            | Type::Texture2dArray(_)
            | Type::TextureCube(_)
            | Type::TextureDepth2d
            | Type::TextureStorage2d { .. }
            | Type::Sampler
            | Type::SamplerComparison
    )
}
pub(super) fn scalar_of(ty: &Type) -> Scalar {
    match ty {
        Type::Scalar(s) | Type::Vec(_, s) | Type::Mat(_, _, s) | Type::Atomic(s) => *s,
        _ => Scalar::F32,
    }
}

pub(super) fn is_float(ty: &Type) -> bool {
    matches!(scalar_of(ty), Scalar::F32 | Scalar::F16)
}

pub(super) fn parse_vec_ctor(
    callee: &str,
    template_args: &[TemplateArg],
    module: &ValidatedModule,
) -> Option<(u8, Option<Scalar>)> {
    match callee {
        "vec2f" | "vec2h" => Some((2, Some(Scalar::F32))),
        "vec3f" | "vec3h" => Some((3, Some(Scalar::F32))),
        "vec4f" | "vec4h" => Some((4, Some(Scalar::F32))),
        "vec2u" => Some((2, Some(Scalar::U32))),
        "vec3u" => Some((3, Some(Scalar::U32))),
        "vec4u" => Some((4, Some(Scalar::U32))),
        "vec2i" => Some((2, Some(Scalar::I32))),
        "vec3i" => Some((3, Some(Scalar::I32))),
        "vec4i" => Some((4, Some(Scalar::I32))),
        "vec2" | "vec3" | "vec4" => {
            let n = callee.as_bytes()[3] - b'0';
            let s = match template_args.first() {
                Some(TemplateArg::Type(t)) => match resolve_ast_type(module, t).ok()? {
                    Type::Scalar(s) => Some(s),
                    _ => None,
                },
                _ => None,
            };
            Some((n, s))
        }
        _ => None,
    }

}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn emit_lvalue(&mut self, expr: &Expr) -> Result<(u32, Type), WgslError> {
        match expr {
            Expr::Ident(name) => {
                if let Some(slot) = self.locals.get(name) {
                    return match slot {
                        LocalSlot::Var { ptr_id, ty } => Ok((*ptr_id, ty.clone())),
                        _ => Err(WgslError::msg(format!("SPIR-V: cannot assign to '{name}'"))),
                    };
                }
                if let Some(g) = self.b.globals.get(name).cloned() {
                    if g.wrapped_block {
                        if g.storage_class == SC_UNIFORM && matches!(g.ty, Type::Mat(_, 2, _)) {
                            return Err(WgslError::msg("SPIR-V: split uniform matCx2 is not addressable"));
                        }
                        let zero = self.b.intern_const_u32(0)?;
                        let inner_spv = self.b.spv_type_for_sc(&g.ty, g.storage_class)?;
                        let ptr_ty = self.b.intern_type(SpvType::Ptr(g.storage_class, Box::new(inner_spv)))?;
                        let ac = self.b.alloc_id();
                        push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, g.var_id, zero]);
                        return Ok((ac, g.ty));
                    }
                    return Ok((g.var_id, g.ty));
                }
                Err(WgslError::msg(format!("SPIR-V: cannot assign to '{name}'")))
            }
            Expr::Member { base, field } => {
                let (base_ptr, base_ty) = self.emit_lvalue(base)?;
                let sc = self.lvalue_storage_class(base);
                if let Type::Struct(sn) = &base_ty {
                    let sl = self.b.module.struct_layout_for(sn, sc == SC_UNIFORM).cloned()
                        .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
                    let (idx, fl) = sl.fields.iter().enumerate()
                        .find(|(_, f)| f.name == *field)
                        .ok_or_else(|| WgslError::msg(format!("unknown field '{sn}.{field}'")))?;
                    if sc == SC_UNIFORM && matches!(fl.ty, Type::Mat(_, 2, _)) {
                        return Err(WgslError::msg("SPIR-V: split uniform matCx2 is not addressable"));
                    }
                    let spv_idx = matrix::spv_struct_member_index(&sl, idx, sc == SC_UNIFORM);
                    let idx_id = self.b.intern_const_i32(spv_idx as i32)?;
                    let fspv = self.b.spv_type_for_sc(&fl.ty, sc)?;
                    let ptr_ty = self.b.intern_type(SpvType::Ptr(sc, Box::new(fspv)))?;
                    let ac = self.b.alloc_id();
                    push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, base_ptr, idx_id]);
                    return Ok((ac, fl.ty.clone()));
                }
                Err(WgslError::msg(format!("SPIR-V: member lvalue on {base_ty:?}")))
            }
            Expr::Index { base, index } => {
                let (base_ptr, base_ty) = self.emit_lvalue(base)?;
                let sc = self.lvalue_storage_class(base);
                if sc == SC_UNIFORM && matches!(base_ty, Type::Mat(_, 2, _)) {
                    return Err(WgslError::msg("SPIR-V: split uniform matCx2 column uses value indexing"));
                }
                let idx = self.emit_expr(index, Some(&Type::Scalar(Scalar::U32)))?;
                let elem_ty = match &base_ty {
                    Type::Array { elem, .. } => (**elem).clone(),
                    Type::Vec(_, s) => Type::Scalar(*s),
                    Type::Mat(_, r, s) => Type::Vec(*r, *s),
                    other => return Err(WgslError::msg(format!("SPIR-V: cannot index {other:?}"))),
                };
                let espv = if sc == SC_UNIFORM && let Type::Mat(c, 2, _) = elem_ty {
                    SpvType::UniformMatCols(c)
                } else {
                    self.b.spv_type_for_sc(&elem_ty, sc)?
                };
                let ptr_ty = self.b.intern_type(SpvType::Ptr(sc, Box::new(espv)))?;
                let ac = self.b.alloc_id();
                push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, base_ptr, idx.id]);
                Ok((ac, elem_ty))
            }
            _ => Err(WgslError::msg("SPIR-V: invalid assignment target")),
        }
    }

    pub(super) fn lvalue_storage_class(&self, expr: &Expr) -> u32 {
        match expr {
            Expr::Ident(n) => match self.locals.get(n) {
                Some(LocalSlot::HandlePtr { .. }) => SC_UNIFORM_CONSTANT,
                Some(_) => SC_FUNCTION,
                None => self.b.globals.get(n).map_or(SC_FUNCTION, |g| g.storage_class),
            },
            Expr::Member { base, .. } | Expr::Index { base, .. } => self.lvalue_storage_class(base),
            _ => SC_FUNCTION,
        }
    }
}
