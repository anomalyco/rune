//! SPIR-V 1.3 block/plain composite layout conversion and loop-backed large-array copies.

#![forbid(unsafe_code)]

use super::fn_emit::FnCtx;
use super::*;

/// Maximum constituent count that fits in `OpCompositeConstruct`'s 16-bit word count (`65535 - 3`).
pub(super) const MAX_COMPOSITE_CONSTITUENTS: u32 = u16::MAX as u32 - 3;

/// Fixed arrays longer than this threshold copy via a structured `OpLoopMerge` loop instead of
/// unrolling into `OpCompositeConstruct`.
const MAX_UNROLLED_ARRAY_COPY: u32 = 64;

fn has_large_array(module: &ValidatedModule, ty: &Type) -> bool {
    match ty {
        Type::Array { elem, len: Some(n), .. } => {
            *n > MAX_UNROLLED_ARRAY_COPY || has_large_array(module, elem)
        }
        Type::Struct(sn) => module
            .struct_layout(sn)
            .is_some_and(|sl| sl.fields.iter().any(|f| has_large_array(module, &f.ty))),
        _ => false,
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    fn emit_index_loop(
        &mut self,
        len: u32,
        mut body: impl FnMut(&mut Self, u32) -> Result<(), WgslError>,
    ) -> Result<(), WgslError> {
        let u32_ty = self.b.intern_type(SpvType::U32)?;
        let bool_ty = self.b.intern_type(SpvType::Bool)?;
        let idx_ptr_ty = self.b.intern_type(SpvType::Ptr(SC_FUNCTION, Box::new(SpvType::U32)))?;
        let idx_var = self.b.alloc_id();
        let zero = self.b.intern_const_u32(0)?;
        let one = self.b.intern_const_u32(1)?;
        let limit = self.b.intern_const_u32(len)?;
        let hdr = self.b.alloc_id();
        let cond = self.b.alloc_id();
        let body_lbl = self.b.alloc_id();
        let cont = self.b.alloc_id();
        let merge = self.b.alloc_id();
        push_inst(&mut self.vars, OP_VARIABLE, &[idx_ptr_ty, idx_var, SC_FUNCTION]);
        push_inst(&mut self.body, OP_STORE, &[idx_var, zero]);
        push_inst(&mut self.body, OP_BRANCH, &[hdr]);
        push_inst(&mut self.body, OP_LABEL, &[hdr]);
        push_inst(&mut self.body, OP_LOOP_MERGE, &[merge, cont, 0]);
        push_inst(&mut self.body, OP_BRANCH, &[cond]);
        push_inst(&mut self.body, OP_LABEL, &[cond]);
        let (i, cmp) = (self.b.alloc_id(), self.b.alloc_id());
        push_inst(&mut self.body, OP_LOAD, &[u32_ty, i, idx_var]);
        push_inst(&mut self.body, OP_U_LESS_THAN, &[bool_ty, cmp, i, limit]);
        push_inst(&mut self.body, OP_BRANCH_CONDITIONAL, &[cmp, body_lbl, merge]);
        push_inst(&mut self.body, OP_LABEL, &[body_lbl]);
        body(self, i)?;
        push_inst(&mut self.body, OP_BRANCH, &[cont]);
        push_inst(&mut self.body, OP_LABEL, &[cont]);
        let (i2, next) = (self.b.alloc_id(), self.b.alloc_id());
        push_inst(&mut self.body, OP_LOAD, &[u32_ty, i2, idx_var]);
        push_inst(&mut self.body, OP_I_ADD, &[u32_ty, next, i2, one]);
        push_inst(&mut self.body, OP_STORE, &[idx_var, next]);
        push_inst(&mut self.body, OP_BRANCH, &[hdr]);
        push_inst(&mut self.body, OP_LABEL, &[merge]);
        Ok(())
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
        let plain_ty = Type::Array { elem: Box::new(elem.clone()), len: Some(len), stride: 0 };
        let plain_spv_ty = self.b.spv_type_for(&plain_ty, false)?;
        let plain_spv = self.b.intern_type(plain_spv_ty.clone())?;
        if len > MAX_UNROLLED_ARRAY_COPY {
            let dst_ptr_ty = self.b.intern_type(SpvType::Ptr(SC_FUNCTION, Box::new(plain_spv_ty)))?;
            let dst_tmp = self.b.alloc_id();
            let dst_e_spv = self.b.spv_type_for(elem, false)?;
            let dst_e_ptr = self.b.intern_type(SpvType::Ptr(SC_FUNCTION, Box::new(dst_e_spv)))?;
            push_inst(&mut self.vars, OP_VARIABLE, &[dst_ptr_ty, dst_tmp, SC_FUNCTION]);
            self.emit_index_loop(len, |ctx, i| {
                let (sac, dac) = (ctx.b.alloc_id(), ctx.b.alloc_id());
                push_inst(&mut ctx.body, OP_ACCESS_CHAIN, &[elem_ptr_ty, sac, ptr_id, i]);
                let v = ctx.load_from_ptr(sac, elem, sc)?;
                push_inst(&mut ctx.body, OP_ACCESS_CHAIN, &[dst_e_ptr, dac, dst_tmp, i]);
                push_inst(&mut ctx.body, OP_STORE, &[dac, v.id]);
                Ok(())
            })?;
            let id = self.b.alloc_id();
            push_inst(&mut self.body, OP_LOAD, &[plain_spv, id, dst_tmp]);
            return Ok(Val { id, ty: plain_ty });
        }
        let mut vals = Vec::with_capacity(len as usize);
        for i in 0..len {
            let idx_id = self.b.intern_const_u32(i)?;
            let ac = self.b.alloc_id();
            push_inst(&mut self.body, OP_ACCESS_CHAIN, &[elem_ptr_ty, ac, ptr_id, idx_id]);
            vals.push(self.load_from_ptr(ac, elem, sc)?.id);
        }
        let id = self.b.alloc_id();
        let mut words = Vec::with_capacity(2 + vals.len());
        words.push(plain_spv);
        words.push(id);
        words.extend_from_slice(&vals);
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &words);
        Ok(Val { id, ty: plain_ty })
    }

    /// Stores a plain SPIR-V value into `ptr_id` in storage class `sc`, converting decorated block
    /// layouts and using structured loops for large fixed arrays so `OpCompositeConstruct` never
    /// exceeds SPIR-V's 16-bit instruction word-count limit.
    pub(super) fn store_value_to_ptr(
        &mut self,
        ptr_id: u32,
        src_id: u32,
        ty: &Type,
        sc: u32,
    ) -> Result<(), WgslError> {
        if !matches!(sc, SC_UNIFORM | SC_STORAGE_BUFFER | SC_PUSH_CONSTANT) {
            push_inst(&mut self.body, OP_STORE, &[ptr_id, src_id]);
            return Ok(());
        }
        if !has_large_array(self.b.module, ty) {
            let store_id = self.convert_layout_for_sc(src_id, ty, sc)?;
            push_inst(&mut self.body, OP_STORE, &[ptr_id, store_id]);
            return Ok(());
        }
        if sc == SC_UNIFORM {
            return Err(WgslError::msg("SPIR-V: cannot store to uniform buffer"));
        }
        match ty {
            Type::Struct(sn) => {
                let sl = self
                    .b
                    .module
                    .struct_layout_for(sn, false)
                    .cloned()
                    .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
                for (i, fl) in sl.fields.iter().enumerate() {
                    let src_f_spv = self.b.intern_type(self.b.spv_type_for(&fl.ty, false)?)?;
                    let ext = self.b.alloc_id();
                    push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[src_f_spv, ext, src_id, i as u32]);
                    let dst_f_spv = self.b.spv_type_for_sc(&fl.ty, sc)?;
                    let dst_f_ptr = self.b.intern_type(SpvType::Ptr(sc, Box::new(dst_f_spv)))?;
                    let idx_id = self.b.intern_const_i32(i as i32)?;
                    let fac = self.b.alloc_id();
                    push_inst(&mut self.body, OP_ACCESS_CHAIN, &[dst_f_ptr, fac, ptr_id, idx_id]);
                    self.store_value_to_ptr(fac, ext, &fl.ty, sc)?;
                }
                Ok(())
            }
            Type::Array { elem, len: Some(n), .. } => {
                if *n == 0 {
                    return Err(WgslError::msg("SPIR-V: cannot store zero-length array"));
                }
                let plain_spv = self.b.spv_type_for(ty, false)?;
                let src_ptr_ty = self.b.intern_type(SpvType::Ptr(SC_FUNCTION, Box::new(plain_spv)))?;
                let src_tmp = self.b.alloc_id();
                push_inst(&mut self.vars, OP_VARIABLE, &[src_ptr_ty, src_tmp, SC_FUNCTION]);
                push_inst(&mut self.body, OP_STORE, &[src_tmp, src_id]);
                let src_e_spv = self.b.spv_type_for(elem, false)?;
                let src_e_tid = self.b.intern_type(src_e_spv.clone())?;
                let src_e_ptr = self.b.intern_type(SpvType::Ptr(SC_FUNCTION, Box::new(src_e_spv)))?;
                let dst_e_spv = self.b.spv_type_for_sc(elem, sc)?;
                let dst_e_ptr = self.b.intern_type(SpvType::Ptr(sc, Box::new(dst_e_spv)))?;
                self.emit_index_loop(*n, |ctx, i| {
                    let (sac, ev, dac) = (ctx.b.alloc_id(), ctx.b.alloc_id(), ctx.b.alloc_id());
                    push_inst(&mut ctx.body, OP_ACCESS_CHAIN, &[src_e_ptr, sac, src_tmp, i]);
                    push_inst(&mut ctx.body, OP_LOAD, &[src_e_tid, ev, sac]);
                    push_inst(&mut ctx.body, OP_ACCESS_CHAIN, &[dst_e_ptr, dac, ptr_id, i]);
                    ctx.store_value_to_ptr(dac, ev, elem, sc)
                })
            }
            Type::Array { len: None, .. } => {
                Err(WgslError::msg("SPIR-V: cannot store runtime-sized array by value"))
            }
            _ => {
                let store_id = self.convert_layout_for_sc(src_id, ty, sc)?;
                push_inst(&mut self.body, OP_STORE, &[ptr_id, store_id]);
                Ok(())
            }
        }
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
    fn convert_layout_for_sc(&mut self, src_id: u32, ty: &Type, sc: u32) -> Result<u32, WgslError> {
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
                if fields.len() > MAX_COMPOSITE_CONSTITUENTS as usize {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: struct '{sn}' exceeds OpCompositeConstruct operand limit"
                    )));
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
                if *n > MAX_COMPOSITE_CONSTITUENTS {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: array length {n} exceeds OpCompositeConstruct operand limit"
                    )));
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