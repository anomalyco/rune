//! SPIR-V 1.3 structured control-flow emission, short-circuit logical operators,
//! speculative lvalue rollback, and entry-point I/O interface decorations.

#![forbid(unsafe_code)]

use crate::wgsl::ast::{BinOp, Expr, Stmt, SwitchCase};
use crate::wgsl::check::{InterpolationSampling, InterpolationType, Scalar, Type};
use crate::wgsl::spv::matrix::{self, body_branches_to};
use crate::wgsl::spv::{
    DEC_FLAT, OP_BRANCH, OP_BRANCH_CONDITIONAL, OP_DECORATE, OP_LABEL, OP_LOOP_MERGE,
    OP_SELECTION_MERGE, OP_SWITCH, SC_FUNCTION, SC_INPUT, SC_OUTPUT, SC_UNIFORM, SpvBuilder,
    SpvType, Val, field_binding_is_flat, push_inst,
};
use crate::wgsl::{WgslError, WgslStage};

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
pub(in crate::wgsl::spv) const OP_PHI: u16 = 245;
/// SPIR-V `NoPerspective` decoration (13).
pub(in crate::wgsl::spv) const DEC_NO_PERSPECTIVE: u32 = 13;
/// SPIR-V `Centroid` decoration (16).
pub(in crate::wgsl::spv) const DEC_CENTROID: u32 = 16;
/// SPIR-V `Invariant` decoration (18).
pub(in crate::wgsl::spv) const DEC_INVARIANT: u32 = 18;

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
    /// Emits `OpLabel`, updates `cur_label`, and clears the block-scoped composite-const cache so
    /// cached SSA IDs always dominate their uses.
    pub(in crate::wgsl::spv) fn emit_label(&mut self, lbl: u32) {
        self.cur_label = lbl;
        self.const_memo.clear();
        push_inst(&mut self.body, OP_LABEL, &[lbl]);
    }

    /// Captures function-body emission state before a speculative `emit_lvalue` probe.
    pub(in crate::wgsl::spv) fn snapshot_body(&self) -> BodySnapshot {
        BodySnapshot {
            vars_len: self.vars.len(),
            body_len: self.body.len(),
            cur_label: self.cur_label,
            const_memo: self.const_memo.clone(),
        }
    }

    /// Restores function-body emission state after a speculative `emit_lvalue` probe fails.
    pub(in crate::wgsl::spv) fn restore_body(&mut self, snap: BodySnapshot) {
        self.vars.truncate(snap.vars_len);
        self.body.truncate(snap.body_len);
        self.cur_label = snap.cur_label;
        self.const_memo = snap.const_memo;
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
                Expr::Ident(name) => break name.as_str(),
                _ => return None,
            }
        };
        let (mut ty, sc) = if let Some(slot) = self.locals.get(root) {
            match slot {
                LocalSlot::Var { ty, .. } => (PlaceTy::Ref(ty), SC_FUNCTION),
                _ => return None,
            }
        } else if let Some(g) = self.b.globals.get(root) {
            if g.wrapped_block
                && g.storage_class == SC_UNIFORM
                && matches!(g.ty, Type::Mat(_, 2, _))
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
                    if is_uniform && matches!(fl.ty, Type::Mat(_, 2, _)) {
                        return None;
                    }
                    PlaceTy::Ref(&fl.ty)
                }
                (PlaceStep::Index, PlaceTy::Ref(Type::Mat(_, 2, _))) if is_uniform => return None,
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
    pub(in crate::wgsl::spv) fn is_addressable_uniform_field(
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
    /// to avoid exponential rollback on nested indexed swizzles and keeping a rollback guard if
    /// `emit_lvalue` still returns `Err`.
    pub(super) fn try_load_place(&mut self, expr: &Expr) -> Result<Option<Val>, WgslError> {
        if !self.is_addressable_place(expr) {
            return Ok(None);
        }
        let snap = self.snapshot_body();
        match self.emit_lvalue(expr) {
            Ok((ptr_id, ty)) => {
                let sc = self.lvalue_storage_class(expr);
                self.load_from_ptr(ptr_id, &ty, sc).map(Some)
            }
            Err(_) => {
                self.restore_body(snap);
                Ok(None)
            }
        }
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
        let saved = self.locals.clone();
        let then_res = self.emit_block(then_body);
        self.locals = saved;
        then_res?;
        let then_term = self.terminated;
        if !then_term {
            push_inst(&mut self.body, OP_BRANCH, &[merge_lbl]);
        }

        let else_term = if let Some(eb) = else_body {
            self.emit_label(else_lbl);
            self.terminated = false;
            let saved_e = self.locals.clone();
            let else_res = self.emit_block(eb);
            self.locals = saved_e;
            else_res?;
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
        let saved = self.locals.clone();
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
            let saved_body = self.locals.clone();
            self.loop_stack.push((merge_lbl, cont_lbl));
            let body_res = self.emit_block(body);
            self.loop_stack.pop();
            self.locals = saved_body;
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
        self.locals = saved;
        res
    }

    pub(super) fn emit_loop(
        &mut self,
        body: &[Stmt],
        continuing: Option<&[Stmt]>,
    ) -> Result<(), WgslError> {
        let saved = self.locals.clone();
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
        self.locals = saved;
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
        let mut sw_words = vec![sel.id, default_lbl];
        for (c, &lbl) in cases.iter().zip(&case_lbls) {
            for s_expr in &c.selectors {
                let lit = matrix::eval_switch_selector(self.b.module, &self.locals, s_expr, signed)?;
                sw_words.push(lit);
                sw_words.push(lbl);
            }
        }
        push_inst(&mut self.body, OP_SELECTION_MERGE, &[merge_lbl, 0]);
        push_inst(&mut self.body, OP_SWITCH, &sw_words);
        let enclosing_cont = self.loop_stack.last().map(|&(_, c)| c);
        self.loop_stack.push((merge_lbl, enclosing_cont.unwrap_or(merge_lbl)));
        let cases_start = self.body.len();
        let cases_res = (|| -> Result<(), WgslError> {
            for (c, &lbl) in cases.iter().zip(&case_lbls) {
                self.emit_label(lbl);
                self.terminated = false;
                let saved = self.locals.clone();
                let r = self.emit_block(&c.body);
                self.locals = saved;
                r?;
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
