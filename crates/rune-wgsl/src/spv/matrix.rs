//! SPIR-V 1.3 matrix type decorations, constructors, algebra, and `transpose`/`determinant`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::fn_emit::{FnCtx, LocalInt, LocalSlot, OutputSink};
use super::layout::check_composite_depth;
use super::texture::MAX_CONST_DEPTH;
use super::*;
use crate::check::{ConstValue, StructLayout, parse_mat_alias, parse_mat_dims};

pub(super) const OP_CONSTANT_NULL: u16 = 46;
pub(crate) const OP_TRANSPOSE: u16 = 84;
pub(crate) const OP_MATRIX_TIMES_SCALAR: u16 = 143;
pub(crate) const OP_VECTOR_TIMES_MATRIX: u16 = 144;
pub(crate) const OP_MATRIX_TIMES_VECTOR: u16 = 145;
pub(crate) const OP_MATRIX_TIMES_MATRIX: u16 = 146;
pub(crate) const GLSL_DETERMINANT: u32 = 33;
pub(crate) const DEC_COL_MAJOR: u32 = 5;
pub(crate) const DEC_MATRIX_STRIDE: u32 = 7;

#[inline]
pub(super) const fn mat_col_stride(r: u8, s: Scalar) -> u32 {
    let elem = if matches!(s, Scalar::F16) { 2 } else { 4 };
    if r == 2 { elem * 2 } else { elem * 4 }
}

/// Returns `true` when a `matCxR<S>` has column stride `< 16` and must split into separate
/// column vectors inside a Vulkan 1.1 std140 `Uniform` block.
#[inline]
pub(super) const fn is_split_uniform_mat(r: u8, s: Scalar) -> bool {
    matches!(s, Scalar::F16) || r == 2
}

pub(super) fn emit_matrix_member_decorations(decorations: &mut Vec<u32>, struct_id: u32, member: u32, ty: &SpvType) {
    let mut cur = ty;
    while let SpvType::Array { elem, .. } = cur { cur = elem; }
    if let SpvType::Mat(_, r, s) = cur {
        push_inst(decorations, OP_MEMBER_DECORATE, &[struct_id, member, DEC_COL_MAJOR]);
        push_inst(decorations, OP_MEMBER_DECORATE, &[struct_id, member, DEC_MATRIX_STRIDE, mat_col_stride(*r, *s)]);
    }
}

pub(super) fn spv_struct_member_index(sl: &StructLayout, field_idx: usize, is_uniform: bool) -> u32 {
    if !is_uniform { return field_idx as u32; }
    sl.fields[..field_idx]
        .iter()
        .map(|f| if let Type::Mat(c, r, s) = f.ty && is_split_uniform_mat(r, s) { u32::from(c) } else { 1 })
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
    pub(super) fn intern_uniform_mat_cols(&mut self, c: u8, r: u8, s: Scalar) -> Result<u32, WgslError> {
        let spv_s = self.spv_scalar(s);
        let col_id = self.intern_type(SpvType::Vec(r, spv_s))?;
        let stride = mat_col_stride(r, spv_s);
        let id = self.alloc_id();
        let mut words = Vec::with_capacity(1 + usize::from(c));
        words.push(id);
        for _ in 0..c { words.push(col_id); }
        push_inst(&mut self.types_consts, OP_TYPE_STRUCT, &words);
        for i in 0..u32::from(c) {
            push_inst(&mut self.decorations, OP_MEMBER_DECORATE, &[id, i, DEC_OFFSET, i * stride]);
        }
        Ok(id)
    }

    pub(super) fn intern_struct_type(
        &mut self,
        name: &str,
        mode: StructLayoutMode,
    ) -> Result<u32, WgslError> {
        check_composite_depth(self.module, &Type::Struct(name.to_owned()))?;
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
            if is_uniform && let Type::Mat(c, r, s) = f.ty && is_split_uniform_mat(r, s) {
                if s == Scalar::F16 && !self.native_f16() { return Err(WgslError::msg(F16_BLOCK_ERR)); }
                let spv_s = self.spv_scalar(s);
                let col_id = self.intern_type(SpvType::Vec(r, spv_s))?;
                let stride = mat_col_stride(r, spv_s);
                for i in 0..u32::from(c) {
                    member_ids.push(col_id);
                    member_meta.push((f.offset + i * stride, None));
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
        if uniform && let SpvType::Mat(c, r, s) = *elem && is_split_uniform_mat(r, s) {
            let id = self.intern_uniform_mat_cols(c, r, s)?;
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

fn parse_mat_ctor(callee: &str, targs: &[TemplateArg], module: &ValidatedModule) -> Option<(u8, u8, Option<Scalar>)> {
    if let Some((c, r, s)) = parse_mat_alias(callee) { return Some((c, r, Some(s))); }
    if let Some((c, r)) = parse_mat_dims(callee) {
        let s = match targs.first() {
            Some(TemplateArg::Type(t)) => match calls::resolve_logical_type(module, t).ok()? {
                Type::Scalar(s) => Some(s),
                _ => None,
            },
            _ => None,
        };
        return Some((c, r, s));
    }
    match module.aliases.get(callee) {
        Some(Type::Mat(c, r, s)) => Some((*c, *r, Some(*s))),
        _ => None,
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn try_emit_mat_ctor(&mut self, callee: &str, targs: &[TemplateArg], args: &[Expr]) -> Result<Option<Val>, WgslError> {
        let Some((c, r, s_opt)) = parse_mat_ctor(callee, targs, self.b.module) else { return Ok(None); };
        let s = if self.b.native_f16() {
            match s_opt {
                Some(sc) => self.b.spv_scalar(sc),
                None if args.iter().any(|a| self.is_logical_half_expr(a, &Type::Scalar(Scalar::F32))) => Scalar::F16,
                None => Scalar::F32,
            }
        } else {
            Scalar::F32
        };
        let target = Type::Mat(c, r, s);
        if args.is_empty() { return Ok(Some(self.zero_value(&target)?)); }
        if args.len() == 1 {
            let v = self.emit_expr(&args[0], Some(&target))?;
            if matches!(v.ty, Type::Mat(vc, vr, _) if vc == c && vr == r) {
                return Ok(Some(self.convert_value(v, &target)?));
            }
        }
        let col_ty = Type::Vec(r, s);
        let mat_ty_id = self.b.intern_type(SpvType::Mat(c, r, s))?;
        let col_ty_id = self.b.intern_type(SpvType::Vec(r, s))?;
        if args.len() == usize::from(c) {
            let mut cols = Vec::with_capacity(usize::from(c));
            for a in args {
                let v = self.emit_expr(a, Some(&col_ty))?;
                cols.push(self.convert_value(v, &col_ty)?.id);
            }
            return Ok(Some(Val { id: self.emit_composite(mat_ty_id, &cols), ty: target }));
        }
        if args.len() == usize::from(c) * usize::from(r) {
            let sc_ty = Type::Scalar(s);
            let mut scalars = Vec::with_capacity(args.len());
            for a in args {
                let v = self.emit_expr(a, Some(&sc_ty))?;
                scalars.push(self.convert_value(v, &sc_ty)?.id);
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
        let s = self.b.float_scalar(calls::scalar_of(&l.ty) == Scalar::F16 || calls::scalar_of(&r.ty) == Scalar::F16);
        match (op, &l.ty, &r.ty) {
            (BinOp::Mul, Type::Mat(lc, r_dim, _), Type::Vec(v_dim, _)) => {
                let (lc, r_dim, v_dim) = (*lc, *r_dim, *v_dim);
                let lv = self.coerce(l, &Type::Mat(lc, r_dim, s))?;
                let rv = self.convert_value(r, &Type::Vec(v_dim, s))?;
                let (res_ty, tid, id) = (Type::Vec(r_dim, s), self.b.intern_type(SpvType::Vec(r_dim, s))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_MATRIX_TIMES_VECTOR, &[tid, id, lv.id, rv.id]);
                Ok(Val { id, ty: res_ty })
            }
            (BinOp::Mul, Type::Vec(v_dim, _), Type::Mat(c_dim, rr, _)) => {
                let (v_dim, c_dim, rr) = (*v_dim, *c_dim, *rr);
                let lv = self.convert_value(l, &Type::Vec(v_dim, s))?;
                let rv = self.coerce(r, &Type::Mat(c_dim, rr, s))?;
                let (res_ty, tid, id) = (Type::Vec(c_dim, s), self.b.intern_type(SpvType::Vec(c_dim, s))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_VECTOR_TIMES_MATRIX, &[tid, id, lv.id, rv.id]);
                Ok(Val { id, ty: res_ty })
            }
            (BinOp::Mul, Type::Mat(lc, r_dim, _), Type::Mat(c_dim, rr, _)) => {
                let (lc, c_dim, r_dim, rr) = (*lc, *c_dim, *r_dim, *rr);
                let lv = self.coerce(l, &Type::Mat(lc, r_dim, s))?;
                let rv = self.coerce(r, &Type::Mat(c_dim, rr, s))?;
                let (res_ty, tid, id) = (Type::Mat(c_dim, r_dim, s), self.b.intern_type(SpvType::Mat(c_dim, r_dim, s))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_MATRIX_TIMES_MATRIX, &[tid, id, lv.id, rv.id]);
                Ok(Val { id, ty: res_ty })
            }
            (BinOp::Mul, Type::Mat(c, r_dim, _), Type::Scalar(_)) => {
                let (c, r_dim, mty) = (*c, *r_dim, Type::Mat(*c, *r_dim, s));
                let (lv, sv) = (self.coerce(l, &mty)?, self.coerce(r, &Type::Scalar(s))?);
                let (tid, id) = (self.b.intern_type(SpvType::Mat(c, r_dim, s))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_MATRIX_TIMES_SCALAR, &[tid, id, lv.id, sv.id]);
                Ok(Val { id, ty: mty })
            }
            (BinOp::Mul, Type::Scalar(_), Type::Mat(c, r_dim, _)) => {
                let (c, r_dim, mty) = (*c, *r_dim, Type::Mat(*c, *r_dim, s));
                let (sv, rv) = (self.coerce(l, &Type::Scalar(s))?, self.coerce(r, &mty)?);
                let (tid, id) = (self.b.intern_type(SpvType::Mat(c, r_dim, s))?, self.b.alloc_id());
                push_inst(&mut self.body, OP_MATRIX_TIMES_SCALAR, &[tid, id, rv.id, sv.id]);
                Ok(Val { id, ty: mty })
            }
            (BinOp::Add | BinOp::Sub, Type::Mat(c, r_dim, _), Type::Mat(..)) => {
                let (c, r_dim) = (*c, *r_dim);
                let mty = Type::Mat(c, r_dim, s);
                let (lv, rv) = (self.coerce(l, &mty)?, self.coerce(r, &mty)?);
                let col_op = if op == BinOp::Add { OP_F_ADD } else { OP_F_SUB };
                let col_ty_id = self.b.intern_type(SpvType::Vec(r_dim, s))?;
                let mat_ty_id = self.b.intern_type(SpvType::Mat(c, r_dim, s))?;
                let id = self.b.alloc_id();
                let mut w = [0u32; 6];
                (w[0], w[1]) = (mat_ty_id, id);
                for i in 0..usize::from(c) {
                    let (lc, rc, out) = (self.b.alloc_id(), self.b.alloc_id(), self.b.alloc_id());
                    push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[col_ty_id, lc, lv.id, i as u32]);
                    push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[col_ty_id, rc, rv.id, i as u32]);
                    push_inst(&mut self.body, col_op, &[col_ty_id, out, lc, rc]);
                    w[2 + i] = out;
                }
                push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w[..2 + usize::from(c)]);
                Ok(Val { id, ty: mty })
            }
            _ => Err(WgslError::msg(format!("SPIR-V: unsupported matrix binary op {op:?} on {:?} and {:?}", l.ty, r.ty))),
        }
    }

    pub(super) fn emit_matrix_negate(&mut self, mat_id: u32, c: u8, r: u8, ms: Scalar) -> Result<Val, WgslError> {
        let s = self.b.spv_scalar(ms);
        let col_ty_id = self.b.intern_type(SpvType::Vec(r, s))?;
        let mat_ty_id = self.b.intern_type(SpvType::Mat(c, r, s))?;
        let id = self.b.alloc_id();
        let mut w = [0u32; 6];
        (w[0], w[1]) = (mat_ty_id, id);
        for i in 0..usize::from(c) {
            let (col, neg) = (self.b.alloc_id(), self.b.alloc_id());
            push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[col_ty_id, col, mat_id, i as u32]);
            push_inst(&mut self.body, OP_F_NEGATE, &[col_ty_id, neg, col]);
            w[2 + i] = neg;
        }
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w[..2 + usize::from(c)]);
        Ok(Val { id, ty: Type::Mat(c, r, s) })
    }

    pub(super) fn emit_transpose(&mut self, arg: &Expr) -> Result<Val, WgslError> {
        let v = self.emit_expr(arg, None)?;
        let Type::Mat(c, r, ms) = v.ty else {
            return Err(WgslError::msg(format!("SPIR-V: transpose() expects matrix, got {:?}", v.ty)));
        };
        let s = self.b.spv_scalar(ms);
        let (res_ty, tid, id) = (Type::Mat(r, c, s), self.b.intern_type(SpvType::Mat(r, c, s))?, self.b.alloc_id());
        push_inst(&mut self.body, OP_TRANSPOSE, &[tid, id, v.id]);
        Ok(Val { id, ty: res_ty })
    }

    pub(super) fn emit_determinant(&mut self, arg: &Expr) -> Result<Val, WgslError> {
        let v = self.emit_expr(arg, None)?;
        let s = self.b.float_scalar(calls::scalar_of(&v.ty) == Scalar::F16);
        let f_ty = Type::Scalar(s);
        let f_tid = self.b.intern_type(self.b.spv_type_for(&f_ty, false)?)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_EXT_INST, &[f_tid, id, self.b.glsl_ext_id, GLSL_DETERMINANT, v.id]);
        Ok(Val { id, ty: f_ty })
    }

    pub(super) fn load_split_uniform_mat(&mut self, ptr_id: u32, first_member: u32, c: u8, r: u8, s: Scalar) -> Result<Val, WgslError> {
        let spv_s = self.b.spv_scalar(s);
        let col_id = self.b.intern_type(SpvType::Vec(r, spv_s))?;
        let ptr_col_id = self.b.intern_type(SpvType::Ptr(SC_UNIFORM, Box::new(SpvType::Vec(r, spv_s))))?;
        let mat_ty_id = self.b.intern_type(SpvType::Mat(c, r, spv_s))?;
        let out_id = self.b.alloc_id();
        let mut w = [0u32; 6];
        (w[0], w[1]) = (mat_ty_id, out_id);
        for i in 0..usize::from(c) {
            let idx_id = self.b.intern_const_i32((first_member + i as u32) as i32)?;
            let (ac, col) = (self.b.alloc_id(), self.b.alloc_id());
            push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_col_id, ac, ptr_id, idx_id]);
            push_inst(&mut self.body, OP_LOAD, &[col_id, col, ac]);
            w[2 + i] = col;
        }
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w[..2 + usize::from(c)]);
        Ok(Val { id: out_id, ty: Type::Mat(c, r, spv_s) })
    }

    pub(super) fn try_load_uniform_member(
        &mut self,
        base: &Expr,
        field: &str,
    ) -> Result<Option<Val>, WgslError> {
        if !self.is_addressable_uniform_field(base, field) {
            return Ok(None);
        }
        let snap = self.snapshot_body();
        let Ok((base_ptr, Type::Struct(sn))) = self.emit_lvalue(base) else {
            self.restore_body(snap);
            return Ok(None);
        };
        let Some(sl) = self.b.module.struct_layout_for(&sn, true).cloned() else {
            self.restore_body(snap);
            return Ok(None);
        };
        let Some((idx, fl)) = sl.fields.iter().enumerate().find(|(_, f)| f.name == field) else {
            self.restore_body(snap);
            return Ok(None);
        };
        let spv_idx = spv_struct_member_index(&sl, idx, true);
        if let Type::Mat(c, r, s) = fl.ty && is_split_uniform_mat(r, s) {
            return Ok(Some(self.load_split_uniform_mat(base_ptr, spv_idx, c, r, s)?));
        }
        let idx_id = self.b.intern_const_i32(spv_idx as i32)?;
        let fspv = self.b.spv_type_for_sc(&fl.ty, SC_UNIFORM)?;
        let ptr_ty = self.b.intern_type(SpvType::Ptr(SC_UNIFORM, Box::new(fspv)))?;
        let ac = self.b.alloc_id();
        push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, base_ptr, idx_id]);
        Ok(Some(self.load_from_ptr(ac, &fl.ty, SC_UNIFORM)?))
    }

    pub(super) fn try_emit_const_ident(&mut self, name: &str) -> Result<Option<Val>, WgslError> {
        if let Some(val) = self.const_memo.get(name).cloned() {
            return Ok(Some(val));
        }
        let Some(c) = self.b.module.ast.consts.iter().find(|c| c.name == name).cloned() else {
            return Ok(None);
        };
        if self.const_visiting.len() >= MAX_CONST_DEPTH {
            return Err(WgslError::msg(format!(
                "SPIR-V: constant '{name}' exceeded maximum resolution depth"
            )));
        }
        if !self.const_visiting.insert(name.to_owned()) {
            return Err(WgslError::msg(format!("SPIR-V: cyclic constant '{name}'")));
        }
        // Suspend function-local bindings while resolving a module-level const initializer so
        // shadowing locals cannot leak into its value or poison `const_memo`.
        let saved_locals =
            (self.const_visiting.len() == 1).then(|| std::mem::take(&mut self.locals));
        let res = c
            .ty
            .as_ref()
            .map(|t| self.b.resolve_type(t))
            .transpose()
            .and_then(|h| {
                let v = self.emit_expr(&c.init, h.as_ref())?;
                match h.as_ref() {
                    Some(ht) if self.b.native_f16() => self.coerce(v, ht),
                    _ => Ok(v),
                }
            });
        if let Some(locals) = saved_locals {
            self.locals = locals;
        }
        self.const_visiting.remove(name);
        let val = res?;
        self.const_memo.insert(name.to_owned(), val.clone());
        Ok(Some(val))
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

/// Iteratively evaluates an integer constant expression against `locals` (honoring shadowing)
/// and module constants (excluding pipeline-overridable `override` defaults), capping expression
/// depth at [`MAX_CONST_DEPTH`].
pub(super) fn eval_const_int(
    module: &ValidatedModule,
    locals: &HashMap<String, LocalSlot>,
    root: &Expr,
) -> Result<Option<LocalInt>, WgslError> {
    enum Task<'t> {
        Eval(&'t Expr, usize),
        Neg,
        BitNot,
        CastI32,
        CastU32,
        Bin(BinOp),
    }
    let mut tasks = vec![Task::Eval(root, 0)];
    let mut vals: Vec<LocalInt> = Vec::new();
    while let Some(task) = tasks.pop() {
        match task {
            Task::Eval(expr, depth) => {
                if depth >= MAX_CONST_DEPTH {
                    return Err(WgslError::msg(
                        "SPIR-V: constant integer expression exceeded maximum resolution depth",
                    ));
                }
                match expr {
                    Expr::Lit(Literal::Int(v, Some('u'))) => {
                        let Ok(n) = u32::try_from(*v) else { return Ok(None) };
                        vals.push(LocalInt { val: i64::from(n), unsigned: true });
                    }
                    Expr::Lit(Literal::Int(v, Some('i'))) => {
                        let Ok(n) = i32::try_from(*v) else { return Ok(None) };
                        vals.push(LocalInt { val: i64::from(n), unsigned: false });
                    }
                    Expr::Lit(Literal::Int(v, None)) => {
                        vals.push(LocalInt { val: *v, unsigned: false });
                    }
                    Expr::Ident(name) => {
                        if let Some(slot) = locals.get(name) {
                            let LocalSlot::Const { ival: Some(iv), .. } = slot else {
                                return Ok(None);
                            };
                            vals.push(*iv);
                            continue;
                        }
                        if module.overrides.contains_key(name) {
                            return Ok(None);
                        }
                        let iv = match module.const_value(name) {
                            Some(ConstValue::U32(v)) => {
                                LocalInt { val: i64::from(v), unsigned: true }
                            }
                            Some(ConstValue::I32(v)) => {
                                LocalInt { val: i64::from(v), unsigned: false }
                            }
                            Some(ConstValue::AbstractInt(v)) => {
                                LocalInt { val: v, unsigned: false }
                            }
                            _ => return Ok(None),
                        };
                        vals.push(iv);
                    }
                    Expr::Unary { op: UnOp::Neg, expr: inner } => {
                        tasks.push(Task::Neg);
                        tasks.push(Task::Eval(inner, depth + 1));
                    }
                    Expr::Unary { op: UnOp::BitNot, expr: inner } => {
                        tasks.push(Task::BitNot);
                        tasks.push(Task::Eval(inner, depth + 1));
                    }
                    Expr::Binary { op, left, right } => {
                        tasks.push(Task::Bin(*op));
                        tasks.push(Task::Eval(right, depth + 1));
                        tasks.push(Task::Eval(left, depth + 1));
                    }
                    Expr::Call { callee, args, .. } if args.is_empty() && callee == "u32" => {
                        vals.push(LocalInt { val: 0, unsigned: true });
                    }
                    Expr::Call { callee, args, .. } if args.is_empty() && callee == "i32" => {
                        vals.push(LocalInt { val: 0, unsigned: false });
                    }
                    Expr::Call { callee, args, .. } if args.len() == 1 && callee == "i32" => {
                        tasks.push(Task::CastI32);
                        tasks.push(Task::Eval(&args[0], depth + 1));
                    }
                    Expr::Call { callee, args, .. } if args.len() == 1 && callee == "u32" => {
                        tasks.push(Task::CastU32);
                        tasks.push(Task::Eval(&args[0], depth + 1));
                    }
                    _ => return Ok(None),
                }
            }
            Task::Neg => {
                let Some(v) = vals.pop() else { return Ok(None) };
                if v.unsigned {
                    return Ok(None);
                }
                let Some(neg) = v.val.checked_neg() else { return Ok(None) };
                vals.push(LocalInt { val: neg, unsigned: false });
            }
            Task::BitNot => {
                let Some(v) = vals.pop() else { return Ok(None) };
                let val = if v.unsigned { i64::from(!(v.val as u32)) } else { !v.val };
                vals.push(LocalInt { val, unsigned: v.unsigned });
            }
            Task::CastI32 => {
                let Some(v) = vals.pop() else { return Ok(None) };
                let Ok(n) = i32::try_from(v.val) else { return Ok(None) };
                vals.push(LocalInt { val: i64::from(n), unsigned: false });
            }
            Task::CastU32 => {
                let Some(v) = vals.pop() else { return Ok(None) };
                let Ok(n) = u32::try_from(v.val) else { return Ok(None) };
                vals.push(LocalInt { val: i64::from(n), unsigned: true });
            }
            Task::Bin(op) => {
                let (Some(r), Some(l)) = (vals.pop(), vals.pop()) else { return Ok(None) };
                let is_shift = matches!(op, BinOp::Shl | BinOp::Shr);
                let unsigned = l.unsigned || (!is_shift && r.unsigned);
                let out = match op {
                    BinOp::Add => l.val.checked_add(r.val),
                    BinOp::Sub => l.val.checked_sub(r.val),
                    BinOp::Mul => l.val.checked_mul(r.val),
                    BinOp::Div => l.val.checked_div(r.val),
                    BinOp::Mod => l.val.checked_rem(r.val),
                    BinOp::BitAnd => Some(l.val & r.val),
                    BinOp::BitOr => Some(l.val | r.val),
                    BinOp::BitXor => Some(l.val ^ r.val),
                    BinOp::Shl => u32::try_from(r.val)
                        .ok()
                        .filter(|&s| s < 32)
                        .and_then(|s| l.val.checked_shl(s)),
                    BinOp::Shr => u32::try_from(r.val)
                        .ok()
                        .filter(|&s| s < 32)
                        .and_then(|s| l.val.checked_shr(s)),
                    _ => None,
                };
                let Some(out) = out else { return Ok(None) };
                let val = if unsigned {
                    let Ok(n) = u32::try_from(out) else { return Ok(None) };
                    i64::from(n)
                } else {
                    out
                };
                vals.push(LocalInt { val, unsigned });
            }
        }
    }
    Ok(vals.pop().filter(|_| vals.is_empty()))
}

pub(super) fn eval_switch_selector(
    module: &ValidatedModule,
    locals: &HashMap<String, LocalSlot>,
    expr: &Expr,
    signed: bool,
) -> Result<u32, WgslError> {
    let Some(iv) = eval_const_int(module, locals, expr)? else {
        return Err(WgslError::msg(if signed {
            "SPIR-V: signed switch case selector must be an i32 constant"
        } else {
            "SPIR-V: unsigned switch case selector must be a u32 constant"
        }));
    };
    if !signed {
        return u32::try_from(iv.val).map_err(|_| {
            WgslError::msg("SPIR-V: unsigned switch case selector must be a u32 constant")
        });
    }
    i32::try_from(iv.val).map(|v| v as u32).map_err(|_| {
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
    if check_composite_depth(module, ty).is_err() {
        return false;
    }
    let mut seen_structs: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&Type> = vec![ty];
    while let Some(cur) = stack.pop() {
        match cur {
            Type::Scalar(_) | Type::Vec(..) | Type::Mat(..) => {}
            Type::Array { elem, len: Some(n), .. } if *n > 0 => stack.push(elem),
            Type::Struct(sn) => {
                if !seen_structs.insert(sn.as_str()) {
                    continue;
                }
                let Some(sl) = module.struct_layout(sn) else {
                    return false;
                };
                if sl.fields.is_empty() {
                    return false;
                }
                for f in &sl.fields {
                    stack.push(&f.ty);
                }
            }
            _ => return false,
        }
    }
    true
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
        check_composite_depth(self.b.module, ty)?;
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
                Scalar::F32 | Scalar::F16 => self.b.intern_const_float(to_s, 1.0)?,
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
            let cmp_op = if matches!(from_s, Scalar::F32 | Scalar::F16) { OP_F_UNORD_NOT_EQUAL } else { OP_I_NOT_EQUAL };
            push_inst(&mut self.body, cmp_op, &[tid, id, v.id, zero.id]);
        }
        Ok(Val { id, ty: out_ty })
    }
}
