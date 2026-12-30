//! SPIR-V 1.3 structured control-flow emission, short-circuit logical operators,
//! speculative lvalue rollback, and entry-point I/O interface decorations.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::ast::{
    AttrArg, Attribute, BinOp, Expr, Literal, Stmt, SwitchCase, TemplateArg, UnOp,
};
use crate::check::{FieldBinding, InterpolationSampling, InterpolationType, Scalar, Type};
use crate::spv::matrix::{self, body_branches_to};
use crate::spv::{
    BI_FRAG_COORD, BI_FRAG_DEPTH, BI_FRONT_FACING, BI_GLOBAL_INVOCATION_ID, BI_INSTANCE_INDEX,
    BI_LOCAL_INVOCATION_ID, BI_LOCAL_INVOCATION_INDEX, BI_NUM_WORKGROUPS, BI_POSITION,
    BI_SAMPLE_ID, BI_SAMPLE_MASK, BI_VERTEX_INDEX, BI_VIEW_INDEX, BI_WORKGROUP_ID, DEC_BUILTIN, DEC_FLAT,
    DEC_INDEX, DEC_LOCATION, IoField, OP_BRANCH, OP_BRANCH_CONDITIONAL, OP_COMPOSITE_CONSTRUCT,
    OP_COMPOSITE_EXTRACT, OP_DECORATE, OP_LABEL, OP_LOAD, OP_LOGICAL_AND, OP_LOGICAL_OR,
    OP_LOOP_MERGE, OP_SELECTION_MERGE, OP_STORE, OP_SWITCH, OP_VARIABLE, SC_FUNCTION, SC_INPUT,
    SC_OUTPUT, SC_UNIFORM, SpvBuilder, SpvType, Val, push_inst,
};
use crate::{WgslError, WgslStage};

use super::{BodySnapshot, FnCtx, LocalSlot};

enum PlaceStep<'e> {
    Member(&'e str),
    Index,
}

enum PlaceTy<'s> {
    Ref(&'s Type),
    Vec,
    Scalar,
}

/// SPIR-V `OpPhi` opcode (245).
pub(in crate::spv) const OP_PHI: u16 = 245;
/// SPIR-V `NoPerspective` decoration (13).
pub(in crate::spv) const DEC_NO_PERSPECTIVE: u32 = 13;
/// SPIR-V `Centroid` decoration (16).
pub(in crate::spv) const DEC_CENTROID: u32 = 16;
/// SPIR-V `Invariant` decoration (18).
pub(in crate::spv) const DEC_INVARIANT: u32 = 18;

struct UndoLog<V> {
    entries: Vec<(String, Option<V>)>,
    depth: usize,
}

impl<V> Default for UndoLog<V> {
    fn default() -> Self {
        Self { entries: Vec::new(), depth: 0 }
    }
}

impl<V> UndoLog<V> {
    fn enter(&mut self) -> usize {
        self.depth += 1;
        self.entries.len()
    }

    fn leave(&mut self, map: &mut HashMap<String, V>, mark: usize) {
        self.depth -= 1;
        while self.entries.len() > mark {
            let Some((key, prev)) = self.entries.pop() else { break };
            if let Some(val) = prev {
                map.insert(key, val);
            } else {
                map.remove(&key);
            }
        }
    }

    fn commit(&mut self, mark: usize) {
        self.depth -= 1;
        if self.depth == 0 {
            self.entries.truncate(mark);
        }
    }

    fn insert(&mut self, map: &mut HashMap<String, V>, key: &str, val: V) {
        if let Some(existing) = map.get_mut(key) {
            let prev = std::mem::replace(existing, val);
            if self.depth > 0 {
                self.entries.push((key.to_owned(), Some(prev)));
            }
        } else {
            map.insert(key.to_owned(), val);
            if self.depth > 0 {
                self.entries.push((key.to_owned(), None));
            }
        }
    }

    fn clear(&mut self, map: &mut HashMap<String, V>) {
        if self.depth > 0 {
            self.entries.extend(map.drain().map(|(k, v)| (k, Some(v))));
        } else {
            map.clear();
        }
    }
}

/// LIFO undo logs for scoped `FnCtx::locals` bindings and speculative `FnCtx::const_memo` probes.
#[derive(Default)]
pub(super) struct ScopeLogs {
    locals: UndoLog<LocalSlot>,
    const_memo: UndoLog<Val>,
}

/// Validated `@interpolate` and `@invariant` attributes for an entry-point I/O variable.
#[derive(Clone, Copy, Default)]
pub(super) struct IoDecor {
    pub(super) interpolation: Option<InterpolationType>,
    pub(super) sampling: Option<InterpolationSampling>,
    pub(super) invariant: bool,
}

/// Emits SPIR-V interpolation and invariance decorations for an entry-point I/O variable.
///
/// Interpolation decorations (`Flat`, `NoPerspective`, `Centroid`) are valid only on inter-stage
/// vertex outputs and fragment inputs; `Flat` is skipped on fragment integer inputs because
/// `emit_io_var` already attaches it. `Invariant` is emitted only on vertex outputs.
pub(super) fn decorate_io_attrs(
    b: &mut SpvBuilder<'_>,
    var_id: u32,
    sc: u32,
    stage: WgslStage,
    ty: &Type,
    decor: IoDecor,
) {
    let is_inter_stage = (stage == WgslStage::Vertex && sc == SC_OUTPUT)
        || (stage == WgslStage::Fragment && sc == SC_INPUT);
    if is_inter_stage {
        match decor.interpolation {
            Some(InterpolationType::Flat) => {
                let already_flat =
                    sc == SC_INPUT && stage == WgslStage::Fragment && field_binding_is_flat(ty);
                if !already_flat {
                    push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_FLAT]);
                }
            }
            Some(InterpolationType::Linear) => {
                push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_NO_PERSPECTIVE]);
            }
            Some(InterpolationType::Perspective) | None => {}
        }
        if decor.sampling == Some(InterpolationSampling::Centroid) {
            push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_CENTROID]);
        }
    }
    if stage == WgslStage::Vertex && sc == SC_OUTPUT && decor.invariant {
        push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_INVARIANT]);
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    fn enter_local_scope(&mut self) -> usize {
        self.scope.locals.enter()
    }

    fn leave_local_scope(&mut self, mark: usize) {
        self.scope.locals.leave(&mut self.locals, mark);
    }

    /// Emits `stmts` inside a nested lexical scope, unwinding local bindings on both `Ok` and
    /// `Err`.
    pub(super) fn emit_scoped_block(&mut self, stmts: &[Stmt]) -> Result<(), WgslError> {
        let mark = self.enter_local_scope();
        let res = self.emit_block(stmts);
        self.leave_local_scope(mark);
        res
    }

    /// Binds a function-local symbol, recording an undo entry when inside a nested lexical scope.
    pub(super) fn bind_local(&mut self, name: &str, slot: LocalSlot) {
        self.scope.locals.insert(&mut self.locals, name, slot);
    }

    /// Caches a module-level constant SSA value for the current block, recording an undo entry
    /// while a speculative body snapshot is active.
    pub(in crate::spv) fn record_const_memo(&mut self, name: &str, val: Val) {
        self.scope.const_memo.insert(&mut self.const_memo, name, val);
    }

    /// Emits `OpLabel`, updates `cur_label`, and clears the block-scoped composite-const cache so
    /// cached SSA IDs always dominate their uses.
    pub(in crate::spv) fn emit_label(&mut self, lbl: u32) {
        self.cur_label = lbl;
        self.scope.const_memo.clear(&mut self.const_memo);
        push_inst(&mut self.body, OP_LABEL, &[lbl]);
    }

    /// Captures function-body emission state before a speculative `emit_lvalue` probe.
    ///
    /// Every snapshot must be paired with either [`Self::restore_body`] or [`Self::commit_body`].
    #[must_use]
    pub(in crate::spv) fn snapshot_body(&mut self) -> BodySnapshot {
        BodySnapshot {
            vars_len: self.vars.len(),
            body_len: self.body.len(),
            cur_label: self.cur_label,
            const_memo_mark: self.scope.const_memo.enter(),
        }
    }

    /// Restores function-body emission state after a speculative `emit_lvalue` probe fails.
    pub(in crate::spv) fn restore_body(&mut self, snap: BodySnapshot) {
        self.vars.truncate(snap.vars_len);
        self.body.truncate(snap.body_len);
        self.cur_label = snap.cur_label;
        self.scope.const_memo.leave(&mut self.const_memo, snap.const_memo_mark);
    }

    /// Accepts a speculative `emit_lvalue` probe and drops its undo entries once no outer snapshot
    /// remains active.
    pub(in crate::spv) fn commit_body(&mut self, snap: BodySnapshot) {
        self.scope.const_memo.commit(snap.const_memo_mark);
    }

    /// Walks `expr` iteratively from root to leaf without emitting instructions or evaluating
    /// index sub-expressions, returning its place type and storage class iff `emit_lvalue` can
    /// address it.
    fn probe_place_ty<'s>(&'s self, expr: &Expr) -> Option<(PlaceTy<'s>, u32)> {
        let mut steps = Vec::new();
        let mut cur = expr;
        let root = loop {
            match cur {
                Expr::Member { base, field } => {
                    steps.push(PlaceStep::Member(field.as_str()));
                    cur = base;
                }
                Expr::Index { base, .. } => {
                    steps.push(PlaceStep::Index);
                    cur = base;
                }
                Expr::Unary { op: UnOp::Deref | UnOp::AddrOf, expr: inner } => cur = inner,
                Expr::Ident(name) => break name.as_str(),
                _ => return None,
            }
        };
        let (mut ty, sc) = if let Some(slot) = self.locals.get(root) {
            match slot {
                LocalSlot::Var { ty, .. } => (PlaceTy::Ref(ty), SC_FUNCTION),
                LocalSlot::Ptr { ty, sc, .. } => (PlaceTy::Ref(ty), *sc),
                _ => return None,
            }
        } else if let Some(g) = self.b.globals.get(root) {
            if g.wrapped_block
                && g.storage_class == SC_UNIFORM
                && matches!(g.ty, Type::Mat(_, r, s) if matrix::is_split_uniform_mat(r, s))
            {
                return None;
            }
            (PlaceTy::Ref(&g.ty), g.storage_class)
        } else {
            return None;
        };
        let is_uniform = sc == SC_UNIFORM;
        for step in steps.into_iter().rev() {
            ty = match (step, ty) {
                (PlaceStep::Member(field), PlaceTy::Ref(Type::Struct(sn))) => {
                    let sl = self.b.module.struct_layout_for(sn, is_uniform)?;
                    let fl = sl.fields.iter().find(|f| f.name == field)?;
                    if is_uniform && matches!(fl.ty, Type::Mat(_, r, s) if matrix::is_split_uniform_mat(r, s)) {
                        return None;
                    }
                    PlaceTy::Ref(&fl.ty)
                }
                (PlaceStep::Index, PlaceTy::Ref(Type::Mat(_, r, s))) if is_uniform && matrix::is_split_uniform_mat(*r, *s) => return None,
                (PlaceStep::Index, PlaceTy::Ref(Type::Array { elem, .. })) => PlaceTy::Ref(elem),
                (PlaceStep::Index, PlaceTy::Ref(Type::Vec(..)) | PlaceTy::Vec) => PlaceTy::Scalar,
                (PlaceStep::Index, PlaceTy::Ref(Type::Mat(..))) => PlaceTy::Vec,
                _ => return None,
            };
        }
        Some((ty, sc))
    }

    /// Returns `true` if `expr` is addressable by `emit_lvalue` without emitting instructions or
    /// evaluating index sub-expressions.
    pub(super) fn is_addressable_place(&self, expr: &Expr) -> bool {
        self.probe_place_ty(expr).is_some()
    }

    /// Returns `true` if `base` is an addressable uniform struct containing `field`.
    pub(in crate::spv) fn is_addressable_uniform_field(
        &self,
        base: &Expr,
        field: &str,
    ) -> bool {
        matches!(
            self.probe_place_ty(base),
            Some((PlaceTy::Ref(Type::Struct(sn)), SC_UNIFORM))
                if self
                    .b
                    .module
                    .struct_layout_for(sn, true)
                    .is_some_and(|sl| sl.fields.iter().any(|f| f.name == field))
        )
    }

    /// Attempts to address and load `expr` directly, skipping non-addressable expressions up front
    /// and propagating genuine emission errors instead of rolling back into value evaluation.
    pub(super) fn try_load_place(&mut self, expr: &Expr) -> Result<Option<Val>, WgslError> {
        if !self.is_addressable_place(expr) {
            return Ok(None);
        }
        let (ptr_id, ty) = self.emit_lvalue(expr)?;
        let sc = self.lvalue_storage_class(expr);
        self.load_from_ptr(ptr_id, &ty, sc).map(Some)
    }

    /// Emits short-circuiting `&&` or `||` using `OpSelectionMerge`, `OpBranchConditional`, and
    /// `OpPhi` with the actual predecessor block labels after evaluating `left` and `right`.
    pub(super) fn emit_short_circuit(
        &mut self,
        op: BinOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<Val, WgslError> {
        let bool_ty_wgsl = Type::Scalar(Scalar::Bool);
        let l = self.emit_expr(left, Some(&bool_ty_wgsl))?;
        if l.ty != bool_ty_wgsl {
            return Err(WgslError::msg(format!(
                "SPIR-V: logical {op:?} left operand must be bool, got {:?}",
                l.ty
            )));
        }
        let lhs_end_lbl = self.cur_label;
        let rhs_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        let is_or = op == BinOp::LogOr;
        let (true_lbl, false_lbl) = if is_or { (merge_lbl, rhs_lbl) } else { (rhs_lbl, merge_lbl) };
        push_inst(&mut self.body, OP_SELECTION_MERGE, &[merge_lbl, 0]);
        push_inst(&mut self.body, OP_BRANCH_CONDITIONAL, &[l.id, true_lbl, false_lbl]);

        self.emit_label(rhs_lbl);
        let r = self.emit_expr(right, Some(&bool_ty_wgsl))?;
        if r.ty != bool_ty_wgsl {
            return Err(WgslError::msg(format!(
                "SPIR-V: logical {op:?} right operand must be bool, got {:?}",
                r.ty
            )));
        }
        let rhs_end_lbl = self.cur_label;
        push_inst(&mut self.body, OP_BRANCH, &[merge_lbl]);

        self.emit_label(merge_lbl);
        let bool_ty = self.b.intern_type(SpvType::Bool)?;
        let short_const_id = self.b.intern_const_bool(is_or)?;
        let id = self.b.alloc_id();
        push_inst(
            &mut self.body,
            OP_PHI,
            &[bool_ty, id, short_const_id, lhs_end_lbl, r.id, rhs_end_lbl],
        );
        Ok(Val { id, ty: bool_ty_wgsl })
    }

    pub(super) fn emit_if(
        &mut self,
        cond: &Expr,
        then_body: &[Stmt],
        else_body: Option<&[Stmt]>,
    ) -> Result<(), WgslError> {
        let c = self.emit_expr(cond, Some(&Type::Scalar(Scalar::Bool)))?;
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        let else_lbl = if else_body.is_some() { self.b.alloc_id() } else { merge_lbl };
        push_inst(&mut self.body, OP_SELECTION_MERGE, &[merge_lbl, 0]);
        push_inst(&mut self.body, OP_BRANCH_CONDITIONAL, &[c.id, then_lbl, else_lbl]);

        self.emit_label(then_lbl);
        self.terminated = false;
        self.emit_scoped_block(then_body)?;
        let then_term = self.terminated;
        if !then_term {
            push_inst(&mut self.body, OP_BRANCH, &[merge_lbl]);
        }

        let else_term = if let Some(eb) = else_body {
            self.emit_label(else_lbl);
            self.terminated = false;
            self.emit_scoped_block(eb)?;
            let et = self.terminated;
            if !et {
                push_inst(&mut self.body, OP_BRANCH, &[merge_lbl]);
            }
            et
        } else {
            false
        };

        self.emit_label(merge_lbl);
        if then_term && else_term {
            self.emit_unreachable_return()?;
        } else {
            self.terminated = false;
        }
        Ok(())
    }

    pub(super) fn emit_for_loop(
        &mut self,
        init: Option<&Stmt>,
        cond: Option<&Expr>,
        update: Option<&Stmt>,
        body: &[Stmt],
    ) -> Result<(), WgslError> {
        let mark = self.enter_local_scope();
        let res = (|| -> Result<(), WgslError> {
            if let Some(init_s) = init {
                self.emit_stmt(init_s)?;
            }
            let header_lbl = self.b.alloc_id();
            let cond_lbl = self.b.alloc_id();
            let body_lbl = self.b.alloc_id();
            let cont_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            push_inst(&mut self.body, OP_BRANCH, &[header_lbl]);
            self.emit_label(header_lbl);
            // SPIR-V 1.3 requires OpLoopMerge to IMMEDIATELY precede the block terminator.
            push_inst(&mut self.body, OP_LOOP_MERGE, &[merge_lbl, cont_lbl, 0]);
            if let Some(cond_e) = cond {
                push_inst(&mut self.body, OP_BRANCH, &[cond_lbl]);
                self.emit_label(cond_lbl);
                let c = self.emit_expr(cond_e, Some(&Type::Scalar(Scalar::Bool)))?;
                push_inst(&mut self.body, OP_BRANCH_CONDITIONAL, &[c.id, body_lbl, merge_lbl]);
            } else {
                push_inst(&mut self.body, OP_BRANCH, &[body_lbl]);
            }
            self.emit_label(body_lbl);
            self.terminated = false;
            self.loop_stack.push((merge_lbl, cont_lbl));
            let body_res = self.emit_scoped_block(body);
            self.loop_stack.pop();
            body_res?;
            if !self.terminated {
                push_inst(&mut self.body, OP_BRANCH, &[cont_lbl]);
            }
            self.emit_label(cont_lbl);
            self.terminated = false;
            if let Some(upd_s) = update {
                self.emit_stmt(upd_s)?;
            }
            push_inst(&mut self.body, OP_BRANCH, &[header_lbl]);
            self.emit_label(merge_lbl);
            self.terminated = false;
            Ok(())
        })();
        self.leave_local_scope(mark);
        res
    }

    pub(super) fn emit_loop(
        &mut self,
        body: &[Stmt],
        continuing: Option<&[Stmt]>,
    ) -> Result<(), WgslError> {
        let mark = self.enter_local_scope();
        let res = (|| -> Result<(), WgslError> {
            let header_lbl = self.b.alloc_id();
            let body_lbl = self.b.alloc_id();
            let cont_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            push_inst(&mut self.body, OP_BRANCH, &[header_lbl]);
            self.emit_label(header_lbl);
            push_inst(&mut self.body, OP_LOOP_MERGE, &[merge_lbl, cont_lbl, 0]);
            push_inst(&mut self.body, OP_BRANCH, &[body_lbl]);
            self.emit_label(body_lbl);
            self.terminated = false;
            self.loop_stack.push((merge_lbl, cont_lbl));
            let body_res = self.emit_block(body);
            self.loop_stack.pop();
            body_res?;
            if !self.terminated {
                push_inst(&mut self.body, OP_BRANCH, &[cont_lbl]);
            }
            self.emit_label(cont_lbl);
            self.terminated = false;
            if let Some(cont) = continuing {
                // SPIR-V 1.3 requires the continue block's `break if cond;` exit to be a
                // direct `OpBranchConditional %cond %merge %header` back-edge terminator.
                let break_if_cond = match cont.last() {
                    Some(Stmt::If { cond, then_body, else_body: None, .. })
                        if matches!(then_body.as_slice(), [Stmt::Break(_)]) =>
                    {
                        Some(cond)
                    }
                    _ => None,
                };
                let prefix = if break_if_cond.is_some() { &cont[..cont.len() - 1] } else { cont };
                self.loop_stack.push((merge_lbl, cont_lbl));
                let cont_res = self.emit_block(prefix);
                self.loop_stack.pop();
                cont_res?;
                if let Some(cond) = break_if_cond
                    && !self.terminated
                {
                    let c = self.emit_expr(cond, Some(&Type::Scalar(Scalar::Bool)))?;
                    push_inst(&mut self.body, OP_BRANCH_CONDITIONAL, &[c.id, merge_lbl, header_lbl]);
                    self.terminated = true;
                }
            }
            if !self.terminated {
                push_inst(&mut self.body, OP_BRANCH, &[header_lbl]);
            }
            self.emit_label(merge_lbl);
            self.terminated = false;
            Ok(())
        })();
        self.leave_local_scope(mark);
        res
    }

    pub(super) fn emit_switch(
        &mut self,
        selector: &Expr,
        cases: &[SwitchCase],
    ) -> Result<(), WgslError> {
        let sel = self.emit_expr(selector, None)?;
        let signed = match &sel.ty {
            Type::Scalar(Scalar::I32) => true,
            Type::Scalar(Scalar::U32) => false,
            other => {
                return Err(WgslError::msg(format!(
                    "SPIR-V: switch selector must be i32 or u32, got {other:?}"
                )));
            }
        };
        let merge_lbl = self.b.alloc_id();
        let mut case_lbls = Vec::with_capacity(cases.len());
        let mut default_lbl = merge_lbl;
        for c in cases {
            let lbl = self.b.alloc_id();
            if c.is_default {
                default_lbl = lbl;
            }
            case_lbls.push(lbl);
        }
        let body_start = self.body.len();
        let sel_count: usize = cases.iter().map(|c| c.selectors.len()).sum();
        let sw_wc = 3 + sel_count * 2;
        self.body.reserve(3 + sw_wc);
        push_inst(&mut self.body, OP_SELECTION_MERGE, &[merge_lbl, 0]);
        self.body.push(((sw_wc as u32) << 16) | u32::from(OP_SWITCH));
        self.body.extend_from_slice(&[sel.id, default_lbl]);
        for (c, &lbl) in cases.iter().zip(&case_lbls) {
            for s_expr in &c.selectors {
                match matrix::eval_switch_selector(self.b.module, &self.locals, s_expr, signed) {
                    Ok(lit) => self.body.extend_from_slice(&[lit, lbl]),
                    Err(err) => {
                        self.body.truncate(body_start);
                        return Err(err);
                    }
                }
            }
        }
        let enclosing_cont = self.loop_stack.last().map(|&(_, c)| c);
        self.loop_stack.push((merge_lbl, enclosing_cont.unwrap_or(merge_lbl)));
        let cases_start = self.body.len();
        let cases_res = (|| -> Result<(), WgslError> {
            for (c, &lbl) in cases.iter().zip(&case_lbls) {
                self.emit_label(lbl);
                self.terminated = false;
                self.emit_scoped_block(&c.body)?;
                if !self.terminated {
                    push_inst(&mut self.body, OP_BRANCH, &[merge_lbl]);
                }
            }
            Ok(())
        })();
        self.loop_stack.pop();
        cases_res?;
        self.emit_label(merge_lbl);
        if default_lbl != merge_lbl && !body_branches_to(&self.body[cases_start..], merge_lbl) {
            self.emit_unreachable_return()?;
        } else {
            self.terminated = false;
        }
        Ok(())
    }
}

fn spv_builtin_id(name: &str, stage: WgslStage) -> Option<u32> {
    match name {
        "position" => Some(if stage == WgslStage::Fragment { BI_FRAG_COORD } else { BI_POSITION }),
        "vertex_index" => Some(BI_VERTEX_INDEX),
        "instance_index" => Some(BI_INSTANCE_INDEX),
        "front_facing" => Some(BI_FRONT_FACING),
        "frag_depth" if stage == WgslStage::Fragment => Some(BI_FRAG_DEPTH),
        "sample_index" if stage == WgslStage::Fragment => Some(BI_SAMPLE_ID),
        "sample_mask" if stage == WgslStage::Fragment => Some(BI_SAMPLE_MASK),
        "view_index" if matches!(stage, WgslStage::Vertex | WgslStage::Fragment) => {
            Some(BI_VIEW_INDEX)
        }
        "num_workgroups" if stage == WgslStage::Compute => Some(BI_NUM_WORKGROUPS),
        "global_invocation_id" => Some(BI_GLOBAL_INVOCATION_ID),
        "local_invocation_id" => Some(BI_LOCAL_INVOCATION_ID),
        "workgroup_id" => Some(BI_WORKGROUP_ID),
        "local_invocation_index" => Some(BI_LOCAL_INVOCATION_INDEX),
        _ => crate::spv::subgroup::builtin_id(name, stage),
    }
}

pub(crate) fn field_binding_is_flat(ty: &Type) -> bool {
    matches!(ty, Type::Scalar(Scalar::I32 | Scalar::U32) | Type::Vec(_, Scalar::I32 | Scalar::U32))
}

pub(super) fn is_sample_mask(binding: &FieldBinding) -> bool {
    matches!(binding, FieldBinding::Builtin(n) if n == "sample_mask")
}

pub(super) fn is_local_inv_index(binding: &FieldBinding, ty: &Type) -> bool {
    matches!(binding, FieldBinding::Builtin(n) if n == "local_invocation_index")
        && *ty == Type::Scalar(Scalar::U32)
}

fn sample_mask_spv_type() -> SpvType {
    SpvType::Array { elem: Box::new(SpvType::U32), len: Some(1), stride: None }
}

fn validate_builtin_io(name: &str, sc: u32, ty: &Type) -> Result<(), WgslError> {
    match name {
        "sample_index" if sc != SC_INPUT => {
            Err(WgslError::msg("SPIR-V: @builtin(sample_index) is only valid on fragment inputs"))
        }
        "sample_index" if *ty != Type::Scalar(Scalar::U32) => {
            Err(WgslError::msg("SPIR-V: @builtin(sample_index) requires type u32"))
        }
        "sample_mask" if *ty != Type::Scalar(Scalar::U32) => {
            Err(WgslError::msg("SPIR-V: @builtin(sample_mask) requires type u32"))
        }
        "view_index" if sc != SC_INPUT => Err(WgslError::msg(
            "SPIR-V: @builtin(view_index) is only valid on vertex or fragment inputs",
        )),
        "view_index" if *ty != Type::Scalar(Scalar::U32) => {
            Err(WgslError::msg("SPIR-V: @builtin(view_index) requires type u32"))
        }
        "num_workgroups" if sc != SC_INPUT => {
            Err(WgslError::msg("SPIR-V: @builtin(num_workgroups) is only valid on compute inputs"))
        }
        "num_workgroups" if *ty != Type::Vec(3, Scalar::U32) => {
            Err(WgslError::msg("SPIR-V: @builtin(num_workgroups) requires type vec3<u32>"))
        }
        _ => crate::spv::subgroup::validate_builtin_io(name, sc, ty),
    }
}

pub(crate) fn emit_io_var(
    b: &mut SpvBuilder<'_>,
    sc: u32,
    ty: &Type,
    binding: &FieldBinding,
    stage: WgslStage,
) -> Result<u32, WgslError> {
    let builtin_id = match binding {
        FieldBinding::Builtin(name) => {
            let bi = spv_builtin_id(name, stage)
                .ok_or_else(|| WgslError::msg(format!("SPIR-V: unsupported builtin '{name}'")))?;
            validate_builtin_io(name, sc, ty)?;
            Some((name.as_str(), bi))
        }
        FieldBinding::Location { .. } => None,
    };
    let spv_ty =
        if is_sample_mask(binding) { sample_mask_spv_type() } else { b.spv_type_for(ty, false)? };
    let ptr_ty = b.intern_type(SpvType::Ptr(sc, Box::new(spv_ty)))?;
    let var_id = b.alloc_id();
    push_inst(&mut b.types_consts, OP_VARIABLE, &[ptr_ty, var_id, sc]);
    if let Some((name, bi)) = builtin_id {
        push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_BUILTIN, bi]);
        if name == "sample_index" {
            b.need_sample_rate_shading = true;
            if stage == WgslStage::Fragment {
                push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_FLAT]);
            }
        } else if name == "sample_mask" && sc == SC_INPUT && stage == WgslStage::Fragment {
            push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_FLAT]);
        } else if name == "view_index" {
            b.need_multi_view = true;
            if stage == WgslStage::Fragment {
                push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_FLAT]);
            }
        } else {
            crate::spv::subgroup::decorate_builtin(b, var_id, name, stage);
        }
    } else if let FieldBinding::Location { location, blend_src } = binding {
        push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_LOCATION, *location]);
        if let Some(idx) = blend_src {
            if stage != WgslStage::Fragment || sc != SC_OUTPUT {
                return Err(WgslError::msg("SPIR-V: @blend_src is only valid on fragment outputs"));
            }
            if *idx > 1 {
                return Err(WgslError::msg(format!("SPIR-V: @blend_src index {idx} must be 0 or 1")));
            }
            push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_INDEX, *idx]);
        }
        if sc == SC_INPUT && stage == WgslStage::Fragment && field_binding_is_flat(ty) {
            push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_FLAT]);
        }
    }
    Ok(var_id)
}

pub(in crate::spv) fn load_io_input(
    b: &mut SpvBuilder<'_>,
    preload: &mut Vec<u32>,
    vid: u32,
    ty: &Type,
    binding: &FieldBinding,
) -> Result<u32, WgslError> {
    let fty_id = b.intern_type(b.spv_type_for(ty, false)?)?;
    if is_sample_mask(binding) {
        let arr_ty = b.intern_type(sample_mask_spv_type())?;
        let arr_val = b.alloc_id();
        push_inst(preload, OP_LOAD, &[arr_ty, arr_val, vid]);
        let elem = b.alloc_id();
        push_inst(preload, OP_COMPOSITE_EXTRACT, &[fty_id, elem, arr_val, 0]);
        return Ok(elem);
    }
    let loaded = b.alloc_id();
    push_inst(preload, OP_LOAD, &[fty_id, loaded, vid]);
    Ok(loaded)
}

pub(super) fn store_io_output(
    b: &mut SpvBuilder<'_>,
    body: &mut Vec<u32>,
    field: &IoField,
    val_id: u32,
) -> Result<(), WgslError> {
    let store_val = if field.sample_mask {
        let arr_ty = b.intern_type(sample_mask_spv_type())?;
        let wrapped = b.alloc_id();
        push_inst(body, OP_COMPOSITE_CONSTRUCT, &[arr_ty, wrapped, val_id]);
        wrapped
    } else {
        val_id
    };
    push_inst(body, OP_STORE, &[field.var_id, store_val]);
    Ok(())
}

pub(super) fn attr_to_binding(attrs: &[Attribute]) -> Option<FieldBinding> {
    for a in attrs {
        if a.name == "builtin"
            && let Some(AttrArg::Ident(b)) = a.args.first()
        {
            return Some(FieldBinding::Builtin(b.clone()));
        }
        if a.name == "location"
            && let Some(AttrArg::Expr(Expr::Lit(Literal::Int(loc, _)))) = a.args.first()
        {
            return Some(FieldBinding::Location { location: *loc as u32, blend_src: None });
        }
    }
    None
}

pub(super) fn expr_logical_op(root: &Expr) -> Option<(u16, bool)> {
    let mut stack = vec![root];
    while let Some(expr) = stack.pop() {
        match expr {
            Expr::Binary { op: BinOp::LogAnd, .. } => return Some((OP_LOGICAL_AND, true)),
            Expr::Binary { op: BinOp::LogOr, .. } => return Some((OP_LOGICAL_OR, false)),
            Expr::Binary { left, right, .. } => {
                stack.push(right);
                stack.push(left);
            }
            Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => stack.push(expr),
            Expr::Index { base, index } => {
                stack.push(index);
                stack.push(base);
            }
            Expr::Call { template_args, args, .. } => {
                for arg in template_args {
                    if let TemplateArg::Expr(e) = arg {
                        stack.push(e);
                    }
                }
                stack.extend(args);
            }
            Expr::Lit(_) | Expr::Ident(_) => {}
        }
    }
    None
}
