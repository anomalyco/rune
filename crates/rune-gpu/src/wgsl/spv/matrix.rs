//! SPIR-V 1.3 matrix type decorations, constructors, algebra, and `transpose`/`determinant`.

#![forbid(unsafe_code)]

use super::fn_emit::FnCtx;
use super::*;
use crate::wgsl::check::{parse_mat_alias, parse_mat_dims};

pub(crate) const OP_TRANSPOSE: u16 = 84;
pub(crate) const OP_MATRIX_TIMES_SCALAR: u16 = 143;
pub(crate) const OP_VECTOR_TIMES_MATRIX: u16 = 144;
pub(crate) const OP_MATRIX_TIMES_VECTOR: u16 = 145;
pub(crate) const OP_MATRIX_TIMES_MATRIX: u16 = 146;
pub(crate) const GLSL_DETERMINANT: u32 = 33;
pub(crate) const DEC_COL_MAJOR: u32 = 5;
pub(crate) const DEC_MATRIX_STRIDE: u32 = 7;

pub(super) fn emit_matrix_member_decorations(
    decorations: &mut Vec<u32>,
    struct_id: u32,
    member: u32,
    ty: &SpvType,
) {
    let mut cur = ty;
    while let SpvType::Array { elem, .. } = cur {
        cur = elem;
    }
    if let SpvType::Mat(_, r, _) = cur {
        let stride = if *r == 2 { 8u32 } else { 16u32 };
        push_inst(decorations, OP_MEMBER_DECORATE, &[struct_id, member, DEC_COL_MAJOR]);
        push_inst(decorations, OP_MEMBER_DECORATE, &[struct_id, member, DEC_MATRIX_STRIDE, stride]);
    }
}

fn parse_mat_ctor(callee: &str, module: &ValidatedModule) -> Option<(u8, u8)> {
    if let Some((c, r, _)) = parse_mat_alias(callee) {
        return Some((c, r));
    }
    if let Some((c, r)) = parse_mat_dims(callee) {
        return Some((c, r));
    }
    match module.aliases.get(callee) {
        Some(Type::Mat(c, r, _)) => Some((*c, *r)),
        _ => None,
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn try_emit_mat_ctor(
        &mut self,
        callee: &str,
        args: &[Expr],
    ) -> Result<Option<Val>, WgslError> {
        let Some((c, r)) = parse_mat_ctor(callee, self.b.module) else {
            return Ok(None);
        };
        let target = Type::Mat(c, r, Scalar::F32);
        if args.is_empty() {
            return Ok(Some(self.zero_value(&target)?));
        }
        if args.len() == 1 {
            let v = self.emit_expr(&args[0], Some(&target))?;
            if matches!(v.ty, Type::Mat(vc, vr, _) if vc == c && vr == r) {
                return Ok(Some(Val { id: v.id, ty: target }));
            }
        }
        let col_ty = Type::Vec(r, Scalar::F32);
        let mat_ty_id = self.b.intern_type(SpvType::Mat(c, r, Scalar::F32))?;
        let col_ty_id = self.b.intern_type(SpvType::Vec(r, Scalar::F32))?;
        if args.len() == usize::from(c) {
            let mut cols = Vec::with_capacity(usize::from(c));
            for a in args {
                let v = self.emit_expr(a, Some(&col_ty))?;
                let cv = self.convert_value(v, &col_ty)?;
                cols.push(cv.id);
            }
            let id = self.b.alloc_id();
            let mut w = Vec::with_capacity(2 + cols.len());
            w.push(mat_ty_id);
            w.push(id);
            w.extend_from_slice(&cols);
            push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
            return Ok(Some(Val { id, ty: target }));
        }
        if args.len() == usize::from(c) * usize::from(r) {
            let f32_ty = Type::Scalar(Scalar::F32);
            let mut scalars = Vec::with_capacity(args.len());
            for a in args {
                let v = self.emit_expr(a, Some(&f32_ty))?;
                scalars.push(self.convert_value(v, &f32_ty)?.id);
            }
            let mut cols = Vec::with_capacity(usize::from(c));
            for chunk in scalars.chunks_exact(usize::from(r)) {
                let col_id = self.b.alloc_id();
                let mut cw = Vec::with_capacity(2 + chunk.len());
                cw.push(col_ty_id);
                cw.push(col_id);
                cw.extend_from_slice(chunk);
                push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &cw);
                cols.push(col_id);
            }
            let id = self.b.alloc_id();
            let mut w = Vec::with_capacity(2 + cols.len());
            w.push(mat_ty_id);
            w.push(id);
            w.extend_from_slice(&cols);
            push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
            return Ok(Some(Val { id, ty: target }));
        }
        Err(WgslError::msg(format!(
            "SPIR-V: unsupported mat{c}x{r} constructor with {} arguments",
            args.len()
        )))
    }

    pub(super) fn emit_matrix_binary(&mut self, op: BinOp, l: Val, r: Val) -> Result<Val, WgslError> {
        match (op, &l.ty, &r.ty) {
            (BinOp::Mul, Type::Mat(_, r_dim, _), Type::Vec(v_dim, _)) => {
                let (r_dim, v_dim) = (*r_dim, *v_dim);
                let rv = self.convert_value(r, &Type::Vec(v_dim, Scalar::F32))?;
                let res_ty = Type::Vec(r_dim, Scalar::F32);
                let tid = self.b.intern_type(SpvType::Vec(r_dim, Scalar::F32))?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_MATRIX_TIMES_VECTOR, &[tid, id, l.id, rv.id]);
                Ok(Val { id, ty: res_ty })
            }
            (BinOp::Mul, Type::Vec(v_dim, _), Type::Mat(c_dim, _, _)) => {
                let (v_dim, c_dim) = (*v_dim, *c_dim);
                let lv = self.convert_value(l, &Type::Vec(v_dim, Scalar::F32))?;
                let res_ty = Type::Vec(c_dim, Scalar::F32);
                let tid = self.b.intern_type(SpvType::Vec(c_dim, Scalar::F32))?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_VECTOR_TIMES_MATRIX, &[tid, id, lv.id, r.id]);
                Ok(Val { id, ty: res_ty })
            }
            (BinOp::Mul, Type::Mat(_, r_dim, _), Type::Mat(c_dim, _, _)) => {
                let (c_dim, r_dim) = (*c_dim, *r_dim);
                let res_ty = Type::Mat(c_dim, r_dim, Scalar::F32);
                let tid = self.b.intern_type(SpvType::Mat(c_dim, r_dim, Scalar::F32))?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_MATRIX_TIMES_MATRIX, &[tid, id, l.id, r.id]);
                Ok(Val { id, ty: res_ty })
            }
            (BinOp::Mul, Type::Mat(c, r_dim, _), Type::Scalar(_)) => {
                let (c, r_dim) = (*c, *r_dim);
                let sv = self.coerce(r, &Type::Scalar(Scalar::F32))?;
                let res_ty = Type::Mat(c, r_dim, Scalar::F32);
                let tid = self.b.intern_type(SpvType::Mat(c, r_dim, Scalar::F32))?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_MATRIX_TIMES_SCALAR, &[tid, id, l.id, sv.id]);
                Ok(Val { id, ty: res_ty })
            }
            (BinOp::Mul, Type::Scalar(_), Type::Mat(c, r_dim, _)) => {
                let (c, r_dim) = (*c, *r_dim);
                let sv = self.coerce(l, &Type::Scalar(Scalar::F32))?;
                let res_ty = Type::Mat(c, r_dim, Scalar::F32);
                let tid = self.b.intern_type(SpvType::Mat(c, r_dim, Scalar::F32))?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_MATRIX_TIMES_SCALAR, &[tid, id, r.id, sv.id]);
                Ok(Val { id, ty: res_ty })
            }
            (BinOp::Add | BinOp::Sub, Type::Mat(c, r_dim, _), Type::Mat(..)) => {
                let (c, r_dim) = (*c, *r_dim);
                let col_op = if op == BinOp::Add { OP_F_ADD } else { OP_F_SUB };
                let col_ty_id = self.b.intern_type(SpvType::Vec(r_dim, Scalar::F32))?;
                let mat_ty_id = self.b.intern_type(SpvType::Mat(c, r_dim, Scalar::F32))?;
                let id = self.b.alloc_id();
                let mut w = Vec::with_capacity(2 + usize::from(c));
                w.push(mat_ty_id);
                w.push(id);
                for i in 0..u32::from(c) {
                    let lc = self.b.alloc_id();
                    let rc = self.b.alloc_id();
                    let out = self.b.alloc_id();
                    push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[col_ty_id, lc, l.id, i]);
                    push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[col_ty_id, rc, r.id, i]);
                    push_inst(&mut self.body, col_op, &[col_ty_id, out, lc, rc]);
                    w.push(out);
                }
                push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
                Ok(Val { id, ty: Type::Mat(c, r_dim, Scalar::F32) })
            }
            _ => Err(WgslError::msg(format!(
                "SPIR-V: unsupported matrix binary op {op:?} on {:?} and {:?}",
                l.ty, r.ty
            ))),
        }
    }

    pub(super) fn emit_matrix_negate(&mut self, mat_id: u32, c: u8, r: u8) -> Result<Val, WgslError> {
        let col_ty_id = self.b.intern_type(SpvType::Vec(r, Scalar::F32))?;
        let mat_ty_id = self.b.intern_type(SpvType::Mat(c, r, Scalar::F32))?;
        let id = self.b.alloc_id();
        let mut w = Vec::with_capacity(2 + usize::from(c));
        w.push(mat_ty_id);
        w.push(id);
        for i in 0..u32::from(c) {
            let col = self.b.alloc_id();
            let neg = self.b.alloc_id();
            push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[col_ty_id, col, mat_id, i]);
            push_inst(&mut self.body, OP_F_NEGATE, &[col_ty_id, neg, col]);
            w.push(neg);
        }
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
        Ok(Val { id, ty: Type::Mat(c, r, Scalar::F32) })
    }

    pub(super) fn emit_transpose(&mut self, arg: &Expr) -> Result<Val, WgslError> {
        let v = self.emit_expr(arg, None)?;
        let Type::Mat(c, r, _) = v.ty else {
            return Err(WgslError::msg(format!("SPIR-V: transpose() expects matrix, got {:?}", v.ty)));
        };
        let res_ty = Type::Mat(r, c, Scalar::F32);
        let tid = self.b.intern_type(SpvType::Mat(r, c, Scalar::F32))?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_TRANSPOSE, &[tid, id, v.id]);
        Ok(Val { id, ty: res_ty })
    }

    pub(super) fn emit_determinant(&mut self, arg: &Expr) -> Result<Val, WgslError> {
        let v = self.emit_expr(arg, None)?;
        let f32_ty = self.b.intern_type(SpvType::F32)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_EXT_INST, &[f32_ty, id, self.b.glsl_ext_id, GLSL_DETERMINANT, v.id]);
        Ok(Val { id, ty: Type::Scalar(Scalar::F32) })
    }
}
