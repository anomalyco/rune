//! SPIR-V 1.3 matrix type decorations, constructors, algebra, and `transpose`/`determinant`.

#![forbid(unsafe_code)]

use super::fn_emit::{FnCtx, OutputSink};
use super::*;
use crate::wgsl::check::{ConstValue, StructLayout, parse_mat_alias, parse_mat_dims};

pub(super) const OP_CONSTANT_NULL: u16 = 46;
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

pub(super) fn spv_struct_member_index(sl: &StructLayout, field_idx: usize, is_uniform: bool) -> u32 {
    if !is_uniform {
        return field_idx as u32;
    }
    sl.fields[..field_idx]
        .iter()
        .map(|f| if let Type::Mat(c, 2, _) = f.ty { u32::from(c) } else { 1 })
        .sum()
}

pub(super) fn assign_op_to_bin(op: AssignOp) -> BinOp {
    match op {
        AssignOp::Add => BinOp::Add,
        AssignOp::Sub => BinOp::Sub,
        AssignOp::Mul => BinOp::Mul,
        AssignOp::Div => BinOp::Div,
        AssignOp::Mod => BinOp::Mod,
        AssignOp::BitAnd => BinOp::BitAnd,
        AssignOp::BitOr => BinOp::BitOr,
        AssignOp::BitXor => BinOp::BitXor,
        AssignOp::Shl => BinOp::Shl,
        AssignOp::Shr => BinOp::Shr,
        AssignOp::Assign => unreachable!(),
    }
}

impl<'a> SpvBuilder<'a> {
    pub(super) fn intern_uniform_mat_cols(&mut self, c: u8) -> Result<u32, WgslError> {
        let vec2_id = self.intern_type(SpvType::Vec(2, Scalar::F32))?;
        let id = self.alloc_id();
        let mut words = Vec::with_capacity(1 + usize::from(c));
        words.push(id);
        for _ in 0..c {
            words.push(vec2_id);
        }
        push_inst(&mut self.types_consts, OP_TYPE_STRUCT, &words);
        for i in 0..u32::from(c) {
            push_inst(&mut self.decorations, OP_MEMBER_DECORATE, &[id, i, DEC_OFFSET, i * 8]);
        }
        Ok(id)
    }

    pub(super) fn intern_struct_type(
        &mut self,
        name: &str,
        mode: StructLayoutMode,
    ) -> Result<u32, WgslError> {
        let sl = self
            .module
            .struct_layout_for(name, mode.is_uniform())
            .ok_or_else(|| WgslError::msg(format!("unknown struct '{name}'")))?
            .clone();
        let child_mode = mode.child();
        let is_uniform = mode.is_uniform();
        let mut member_ids = Vec::with_capacity(sl.fields.len());
        let mut member_meta: Vec<(u32, Option<SpvType>)> = Vec::with_capacity(sl.fields.len());
        for f in &sl.fields {
            if is_uniform && let Type::Mat(c, 2, _) = f.ty {
                let vec2_id = self.intern_type(SpvType::Vec(2, Scalar::F32))?;
                for i in 0..u32::from(c) {
                    member_ids.push(vec2_id);
                    member_meta.push((f.offset + i * 8, None));
                }
            } else {
                let mt = self.spv_type_with_mode(&f.ty, child_mode)?;
                member_ids.push(self.intern_type(mt.clone())?);
                member_meta.push((f.offset, Some(mt)));
            }
        }
        let id = self.alloc_id();
        let mut words = Vec::with_capacity(1 + member_ids.len());
        words.push(id);
        words.extend_from_slice(&member_ids);
        push_inst(&mut self.types_consts, OP_TYPE_STRUCT, &words);
        if mode.is_top() {
            push_inst(&mut self.decorations, OP_DECORATE, &[id, DEC_BLOCK]);
        }
        if mode.is_block() {
            for (idx, (offset, mt)) in member_meta.iter().enumerate() {
                push_inst(
                    &mut self.decorations,
                    OP_MEMBER_DECORATE,
                    &[id, idx as u32, DEC_OFFSET, *offset],
                );
                if let Some(spv_mt) = mt {
                    emit_matrix_member_decorations(&mut self.decorations, id, idx as u32, spv_mt);
                }
            }
        }
        Ok(id)
    }

    pub(super) fn intern_wrap_block(
        &mut self,
        elem: &SpvType,
        non_writable: bool,
        uniform: bool,
    ) -> Result<u32, WgslError> {
        if uniform && let SpvType::Mat(c, 2, _) = *elem {
            let id = self.intern_uniform_mat_cols(c)?;
            push_inst(&mut self.decorations, OP_DECORATE, &[id, DEC_BLOCK]);
            return Ok(id);
        }
        let elem_id = self.intern_type(elem.clone())?;
        let id = self.alloc_id();
        push_inst(&mut self.types_consts, OP_TYPE_STRUCT, &[id, elem_id]);
        push_inst(&mut self.decorations, OP_DECORATE, &[id, DEC_BLOCK]);
        push_inst(&mut self.decorations, OP_MEMBER_DECORATE, &[id, 0, DEC_OFFSET, 0]);
        emit_matrix_member_decorations(&mut self.decorations, id, 0, elem);
        if non_writable {
            push_inst(&mut self.decorations, OP_MEMBER_DECORATE, &[id, 0, DEC_NON_WRITABLE]);
        }
        Ok(id)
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

    pub(super) fn load_split_uniform_mat(
        &mut self,
        ptr_id: u32,
        first_member: u32,
        c: u8,
    ) -> Result<Val, WgslError> {
        let vec2_id = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
        let ptr_vec2_id =
            self.b.intern_type(SpvType::Ptr(SC_UNIFORM, Box::new(SpvType::Vec(2, Scalar::F32))))?;
        let mat_ty_id = self.b.intern_type(SpvType::Mat(c, 2, Scalar::F32))?;
        let out_id = self.b.alloc_id();
        let mut w = Vec::with_capacity(2 + usize::from(c));
        w.push(mat_ty_id);
        w.push(out_id);
        for i in 0..u32::from(c) {
            let idx_id = self.b.intern_const_i32((first_member + i) as i32)?;
            let ac = self.b.alloc_id();
            let col = self.b.alloc_id();
            push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_vec2_id, ac, ptr_id, idx_id]);
            push_inst(&mut self.body, OP_LOAD, &[vec2_id, col, ac]);
            w.push(col);
        }
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
        Ok(Val { id: out_id, ty: Type::Mat(c, 2, Scalar::F32) })
    }

    pub(super) fn try_load_uniform_member(
        &mut self,
        base: &Expr,
        field: &str,
    ) -> Result<Option<Val>, WgslError> {
        let Ok((base_ptr, Type::Struct(sn))) = self.emit_lvalue(base) else {
            return Ok(None);
        };
        let Some(sl) = self.b.module.struct_layout_for(&sn, true).cloned() else {
            return Ok(None);
        };
        let Some((idx, fl)) = sl.fields.iter().enumerate().find(|(_, f)| f.name == field) else {
            return Ok(None);
        };
        let spv_idx = spv_struct_member_index(&sl, idx, true);
        if let Type::Mat(c, 2, _) = fl.ty {
            return Ok(Some(self.load_split_uniform_mat(base_ptr, spv_idx, c)?));
        }
        let idx_id = self.b.intern_const_i32(spv_idx as i32)?;
        let fspv = self.b.spv_type_for_sc(&fl.ty, SC_UNIFORM)?;
        let ptr_ty = self.b.intern_type(SpvType::Ptr(SC_UNIFORM, Box::new(fspv)))?;
        let ac = self.b.alloc_id();
        push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, base_ptr, idx_id]);
        Ok(Some(self.load_from_ptr(ac, &fl.ty, SC_UNIFORM)?))
    }

    pub(super) fn try_emit_const_ident(&mut self, name: &str) -> Result<Option<Val>, WgslError> {
        let Some(c) = self.b.module.ast.consts.iter().find(|c| c.name == name).cloned() else {
            return Ok(None);
        };
        if !self.const_visiting.insert(name.to_owned()) {
            return Err(WgslError::msg(format!("SPIR-V: cyclic constant '{name}'")));
        }
        let res = c
            .ty
            .as_ref()
            .map(|t| resolve_ast_type(self.b.module, t))
            .transpose()
            .and_then(|h| self.emit_expr(&c.init, h.as_ref()));
        self.const_visiting.remove(name);
        res.map(Some)
    }
}

pub(super) fn resolve_array_len(
    module: &ValidatedModule,
    arg: Option<&TemplateArg>,
) -> Result<Option<u32>, WgslError> {
    let Some(arg) = arg else { return Ok(None) };
    let len = match arg {
        TemplateArg::Expr(e) => module.eval_const_u32(e),
        TemplateArg::Type(TypeExpr::Named(c)) => module.const_u32(c),
        TemplateArg::Type(_) => None,
    };
    match len {
        Some(n) if n > 0 => Ok(Some(n)),
        _ => Err(WgslError::msg("SPIR-V: array length must be a positive integer constant")),
    }
}

fn eval_const_int_i64(module: &ValidatedModule, expr: &Expr) -> Option<i64> {
    match expr {
        Expr::Lit(Literal::Int(v, Some('u'))) => u32::try_from(*v).ok().map(i64::from),
        Expr::Lit(Literal::Int(v, Some('i'))) => i32::try_from(*v).ok().map(i64::from),
        Expr::Lit(Literal::Int(v, None)) => Some(*v),
        Expr::Ident(name) => module
            .const_i32(name)
            .map(i64::from)
            .or_else(|| module.const_u32(name).map(i64::from))
            .or_else(|| match module.const_value(name)? {
                ConstValue::AbstractInt(v) => Some(v),
                _ => None,
            }),
        Expr::Unary { op: UnOp::Neg, expr } => {
            if matches!(expr.as_ref(), Expr::Lit(Literal::Int(_, Some('u'))))
                || matches!(
                    expr.as_ref(),
                    Expr::Ident(n) if matches!(module.const_value(n), Some(ConstValue::U32(_)))
                )
            {
                return None;
            }
            eval_const_int_i64(module, expr)?.checked_neg()
        }
        Expr::Unary { op: UnOp::BitNot, expr } => Some(!eval_const_int_i64(module, expr)?),
        Expr::Binary { op, left, right } => {
            let l = eval_const_int_i64(module, left)?;
            let r = eval_const_int_i64(module, right)?;
            match op {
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
        }
        Expr::Call { callee, args, .. } if args.len() == 1 && callee == "i32" => {
            eval_const_int_i64(module, &args[0]).and_then(|v| i32::try_from(v).ok()).map(i64::from)
        }
        _ => None,
    }
}

pub(super) fn eval_switch_selector(
    module: &ValidatedModule,
    expr: &Expr,
    signed: bool,
) -> Result<u32, WgslError> {
    if !signed {
        return module.eval_const_u32(expr).ok_or_else(|| {
            WgslError::msg("SPIR-V: unsigned switch case selector must be a u32 constant")
        });
    }
    eval_const_int_i64(module, expr)
        .and_then(|v| i32::try_from(v).ok())
        .map(|v| v as u32)
        .ok_or_else(|| {
            WgslError::msg("SPIR-V: signed switch case selector must be an i32 constant")
        })
}

pub(super) fn body_branches_to(words: &[u32], target: u32) -> bool {
    let mut i = 0;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xFFFF) as u16;
        if wc == 0 || i + wc > words.len() {
            break;
        }
        if (op == OP_BRANCH && wc == 2 && words[i + 1] == target)
            || (op == OP_BRANCH_CONDITIONAL
                && wc >= 4
                && (words[i + 2] == target || words[i + 3] == target))
        {
            return true;
        }
        i += wc;
    }
    false
}

fn can_zero_init(module: &ValidatedModule, ty: &Type) -> bool {
    match ty {
        Type::Scalar(_) | Type::Vec(..) | Type::Mat(..) => true,
        Type::Array { elem, len: Some(n), .. } => *n > 0 && can_zero_init(module, elem),
        Type::Struct(sn) => module
            .struct_layout(sn)
            .is_some_and(|sl| !sl.fields.is_empty() && sl.fields.iter().all(|f| can_zero_init(module, &f.ty))),
        _ => false,
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn emit_unreachable_return(&mut self) -> Result<(), WgslError> {
        if self.ret_ty == Type::Void || !matches!(self.output_sink, OutputSink::None) {
            push_inst(&mut self.body, OP_RETURN, &[]);
        } else {
            let ret_ty = self.ret_ty.clone();
            let zero = self.zero_value(&ret_ty)?;
            push_inst(&mut self.body, OP_RETURN_VALUE, &[zero.id]);
        }
        self.terminated = true;
        Ok(())
    }

    pub(super) fn zero_composite_null(&mut self, ty: &Type) -> Result<Val, WgslError> {
        if !can_zero_init(self.b.module, ty) {
            return Err(WgslError::msg(format!("SPIR-V: cannot zero-init {ty:?}")));
        }
        let spv_ty = self.b.spv_type_for(ty, false)?;
        let tid = self.b.intern_type(spv_ty)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.b.types_consts, OP_CONSTANT_NULL, &[tid, id]);
        Ok(Val { id, ty: ty.clone() })
    }

    pub(super) fn convert_bool_value(
        &mut self,
        v: Val,
        target: &Type,
        from_s: Scalar,
        to_s: Scalar,
    ) -> Result<Val, WgslError> {
        let vec_len = match (&v.ty, target) {
            (Type::Scalar(_), Type::Scalar(_)) => None,
            (Type::Vec(a, _), Type::Vec(b, _)) if a == b => Some(*a),
            _ => {
                return Err(WgslError::msg(format!(
                    "SPIR-V: cannot convert {:?} to {:?}",
                    v.ty, target
                )));
            }
        };
        let tid = self.b.intern_type(self.b.spv_type_for(target, false)?)?;
        let id = self.b.alloc_id();
        let out_ty = vec_len.map_or(Type::Scalar(to_s), |n| Type::Vec(n, to_s));
        if from_s == Scalar::Bool {
            let zero = self.zero_value(&out_ty)?;
            let one_scalar = match to_s {
                Scalar::F32 => self.b.intern_const_f32(1.0)?,
                Scalar::U32 => self.b.intern_const_u32(1)?,
                Scalar::I32 => self.b.intern_const_i32(1)?,
                _ => unreachable!(),
            };
            let one_id = if let Some(n) = vec_len {
                let oid = self.b.alloc_id();
                let mut w = Vec::with_capacity(2 + usize::from(n));
                w.push(tid);
                w.push(oid);
                for _ in 0..n {
                    w.push(one_scalar);
                }
                push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
                oid
            } else {
                one_scalar
            };
            push_inst(&mut self.body, OP_SELECT, &[tid, id, v.id, one_id, zero.id]);
        } else {
            let src_ty = vec_len.map_or(Type::Scalar(from_s), |n| Type::Vec(n, from_s));
            let zero = self.zero_value(&src_ty)?;
            let cmp_op = if from_s == Scalar::F32 { OP_F_UNORD_NOT_EQUAL } else { OP_I_NOT_EQUAL };
            push_inst(&mut self.body, cmp_op, &[tid, id, v.id, zero.id]);
        }
        Ok(Val { id, ty: out_ty })
    }

    pub(super) fn load_block_array(
        &mut self,
        ptr_id: u32,
        elem: &Type,
        len: u32,
        sc: u32,
    ) -> Result<Val, WgslError> {
        if len == 0 {
            return Err(WgslError::msg("SPIR-V: cannot load zero-length array"));
        }
        let elem_spv = if sc == SC_UNIFORM && let Type::Mat(c, 2, _) = *elem {
            SpvType::UniformMatCols(c)
        } else {
            self.b.spv_type_for_sc(elem, sc)?
        };
        let elem_ptr_ty = self.b.intern_type(SpvType::Ptr(sc, Box::new(elem_spv)))?;
        let mut vals = Vec::with_capacity(len as usize);
        for i in 0..len {
            let idx_id = self.b.intern_const_u32(i)?;
            let ac = self.b.alloc_id();
            push_inst(&mut self.body, OP_ACCESS_CHAIN, &[elem_ptr_ty, ac, ptr_id, idx_id]);
            vals.push(self.load_from_ptr(ac, elem, sc)?.id);
        }
        let plain_ty = Type::Array { elem: Box::new(elem.clone()), len: Some(len), stride: 0 };
        let plain_spv = self.b.intern_type(self.b.spv_type_for(&plain_ty, false)?)?;
        let id = self.b.alloc_id();
        let mut words = Vec::with_capacity(2 + vals.len());
        words.push(plain_spv);
        words.push(id);
        words.extend_from_slice(&vals);
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &words);
        Ok(Val { id, ty: plain_ty })
    }

    fn pack_uniform_mat_cols(&mut self, mat_id: u32, c: u8) -> Result<u32, WgslError> {
        let vec2_id = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
        let dst_id = self.b.intern_type(SpvType::UniformMatCols(c))?;
        let out = self.b.alloc_id();
        let mut words = Vec::with_capacity(2 + usize::from(c));
        words.push(dst_id);
        words.push(out);
        for i in 0..u32::from(c) {
            let col = self.b.alloc_id();
            push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[vec2_id, col, mat_id, i]);
            words.push(col);
        }
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &words);
        Ok(out)
    }

    /// Converts a plain SPIR-V composite value to the decorated block layout required by `sc`.
    pub(super) fn convert_layout_for_sc(
        &mut self,
        src_id: u32,
        ty: &Type,
        sc: u32,
    ) -> Result<u32, WgslError> {
        if !matches!(sc, SC_UNIFORM | SC_STORAGE_BUFFER | SC_PUSH_CONSTANT) {
            return Ok(src_id);
        }
        let is_uniform = sc == SC_UNIFORM;
        match ty {
            Type::Struct(sn) => {
                let sl = self
                    .b
                    .module
                    .struct_layout_for(sn, is_uniform)
                    .cloned()
                    .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
                let mut fields = Vec::with_capacity(sl.fields.len());
                for (i, fl) in sl.fields.iter().enumerate() {
                    let src_f_spv = self.b.intern_type(self.b.spv_type_for(&fl.ty, false)?)?;
                    let ext = self.b.alloc_id();
                    push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[src_f_spv, ext, src_id, i as u32]);
                    if is_uniform && let Type::Mat(c, 2, _) = fl.ty {
                        let vec2_id = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
                        for col_i in 0..u32::from(c) {
                            let col = self.b.alloc_id();
                            push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[vec2_id, col, ext, col_i]);
                            fields.push(col);
                        }
                    } else {
                        fields.push(self.convert_layout_for_sc(ext, &fl.ty, sc)?);
                    }
                }
                let dst_spv = self.b.intern_type(self.b.spv_type_for_sc(ty, sc)?)?;
                let out = self.b.alloc_id();
                let mut words = Vec::with_capacity(2 + fields.len());
                words.push(dst_spv);
                words.push(out);
                words.extend_from_slice(&fields);
                push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &words);
                Ok(out)
            }
            Type::Array { elem, len: Some(n), .. } => {
                if *n == 0 {
                    return Err(WgslError::msg("SPIR-V: cannot store zero-length array"));
                }
                let src_e_spv = self.b.intern_type(self.b.spv_type_for(elem, false)?)?;
                let mut elems = Vec::with_capacity(*n as usize);
                for i in 0..*n {
                    let ext = self.b.alloc_id();
                    push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[src_e_spv, ext, src_id, i]);
                    let converted = if is_uniform && let Type::Mat(c, 2, _) = **elem {
                        self.pack_uniform_mat_cols(ext, c)?
                    } else {
                        self.convert_layout_for_sc(ext, elem, sc)?
                    };
                    elems.push(converted);
                }
                let dst_spv = self.b.intern_type(self.b.spv_type_for_sc(ty, sc)?)?;
                let out = self.b.alloc_id();
                let mut words = Vec::with_capacity(2 + elems.len());
                words.push(dst_spv);
                words.push(out);
                words.extend_from_slice(&elems);
                push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &words);
                Ok(out)
            }
            Type::Array { len: None, .. } => {
                Err(WgslError::msg("SPIR-V: cannot store runtime-sized array by value"))
            }
            _ => Ok(src_id),
        }
    }
}
