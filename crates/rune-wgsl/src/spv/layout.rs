//! SPIR-V 1.3 block/plain composite layout conversion and loop-backed large-array copies.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use super::fn_emit::{FnCtx, LocalSlot};
use super::*;

/// Appends a SPIR-V instruction with `op` and operand `words` directly into `buf`.
#[inline]
pub(crate) fn push_inst(buf: &mut Vec<u32>, op: u16, words: &[u32]) {
    let wc = words.len() + 1;
    buf.reserve(wc);
    buf.push(((wc as u32) << 16) | u32::from(op));
    buf.extend_from_slice(words);
}

/// Appends a SPIR-V instruction whose operands are `head` followed by `tail` directly into `buf`.
#[inline]
pub(crate) fn push_inst_parts(buf: &mut Vec<u32>, op: u16, head: &[u32], tail: &[u32]) {
    let wc = 1 + head.len() + tail.len();
    debug_assert!(wc <= usize::from(u16::MAX), "SPIR-V instruction word count overflow: {wc}");
    buf.reserve(wc);
    buf.push(((wc as u32) << 16) | u32::from(op));
    buf.extend_from_slice(head);
    buf.extend_from_slice(tail);
}

/// Like [`push_inst_parts`], returning an error instead of silently wrapping SPIR-V's 16-bit
/// instruction word count.
#[inline]
pub(super) fn try_push_inst_parts(
    buf: &mut Vec<u32>,
    op: u16,
    head: &[u32],
    tail: &[u32],
) -> Result<(), WgslError> {
    let wc = 1usize.saturating_add(head.len()).saturating_add(tail.len());
    if wc > usize::from(u16::MAX) {
        return Err(WgslError::msg(format!(
            "SPIR-V: instruction (opcode {op}) word count {wc} exceeds 16-bit limit ({})",
            u16::MAX
        )));
    }
    push_inst_parts(buf, op, head, tail);
    Ok(())
}

/// Appends a SPIR-V instruction whose operands are `head` followed by `count` copies of `val`.
#[inline]
pub(crate) fn push_inst_repeat(buf: &mut Vec<u32>, op: u16, head: &[u32], val: u32, count: usize) {
    let wc = 1 + head.len() + count;
    buf.reserve(wc);
    buf.push(((wc as u32) << 16) | u32::from(op));
    buf.extend_from_slice(head);
    buf.resize(buf.len() + count, val);
}

/// Exact 32-bit word count of a SPIR-V NUL-terminated UTF-8 literal string.
#[inline]
pub(crate) const fn str_word_len(s: &str) -> usize {
    s.len() / 4 + 1
}

/// Packs `s` as little-endian NUL-padded SPIR-V UTF-8 literal words directly into `buf`.
#[inline]
pub(crate) fn push_str_words(buf: &mut Vec<u32>, s: &str) {
    let (chunks, rem) = s.as_bytes().as_chunks::<4>();
    buf.reserve(chunks.len() + 1);
    for &chunk in chunks {
        buf.push(u32::from_le_bytes(chunk));
    }
    let mut tail = [0u8; 4];
    tail[..rem.len()].copy_from_slice(rem);
    buf.push(u32::from_le_bytes(tail));
}

/// Appends a SPIR-V instruction whose operands are `head`, NUL-padded `s`, and `tail`.
#[inline]
pub(crate) fn push_inst_str(buf: &mut Vec<u32>, op: u16, head: &[u32], s: &str, tail: &[u32]) {
    let wc = 1 + head.len() + str_word_len(s) + tail.len();
    buf.reserve(wc);
    buf.push(((wc as u32) << 16) | u32::from(op));
    buf.extend_from_slice(head);
    push_str_words(buf, s);
    buf.extend_from_slice(tail);
}

/// Maximum constituent count that fits in `OpCompositeConstruct`'s 16-bit word count (`65535 - 3`).
pub(super) const MAX_COMPOSITE_CONSTITUENTS: u32 = u16::MAX as u32 - 3;

/// Maximum struct/array nesting depth traversed by SPIR-V composite layout emission.
pub(super) const MAX_COMPOSITE_DEPTH: usize = 64;

/// Fixed arrays longer than this threshold copy via a structured `OpLoopMerge` loop instead of
/// unrolling into `OpCompositeConstruct`.
const MAX_UNROLLED_ARRAY_COPY: u32 = 64;

/// Maximum composite-expansion nodes (struct/array loads, stores, layout conversions, and
/// workgroup zero-init steps) emitted per function, bounding shared struct DAG expansion.
pub(super) const MAX_COMPOSITE_EXPAND_NODES: usize = 16_384;

/// Maximum total function-body SPIR-V words permitted during composite expansion (~8 MiB).
const MAX_COMPOSITE_EXPAND_WORDS: usize = 2 << 20;

/// Iteratively verifies that `root` does not exceed [`MAX_COMPOSITE_DEPTH`] struct/array levels
/// (and rejects cyclic struct graphs), memoizing per-struct subtree heights to avoid DAG blowup.
pub(super) fn check_composite_depth(
    module: &ValidatedModule,
    root: &Type,
) -> Result<(), WgslError> {
    if !matches!(root, Type::Struct(_) | Type::Array { .. }) {
        return Ok(());
    }
    enum Step<'a> {
        Enter(&'a Type, usize),
        LeaveArray,
        LeaveStruct(&'a str, usize),
    }
    let mut stack = vec![Step::Enter(root, 0)];
    let mut heights: HashMap<&str, Option<usize>> = HashMap::new();
    let mut results: Vec<usize> = Vec::new();
    let depth_err = || {
        WgslError::msg(format!(
            "SPIR-V: composite type nesting exceeded maximum depth ({MAX_COMPOSITE_DEPTH})"
        ))
    };
    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(ty, depth) => match ty {
                Type::Array { elem, .. } => {
                    if depth >= MAX_COMPOSITE_DEPTH {
                        return Err(depth_err());
                    }
                    stack.push(Step::LeaveArray);
                    stack.push(Step::Enter(elem, depth + 1));
                }
                Type::Struct(sn) => {
                    if depth >= MAX_COMPOSITE_DEPTH {
                        return Err(depth_err());
                    }
                    match heights.get(sn.as_str()).copied() {
                        Some(None) => return Err(depth_err()),
                        Some(Some(h)) => {
                            if depth.saturating_add(h) > MAX_COMPOSITE_DEPTH {
                                return Err(depth_err());
                            }
                            results.push(h);
                        }
                        None => {
                            let Some(sl) = module.struct_layout(sn) else {
                                results.push(0);
                                continue;
                            };
                            heights.insert(sn.as_str(), None);
                            stack.push(Step::LeaveStruct(sn.as_str(), sl.fields.len()));
                            for f in &sl.fields {
                                stack.push(Step::Enter(&f.ty, depth + 1));
                            }
                        }
                    }
                }
                _ => results.push(0),
            },
            Step::LeaveArray => {
                let h = results.pop().unwrap_or(0);
                results.push(h + 1);
            }
            Step::LeaveStruct(sn, field_count) => {
                let mut h = 0usize;
                for _ in 0..field_count {
                    h = h.max(results.pop().unwrap_or(0) + 1);
                }
                heights.insert(sn, Some(h));
                results.push(h);
            }
        }
    }
    Ok(())
}

/// Returns `(contains_fixed_array, leaf_cost)` for `ty` with `leaf_cost` saturated at
/// `MAX_UNROLLED_ARRAY_COPY + 1`, memoized per struct so nested fixed-array products (e.g.
/// `array<array<u32, 64>, 64>`) and struct DAGs are measured in linear time.
fn array_unroll_cost<'a>(
    module: &'a ValidatedModule,
    ty: &'a Type,
    memo: &mut HashMap<&'a str, (bool, u32)>,
) -> (bool, u32) {
    let cap = MAX_UNROLLED_ARRAY_COPY + 1;
    match ty {
        Type::Array { elem, len: Some(n), .. } => {
            let (_, inner) = array_unroll_cost(module, elem, memo);
            (true, n.saturating_mul(inner.max(1)).min(cap))
        }
        Type::Struct(sn) => {
            if let Some(&cached) = memo.get(sn.as_str()) {
                return cached;
            }
            let mut has_arr = false;
            let mut total = 0u32;
            if let Some(sl) = module.struct_layout(sn) {
                for f in &sl.fields {
                    let (fa, fc) = array_unroll_cost(module, &f.ty, memo);
                    has_arr |= fa;
                    total = total.saturating_add(fc).min(cap);
                }
            }
            let res = (has_arr, total.max(1));
            memo.insert(sn.as_str(), res);
            res
        }
        _ => (false, 1),
    }
}

fn has_large_array(module: &ValidatedModule, ty: &Type) -> bool {
    if check_composite_depth(module, ty).is_err() {
        return false;
    }
    let (has_arr, cost) = array_unroll_cost(module, ty, &mut HashMap::new());
    has_arr && cost > MAX_UNROLLED_ARRAY_COPY
}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn charge_composite_expand(&mut self) -> Result<(), WgslError> {
        let words = self.b.functions.len().saturating_add(self.body.len());
        if self.composite_budget == 0 || words > MAX_COMPOSITE_EXPAND_WORDS {
            return Err(WgslError::msg(
                "SPIR-V: composite expansion exceeded maximum codegen budget",
            ));
        }
        self.composite_budget -= 1;
        Ok(())
    }

    pub(super) fn emit_index_loop(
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
        self.emit_label(hdr);
        push_inst(&mut self.body, OP_LOOP_MERGE, &[merge, cont, 0]);
        push_inst(&mut self.body, OP_BRANCH, &[cond]);
        self.emit_label(cond);
        let (i, cmp) = (self.b.alloc_id(), self.b.alloc_id());
        push_inst(&mut self.body, OP_LOAD, &[u32_ty, i, idx_var]);
        push_inst(&mut self.body, OP_U_LESS_THAN, &[bool_ty, cmp, i, limit]);
        push_inst(&mut self.body, OP_BRANCH_CONDITIONAL, &[cmp, body_lbl, merge]);
        self.emit_label(body_lbl);
        body(self, i)?;
        push_inst(&mut self.body, OP_BRANCH, &[cont]);
        self.emit_label(cont);
        let (i2, next) = (self.b.alloc_id(), self.b.alloc_id());
        push_inst(&mut self.body, OP_LOAD, &[u32_ty, i2, idx_var]);
        push_inst(&mut self.body, OP_I_ADD, &[u32_ty, next, i2, one]);
        push_inst(&mut self.body, OP_STORE, &[idx_var, next]);
        push_inst(&mut self.body, OP_BRANCH, &[hdr]);
        self.emit_label(merge);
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
        self.charge_composite_expand()?;
        check_composite_depth(self.b.module, elem)?;
        let elem_spv = if sc == SC_UNIFORM && let Type::Mat(c, r, s) = *elem && matrix::is_split_uniform_mat(r, s) {
            SpvType::UniformMatCols(c, r, self.b.spv_scalar(s))
        } else {
            self.b.spv_type_for_sc(elem, sc)?
        };
        let elem_ptr_ty = self.b.intern_type(SpvType::Ptr(sc, Box::new(elem_spv)))?;
        let plain_ty = Type::Array { elem: Box::new(elem.clone()), len: Some(len), stride: 0 };
        let plain_spv_ty = self.b.spv_type_for(&plain_ty, false)?;
        let plain_spv = self.b.intern_type(plain_spv_ty.clone())?;
        if len > MAX_UNROLLED_ARRAY_COPY || has_large_array(self.b.module, &plain_ty) {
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
        try_push_inst_parts(&mut self.body, OP_COMPOSITE_CONSTRUCT, &[plain_spv, id], &vals)?;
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
        check_composite_depth(self.b.module, ty)?;
        if !matches!(sc, SC_UNIFORM | SC_STORAGE_BUFFER | SC_PUSH_CONSTANT) {
            push_inst(&mut self.body, OP_STORE, &[ptr_id, src_id]);
            return Ok(());
        }
        self.charge_composite_expand()?;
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

    fn pack_uniform_mat_cols(&mut self, mat_id: u32, c: u8, r: u8, s: Scalar) -> Result<u32, WgslError> {
        let spv_s = self.b.spv_scalar(s);
        let col_ty_id = self.b.intern_type(SpvType::Vec(r, spv_s))?;
        let dst_id = self.b.intern_type(SpvType::UniformMatCols(c, r, spv_s))?;
        let out = self.b.alloc_id();
        let mut w = [0u32; 6];
        (w[0], w[1]) = (dst_id, out);
        for i in 0..usize::from(c) {
            let col = self.b.alloc_id();
            push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[col_ty_id, col, mat_id, i as u32]);
            w[2 + i] = col;
        }
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w[..2 + usize::from(c)]);
        Ok(out)
    }

    /// Converts a plain SPIR-V composite value to the decorated block layout required by `sc`.
    fn convert_layout_for_sc(&mut self, src_id: u32, ty: &Type, sc: u32) -> Result<u32, WgslError> {
        check_composite_depth(self.b.module, ty)?;
        if !matches!(sc, SC_UNIFORM | SC_STORAGE_BUFFER | SC_PUSH_CONSTANT) {
            return Ok(src_id);
        }
        self.charge_composite_expand()?;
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
                    if is_uniform && let Type::Mat(c, r, s) = fl.ty && matrix::is_split_uniform_mat(r, s) {
                        let col_ty_id = self.b.intern_type(SpvType::Vec(r, self.b.spv_scalar(s)))?;
                        for col_i in 0..u32::from(c) {
                            let col = self.b.alloc_id();
                            push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[col_ty_id, col, ext, col_i]);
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
                try_push_inst_parts(&mut self.body, OP_COMPOSITE_CONSTRUCT, &[dst_spv, out], &fields)?;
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
                    let converted = if is_uniform && let Type::Mat(c, r, s) = **elem && matrix::is_split_uniform_mat(r, s) {
                        self.pack_uniform_mat_cols(ext, c, r, s)?
                    } else {
                        self.convert_layout_for_sc(ext, elem, sc)?
                    };
                    elems.push(converted);
                }
                let dst_spv = self.b.intern_type(self.b.spv_type_for_sc(ty, sc)?)?;
                let out = self.b.alloc_id();
                try_push_inst_parts(&mut self.body, OP_COMPOSITE_CONSTRUCT, &[dst_spv, out], &elems)?;
                Ok(out)
            }
            Type::Array { len: None, .. } => {
                Err(WgslError::msg("SPIR-V: cannot store runtime-sized array by value"))
            }
            _ => Ok(src_id),
        }
    }

    fn emit_lvalue_base(&mut self, expr: &Expr) -> Result<(u32, Type), WgslError> {
        if let Some((ptr_id, _, ty, _)) = self.emit_ptr_expr(expr)? {
            return Ok((ptr_id, ty));
        }
        self.emit_lvalue(expr)
    }

    pub(in crate::spv) fn emit_lvalue(
        &mut self,
        expr: &Expr,
    ) -> Result<(u32, Type), WgslError> {
        match expr {
            Expr::Ident(name) => {
                if let Some(slot) = self.locals.get(name) {
                    return match slot {
                        LocalSlot::Var { ptr_id, ty } | LocalSlot::Ptr { ptr_id, ty, .. } => {
                            Ok((*ptr_id, ty.clone()))
                        }
                        _ => Err(WgslError::msg(format!("SPIR-V: cannot assign to '{name}'"))),
                    };
                }
                if let Some(g) = self.b.globals.get(name).cloned() {
                    if g.wrapped_block {
                        if g.storage_class == SC_UNIFORM && matches!(g.ty, Type::Mat(_, r, s) if matrix::is_split_uniform_mat(r, s)) {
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
            Expr::Unary { op: UnOp::Deref, expr } => {
                let (ptr_id, _, ty, _) = self.emit_ptr_expr(expr)?.ok_or_else(|| {
                    WgslError::msg("SPIR-V: cannot dereference non-pointer expression")
                })?;
                Ok((ptr_id, ty))
            }
            Expr::Member { base, field } => {
                let (base_ptr, base_ty) = self.emit_lvalue_base(base)?;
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
                    return Ok((ac, Type::Scalar(*s)));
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
                    if sc == SC_UNIFORM && matches!(fl.ty, Type::Mat(_, r, s) if matrix::is_split_uniform_mat(r, s)) {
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
                let (base_ptr, base_ty) = self.emit_lvalue_base(base)?;
                let sc = self.lvalue_storage_class(base);
                if sc == SC_UNIFORM && matches!(base_ty, Type::Mat(_, r, s) if matrix::is_split_uniform_mat(r, s)) {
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
                let espv = if sc == SC_UNIFORM && let Type::Mat(c, r, s) = elem_ty && matrix::is_split_uniform_mat(r, s) {
                    SpvType::UniformMatCols(c, r, self.b.spv_scalar(s))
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

    pub(in crate::spv) fn lvalue_storage_class(&self, expr: &Expr) -> u32 {
        match expr {
            Expr::Ident(n) => match self.locals.get(n) {
                Some(LocalSlot::HandlePtr { .. }) => SC_UNIFORM_CONSTANT,
                Some(LocalSlot::Ptr { sc, .. }) => *sc,
                Some(_) => SC_FUNCTION,
                None => self.b.globals.get(n).map_or(SC_FUNCTION, |g| g.storage_class),
            },
            Expr::Member { base, .. }
            | Expr::Index { base, .. }
            | Expr::Unary { op: UnOp::Deref | UnOp::AddrOf, expr: base } => {
                self.lvalue_storage_class(base)
            }
            _ => SC_FUNCTION,
        }
    }
}