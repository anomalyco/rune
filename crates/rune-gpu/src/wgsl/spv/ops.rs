//! SPIR-V 1.3 scalar widening, binary operators, conversions, `bitcast`, zero values, lvalue
//! access chains, and depth-guarded loads.

#![forbid(unsafe_code)]

use super::{GLSL_PACK_HALF_2X16, GLSL_UNPACK_HALF_2X16};
use crate::wgsl::WgslError;
use crate::wgsl::ast::{BinOp, Expr, Literal, TemplateArg, TypeExpr, UnOp};
use crate::wgsl::check::{Scalar, Type, ValidatedModule};
use crate::wgsl::spv::fn_emit::{FnCtx, LocalSlot};
use crate::wgsl::spv::matrix;
use crate::wgsl::spv::{
    OP_ACCESS_CHAIN, OP_BITCAST, OP_BITWISE_AND, OP_BITWISE_OR, OP_BITWISE_XOR,
    OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_CONVERT_F_TO_S, OP_CONVERT_F_TO_U,
    OP_CONVERT_S_TO_F, OP_CONVERT_U_TO_F, OP_EXT_INST, OP_F_ADD, OP_F_DIV, OP_F_MUL,
    OP_F_ORD_EQUAL, OP_F_ORD_GREATER_THAN, OP_F_ORD_GREATER_THAN_EQUAL, OP_F_ORD_LESS_THAN,
    OP_F_ORD_LESS_THAN_EQUAL, OP_F_REM, OP_F_SUB, OP_F_UNORD_NOT_EQUAL, OP_I_ADD, OP_I_EQUAL,
    OP_I_MUL, OP_I_NOT_EQUAL, OP_I_SUB, OP_LOAD, OP_LOGICAL_AND, OP_LOGICAL_OR, OP_S_DIV,
    OP_S_GREATER_THAN, OP_S_GREATER_THAN_EQUAL, OP_S_LESS_THAN, OP_S_LESS_THAN_EQUAL, OP_S_REM,
    OP_SHIFT_LEFT_LOGICAL, OP_SHIFT_RIGHT_ARITHMETIC, OP_SHIFT_RIGHT_LOGICAL, OP_U_DIV,
    OP_U_GREATER_THAN, OP_U_GREATER_THAN_EQUAL, OP_U_LESS_THAN, OP_U_LESS_THAN_EQUAL, OP_U_MOD,
    OP_VECTOR_SHUFFLE, SC_FUNCTION, SC_PUSH_CONSTANT, SC_STORAGE_BUFFER, SC_UNIFORM,
    SC_UNIFORM_CONSTANT, SpvType, StructLayoutMode, Val, push_inst, resolve_ast_type,
};

pub(super) const OP_LOGICAL_EQUAL: u16 = 164;
pub(super) const OP_LOGICAL_NOT_EQUAL: u16 = 165;
const MAX_LOAD_DEPTH: usize = 64;

/// Widens `Scalar::F16` to `Scalar::F32` for SPIR-V 1.3 emission without `Float16`.
#[inline]
pub(in crate::wgsl::spv) const fn spv_scalar(s: Scalar) -> Scalar {
    if matches!(s, Scalar::F16) { Scalar::F32 } else { s }
}

/// Normalizes widened `f16` scalar, vector, and matrix value types to `f32`.
pub(in crate::wgsl::spv) fn normalize_spv_val_ty(ty: &Type) -> Type {
    match ty {
        Type::Scalar(s) => Type::Scalar(spv_scalar(*s)),
        Type::Vec(n, s) => Type::Vec(*n, spv_scalar(*s)),
        Type::Mat(c, r, s) => Type::Mat(*c, *r, spv_scalar(*s)),
        other => other.clone(),
    }
}

pub(in crate::wgsl::spv) fn scalar_of(ty: &Type) -> Scalar {
    match ty {
        Type::Scalar(s) | Type::Vec(_, s) | Type::Mat(_, _, s) | Type::Atomic(s) => *s,
        _ => Scalar::F32,
    }
}

pub(in crate::wgsl::spv) fn is_float(ty: &Type) -> bool {
    matches!(scalar_of(ty), Scalar::F32 | Scalar::F16)
}

pub(super) fn common_numeric_scalar(tys: &[&Type]) -> Scalar {
    if tys.iter().any(|t| is_float(t)) {
        Scalar::F32
    } else if tys.iter().any(|t| scalar_of(t) == Scalar::U32) {
        Scalar::U32
    } else {
        tys.first().map_or(Scalar::F32, |t| spv_scalar(scalar_of(t)))
    }
}

/// Resolves a WGSL `TypeExpr` while retaining `Scalar::F16` on half scalars/vectors so `bitcast`
/// distinguishes 16-bit half operands from widened `f32` operands.
pub(super) fn resolve_logical_type(
    module: &ValidatedModule,
    expr: &TypeExpr,
) -> Result<Type, WgslError> {
    match expr {
        TypeExpr::Named(n) => {
            if let Some(a) = module.aliases.get(n) {
                return Ok(a.clone());
            }
            match n.as_str() {
                "f16" => Ok(Type::Scalar(Scalar::F16)),
                "vec2h" => Ok(Type::Vec(2, Scalar::F16)),
                "vec3h" => Ok(Type::Vec(3, Scalar::F16)),
                "vec4h" => Ok(Type::Vec(4, Scalar::F16)),
                _ => resolve_ast_type(module, expr),
            }
        }
        TypeExpr::Template { name, args }
            if matches!(name.as_str(), "vec2" | "vec3" | "vec4") =>
        {
            let n = name.as_bytes()[3] - b'0';
            let Some(TemplateArg::Type(t)) = args.first() else {
                return Err(WgslError::msg(format!(
                    "SPIR-V: missing scalar type argument in '{name}'"
                )));
            };
            let Type::Scalar(s) = resolve_logical_type(module, t)? else {
                return Err(WgslError::msg(format!("SPIR-V: expected scalar type in '{name}'")));
            };
            Ok(Type::Vec(n, s))
        }
        _ => resolve_ast_type(module, expr),
    }
}

fn expr_is_f16_scalar_lit(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(Literal::Float(_, Some('h'))) => true,
        Expr::Unary { op: UnOp::Neg, expr } => expr_is_f16_scalar_lit(expr),
        _ => false,
    }
}

fn is_32_bit_numeric(s: Scalar) -> bool {
    matches!(s, Scalar::I32 | Scalar::U32 | Scalar::F32)
}

fn bitcast_32_shape(ty: &Type) -> Option<(u8, Scalar)> {
    match ty {
        Type::Scalar(s) if is_32_bit_numeric(*s) => Some((1, *s)),
        Type::Vec(n, s) if is_32_bit_numeric(*s) => Some((*n, *s)),
        _ => None,
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn emit_ext(&mut self, res_tid: u32, inst: u32, args: &[u32]) -> u32 {
        let id = self.b.alloc_id();
        let mut w = Vec::with_capacity(4 + args.len());
        w.extend_from_slice(&[res_tid, id, self.b.glsl_ext_id, inst]);
        w.extend_from_slice(args);
        push_inst(&mut self.body, OP_EXT_INST, &w);
        id
    }

    pub(super) fn emit_composite(&mut self, tid: u32, elems: &[u32]) -> u32 {
        let id = self.b.alloc_id();
        let mut w = Vec::with_capacity(2 + elems.len());
        w.push(tid);
        w.push(id);
        w.extend_from_slice(elems);
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
        id
    }

    fn emit_bitcast_if_needed(
        &mut self,
        id: u32,
        from: Scalar,
        to: Scalar,
        dst_spv: SpvType,
    ) -> Result<u32, WgslError> {
        if from == to {
            return Ok(id);
        }
        let tid = self.b.intern_type(dst_spv)?;
        let out = self.b.alloc_id();
        push_inst(&mut self.body, OP_BITCAST, &[tid, out, id]);
        Ok(out)
    }

    pub(super) fn emit_bitcast(
        &mut self,
        template_args: &[TemplateArg],
        arg: &Expr,
    ) -> Result<Val, WgslError> {
        let Some(TemplateArg::Type(target_expr)) = template_args.first() else {
            return Err(WgslError::msg("SPIR-V: bitcast requires a target type argument"));
        };
        let target = resolve_logical_type(self.b.module, target_expr)?;
        let v = self.emit_expr(arg, None)?;
        let src_ty = if matches!(v.ty, Type::Scalar(Scalar::F32)) && expr_is_f16_scalar_lit(arg) {
            Type::Scalar(Scalar::F16)
        } else {
            v.ty.clone()
        };
        match (&src_ty, &target) {
            (Type::Scalar(Scalar::F16), Type::Scalar(Scalar::F16)) => {
                return Ok(Val { id: v.id, ty: Type::Scalar(Scalar::F16) });
            }
            (Type::Vec(a, Scalar::F16), Type::Vec(b, Scalar::F16)) if a == b => {
                return Ok(Val { id: v.id, ty: Type::Vec(*a, Scalar::F16) });
            }
            (Type::Vec(2, Scalar::F16), Type::Scalar(dst_s)) if is_32_bit_numeric(*dst_s) => {
                let u32_tid = self.b.intern_type(SpvType::U32)?;
                let packed = self.emit_ext(u32_tid, GLSL_PACK_HALF_2X16, &[v.id]);
                let dst_spv = self.b.spv_type_for(&target, false)?;
                let id = self.emit_bitcast_if_needed(packed, Scalar::U32, *dst_s, dst_spv)?;
                return Ok(Val { id, ty: target });
            }
            (Type::Scalar(src_s), Type::Vec(2, Scalar::F16)) if is_32_bit_numeric(*src_s) => {
                let bits = self.emit_bitcast_if_needed(v.id, *src_s, Scalar::U32, SpvType::U32)?;
                let v2f_tid = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
                let id = self.emit_ext(v2f_tid, GLSL_UNPACK_HALF_2X16, &[bits]);
                return Ok(Val { id, ty: Type::Vec(2, Scalar::F16) });
            }
            (Type::Vec(4, Scalar::F16), Type::Vec(2, dst_s)) if is_32_bit_numeric(*dst_s) => {
                let v2f_tid = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
                let (lo_f, hi_f) = (self.b.alloc_id(), self.b.alloc_id());
                push_inst(&mut self.body, OP_VECTOR_SHUFFLE, &[v2f_tid, lo_f, v.id, v.id, 0, 1]);
                push_inst(&mut self.body, OP_VECTOR_SHUFFLE, &[v2f_tid, hi_f, v.id, v.id, 2, 3]);
                let u32_tid = self.b.intern_type(SpvType::U32)?;
                let lo_u = self.emit_ext(u32_tid, GLSL_PACK_HALF_2X16, &[lo_f]);
                let hi_u = self.emit_ext(u32_tid, GLSL_PACK_HALF_2X16, &[hi_f]);
                let v2u_tid = self.b.intern_type(SpvType::Vec(2, Scalar::U32))?;
                let packed = self.emit_composite(v2u_tid, &[lo_u, hi_u]);
                let id = self.emit_bitcast_if_needed(
                    packed,
                    Scalar::U32,
                    *dst_s,
                    SpvType::Vec(2, *dst_s),
                )?;
                return Ok(Val { id, ty: target });
            }
            (Type::Vec(2, src_s), Type::Vec(4, Scalar::F16)) if is_32_bit_numeric(*src_s) => {
                let bits = self.emit_bitcast_if_needed(
                    v.id,
                    *src_s,
                    Scalar::U32,
                    SpvType::Vec(2, Scalar::U32),
                )?;
                let u32_tid = self.b.intern_type(SpvType::U32)?;
                let (lo_u, hi_u) = (self.b.alloc_id(), self.b.alloc_id());
                push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[u32_tid, lo_u, bits, 0]);
                push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[u32_tid, hi_u, bits, 1]);
                let v2f_tid = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
                let lo_f = self.emit_ext(v2f_tid, GLSL_UNPACK_HALF_2X16, &[lo_u]);
                let hi_f = self.emit_ext(v2f_tid, GLSL_UNPACK_HALF_2X16, &[hi_u]);
                let v4f_tid = self.b.intern_type(SpvType::Vec(4, Scalar::F32))?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_VECTOR_SHUFFLE, &[v4f_tid, id, lo_f, hi_f, 0, 1, 2, 3]);
                return Ok(Val { id, ty: Type::Vec(4, Scalar::F16) });
            }
            _ => {}
        }
        let (Some((src_lanes, src_s)), Some((dst_lanes, dst_s))) =
            (bitcast_32_shape(&src_ty), bitcast_32_shape(&target))
        else {
            return Err(WgslError::msg(format!(
                "SPIR-V: unsupported bitcast from {src_ty:?} to {target:?}"
            )));
        };
        let (src_bits, dst_bits) = (u32::from(src_lanes) * 32, u32::from(dst_lanes) * 32);
        if src_bits != dst_bits {
            return Err(WgslError::msg(format!(
                "SPIR-V: bitcast width mismatch ({src_bits} bits to {dst_bits} bits)"
            )));
        }
        let dst_spv = self.b.spv_type_for(&target, false)?;
        let id = self.emit_bitcast_if_needed(v.id, src_s, dst_s, dst_spv)?;
        Ok(Val { id, ty: target })
    }

    pub(in crate::wgsl::spv) fn emit_binary_vals(
        &mut self,
        op: BinOp,
        l: Val,
        r: Val,
    ) -> Result<Val, WgslError> {
        if matches!(l.ty, Type::Mat(..)) || matches!(r.ty, Type::Mat(..)) {
            return self.emit_matrix_binary(op, l, r);
        }
        let (l, r) = self.match_vec_pair(l, r)?;
        let s = spv_scalar(scalar_of(&l.ty));
        let is_cmp =
            matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
        let res_ty = if is_cmp {
            match l.ty {
                Type::Vec(n, _) => Type::Vec(n, Scalar::Bool),
                _ => Type::Scalar(Scalar::Bool),
            }
        } else {
            normalize_spv_val_ty(&l.ty)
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
            (BinOp::BitAnd | BinOp::LogAnd, Scalar::Bool) => OP_LOGICAL_AND,
            (BinOp::BitOr | BinOp::LogOr, Scalar::Bool) => OP_LOGICAL_OR,
            (BinOp::BitXor, Scalar::Bool) => OP_LOGICAL_NOT_EQUAL,
            (BinOp::BitAnd, _) => OP_BITWISE_AND,
            (BinOp::BitOr, _) => OP_BITWISE_OR,
            (BinOp::BitXor, _) => OP_BITWISE_XOR,
            (BinOp::Shl, _) => OP_SHIFT_LEFT_LOGICAL,
            (BinOp::Shr, Scalar::U32) => OP_SHIFT_RIGHT_LOGICAL,
            (BinOp::Shr, _) => OP_SHIFT_RIGHT_ARITHMETIC,
            (BinOp::LogAnd, _) => OP_LOGICAL_AND,
            (BinOp::LogOr, _) => OP_LOGICAL_OR,
            (BinOp::Eq, Scalar::Bool) => OP_LOGICAL_EQUAL,
            (BinOp::Eq, Scalar::F32) => OP_F_ORD_EQUAL,
            (BinOp::Eq, _) => OP_I_EQUAL,
            (BinOp::Ne, Scalar::Bool) => OP_LOGICAL_NOT_EQUAL,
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

    pub(in crate::wgsl::spv) fn match_vec_pair(
        &mut self,
        l: Val,
        r: Val,
    ) -> Result<(Val, Val), WgslError> {
        match (&l.ty, &r.ty) {
            (Type::Vec(n, ls), Type::Scalar(_)) => {
                let target = Type::Vec(*n, spv_scalar(*ls));
                Ok((l, self.splat_or_coerce(r, &target)?))
            }
            (Type::Scalar(_), Type::Vec(n, rs)) => {
                let target = Type::Vec(*n, spv_scalar(*rs));
                Ok((self.splat_or_coerce(l, &target)?, r))
            }
            _ => {
                let r = self.coerce(r, &l.ty)?;
                Ok((l, r))
            }
        }
    }

    pub(in crate::wgsl::spv) fn splat_or_coerce(
        &mut self,
        v: Val,
        target: &Type,
    ) -> Result<Val, WgslError> {
        if let Type::Vec(n, ts) = *target
            && matches!(v.ty, Type::Scalar(_))
        {
            let ts = spv_scalar(ts);
            let sv = self.convert_value(v, &Type::Scalar(ts))?;
            let tid = self.b.intern_type(SpvType::Vec(n, ts))?;
            let elems = [sv.id; 4];
            let id = self.emit_composite(tid, &elems[..usize::from(n)]);
            return Ok(Val { id, ty: Type::Vec(n, ts) });
        }
        self.coerce(v, target)
    }

    pub(in crate::wgsl::spv) fn coerce(&mut self, v: Val, target: &Type) -> Result<Val, WgslError> {
        if &v.ty == target { Ok(v) } else { self.convert_value(v, target) }
    }

    pub(in crate::wgsl::spv) fn convert_value(
        &mut self,
        v: Val,
        target: &Type,
    ) -> Result<Val, WgslError> {
        if &v.ty == target {
            return Ok(v);
        }
        let from_s = spv_scalar(scalar_of(&v.ty));
        let to_s = spv_scalar(scalar_of(target));
        if from_s == to_s {
            return Ok(Val { id: v.id, ty: normalize_spv_val_ty(target) });
        }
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
            _ => return Ok(Val { id: v.id, ty: normalize_spv_val_ty(&v.ty) }),
        };
        let norm_target = normalize_spv_val_ty(target);
        let tid = self.b.intern_type(self.b.spv_type_for(&norm_target, false)?)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, op, &[tid, id, v.id]);
        Ok(Val { id, ty: norm_target })
    }

    pub(in crate::wgsl::spv) fn zero_value(&mut self, ty: &Type) -> Result<Val, WgslError> {
        match ty {
            Type::Scalar(Scalar::F32 | Scalar::F16) => {
                Ok(Val { id: self.b.intern_const_f32(0.0)?, ty: Type::Scalar(Scalar::F32) })
            }
            Type::Scalar(Scalar::U32) => Ok(Val { id: self.b.intern_const_u32(0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::I32) => Ok(Val { id: self.b.intern_const_i32(0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::Bool) => {
                Ok(Val { id: self.b.intern_const_bool(false)?, ty: ty.clone() })
            }
            Type::Vec(n, s) => {
                let s = spv_scalar(*s);
                let z = self.zero_value(&Type::Scalar(s))?;
                let tid = self.b.intern_type(SpvType::Vec(*n, s))?;
                let elems = [z.id; 4];
                let id = self.emit_composite(tid, &elems[..usize::from(*n)]);
                Ok(Val { id, ty: Type::Vec(*n, s) })
            }
            Type::Mat(c, r, _) => {
                let col = self.zero_value(&Type::Vec(*r, Scalar::F32))?;
                let tid = self.b.intern_type(SpvType::Mat(*c, *r, Scalar::F32))?;
                let elems = [col.id; 4];
                let id = self.emit_composite(tid, &elems[..usize::from(*c)]);
                Ok(Val { id, ty: Type::Mat(*c, *r, Scalar::F32) })
            }
            Type::Struct(_) | Type::Array { len: Some(_), .. } => self.zero_composite_null(ty),
            _ => Err(WgslError::msg(format!("SPIR-V: cannot zero-init {ty:?}"))),
        }
    }

    pub(in crate::wgsl::spv) fn load_from_ptr(
        &mut self,
        ptr_id: u32,
        ty: &Type,
        sc: u32,
    ) -> Result<Val, WgslError> {
        self.load_from_ptr_at(ptr_id, ty, sc, 0)
    }

    fn load_from_ptr_at(
        &mut self,
        ptr_id: u32,
        ty: &Type,
        sc: u32,
        depth: usize,
    ) -> Result<Val, WgslError> {
        if depth > MAX_LOAD_DEPTH {
            return Err(WgslError::msg(format!(
                "SPIR-V: struct load nesting exceeds maximum depth ({MAX_LOAD_DEPTH})"
            )));
        }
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
            let sl = self
                .b
                .module
                .struct_layout_for(sn, sc == SC_UNIFORM)
                .cloned()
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
                    field_vals.push(self.load_from_ptr_at(ac, &fl.ty, sc, depth + 1)?.id);
                    spv_idx += 1;
                }
            }
            let plain_st = self.b.intern_type(SpvType::Struct {
                name: sn.clone(),
                mode: StructLayoutMode::Plain,
            })?;
            let id = self.emit_composite(plain_st, &field_vals);
            return Ok(Val { id, ty: ty.clone() });
        }
        let spv_ty = self.b.intern_type(self.b.spv_type_for(ty, false)?)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_LOAD, &[spv_ty, id, ptr_id]);
        Ok(Val { id, ty: ty.clone() })
    }

    pub(in crate::wgsl::spv) fn emit_lvalue(
        &mut self,
        expr: &Expr,
    ) -> Result<(u32, Type), WgslError> {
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
                            return Err(WgslError::msg(
                                "SPIR-V: split uniform matCx2 is not addressable",
                            ));
                        }
                        let zero = self.b.intern_const_u32(0)?;
                        let inner_spv = self.b.spv_type_for_sc(&g.ty, g.storage_class)?;
                        let ptr_ty =
                            self.b.intern_type(SpvType::Ptr(g.storage_class, Box::new(inner_spv)))?;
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
                if let Type::Vec(n, s) = &base_ty
                    && field.len() == 1
                {
                    let idx = match field.as_bytes()[0] {
                        b'x' | b'r' => 0u32,
                        b'y' | b'g' => 1,
                        b'z' | b'b' => 2,
                        b'w' | b'a' => 3,
                        _ => {
                            return Err(WgslError::msg(format!(
                                "SPIR-V: member lvalue '.{field}' on {base_ty:?}"
                            )));
                        }
                    };
                    if idx >= u32::from(*n) {
                        return Err(WgslError::msg(format!(
                            "SPIR-V: vector component '.{field}' out of range for vec{n}"
                        )));
                    }
                    let idx_id = self.b.intern_const_u32(idx)?;
                    let elem_spv = self.b.spv_type_for_sc(&Type::Scalar(*s), sc)?;
                    let ptr_ty = self.b.intern_type(SpvType::Ptr(sc, Box::new(elem_spv)))?;
                    let ac = self.b.alloc_id();
                    push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, base_ptr, idx_id]);
                    return Ok((ac, Type::Scalar(spv_scalar(*s))));
                }
                if let Type::Struct(sn) = &base_ty {
                    let sl = self
                        .b
                        .module
                        .struct_layout_for(sn, sc == SC_UNIFORM)
                        .cloned()
                        .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
                    let (idx, fl) = sl
                        .fields
                        .iter()
                        .enumerate()
                        .find(|(_, f)| f.name == *field)
                        .ok_or_else(|| WgslError::msg(format!("unknown field '{sn}.{field}'")))?;
                    if sc == SC_UNIFORM && matches!(fl.ty, Type::Mat(_, 2, _)) {
                        return Err(WgslError::msg(
                            "SPIR-V: split uniform matCx2 is not addressable",
                        ));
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
                    return Err(WgslError::msg(
                        "SPIR-V: split uniform matCx2 column uses value indexing",
                    ));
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

    pub(in crate::wgsl::spv) fn lvalue_storage_class(&self, expr: &Expr) -> u32 {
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
