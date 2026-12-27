//! SPIR-V 1.3 function body, statement, expression, and GLSL.std.450 builtin code generator.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::*;
use super::calls::{is_float, is_handle_type};
use super::texture::LocalConst;
use crate::check::{FieldBinding, Scalar, Type};
use crate::{WgslError, WgslStage};

#[path = "flow.rs"]
mod flow;
pub(super) use self::flow::load_io_input;
pub(crate) use self::flow::{emit_io_var, field_binding_is_flat};
#[cfg(test)]
pub(super) use self::flow::{DEC_CENTROID, DEC_INVARIANT, DEC_NO_PERSPECTIVE, OP_PHI};

const MAX_SPV_DEPTH: usize = 256;

/// Evaluated function-local integer `const` value retained for `switch` selector resolution.
#[derive(Clone, Copy)]
pub(super) struct LocalInt {
    pub(super) val: i64,
    pub(super) unsigned: bool,
}

/// Saved function-body emitter state for rolling back speculative `emit_lvalue` probes.
pub(super) struct BodySnapshot {
    vars_len: usize,
    body_len: usize,
    cur_label: u32,
    const_memo_mark: usize,
}

#[derive(Clone)]
pub(super) enum LocalSlot {
    /// Immutable SSA value (`let` or function parameter).
    Value(Val),
    /// Function-local `const` retaining its evaluated integer/offset value for shadowing checks.
    Const { val: Val, cval: Option<LocalConst>, ival: Option<LocalInt> },
    /// Mutable `OpVariable ... Function` pointer.
    Var { ptr_id: u32, ty: Type },
    /// `OpTypePointer UniformConstant` handle parameter (texture or sampler passed to helper fn).
    HandlePtr { ptr_id: u32, ty: Type, arrayed: bool, ms: bool },
    /// `OpTypePointer` helper parameter or local pointer alias.
    Ptr { ptr_id: u32, sc: u32, ty: Type, is_mem_obj: bool },
}

pub(super) enum OutputSink {
    None,
    Single(IoField),
    Struct { fields: Vec<IoField> },
}

pub(super) struct FnCtx<'a, 'b> {
    pub(super) has_f16: bool,
    pub(super) b: &'a mut SpvBuilder<'b>,
    pub(super) cur_fn: &'a FnDecl,
    pub(super) vars: Vec<u32>,
    pub(super) body: Vec<u32>,
    pub(super) locals: HashMap<String, LocalSlot>,
    scope: flow::ScopeLogs,
    pub(super) param_ptr_roots: HashSet<u32>,
    pub(super) const_visiting: HashSet<String>,
    pub(super) const_memo: HashMap<String, Val>,
    pub(super) cur_label: u32,
    depth: usize,
    pub(super) ret_ty: Type,
    pub(super) output_sink: OutputSink,
    pub(super) terminated: bool,
    pub(super) composite_budget: usize,
    loop_stack: Vec<(u32, u32)>, // (merge_label, continue_label)
}

pub(crate) fn emit_helper_fn(b: &mut SpvBuilder<'_>, f: &FnDecl) -> Result<(), WgslError> {
    let ret_ty = match &f.return_ty {
        Some(t) => b.resolve_type(t)?,
        None => Type::Void,
    };
    let mut param_tys = Vec::with_capacity(f.params.len());
    let mut spv_param_tys = Vec::with_capacity(f.params.len());
    let mut param_flags = Vec::with_capacity(f.params.len());
    for p in &f.params {
        let pt = b.resolve_type(&p.ty)?;
        let (arrayed, ms) = (is_ast_depth_array_2d(b.module, &p.ty), is_ast_ms_2d(b.module, &p.ty));
        let spt = if is_handle_type(&pt) {
            SpvType::Ptr(SC_UNIFORM_CONSTANT, Box::new(b.handle_spv_type(&pt, arrayed, ms)?))
        } else if let Type::Ptr { space, inner, .. } = &pt {
            ptr_wg::ptr_param_spv_type(b, *space, inner)?
        } else {
            b.spv_type_for(&pt, false)?
        };
        spv_param_tys.push(spt);
        param_tys.push(pt);
        param_flags.push((arrayed, ms));
    }
    let spv_ret = b.spv_type_for(&ret_ty, false)?;
    let ret_ty_id = b.intern_type(spv_ret.clone())?;
    if spv_param_tys.len() > layout::MAX_COMPOSITE_CONSTITUENTS as usize {
        return Err(WgslError::msg(format!("SPIR-V: function '{}' exceeds maximum parameter count", f.name)));
    }
    let fn_ty_id = b.intern_type(SpvType::Fn(Box::new(spv_ret), spv_param_tys.clone()))?;
    let fn_id = b.alloc_id();
    b.helper_fns.insert(f.name.clone(), (fn_id, ret_ty.clone(), param_tys.clone()));

    b.functions.reserve(7 + f.params.len() * 3);
    push_inst(&mut b.functions, OP_FUNCTION, &[ret_ty_id, fn_id, 0, fn_ty_id]);
    let mut locals = HashMap::new();
    let mut param_ptr_roots = HashSet::new();
    for ((p, (arrayed, ms)), (pt, spt)) in f.params.iter().zip(param_flags).zip(param_tys.into_iter().zip(spv_param_tys)) {
        let pt_id = b.intern_type(spt)?;
        let pid = b.alloc_id();
        push_inst(&mut b.functions, OP_FUNCTION_PARAMETER, &[pt_id, pid]);
        let slot = if is_handle_type(&pt) {
            LocalSlot::HandlePtr { ptr_id: pid, ty: pt, arrayed, ms }
        } else if let Type::Ptr { space, inner, .. } = pt {
            param_ptr_roots.insert(pid);
            LocalSlot::Ptr { ptr_id: pid, sc: ptr_wg::ptr_param_storage_class(space)?, ty: *inner, is_mem_obj: true }
        } else {
            LocalSlot::Value(Val { id: pid, ty: pt })
        };
        locals.insert(p.name.clone(), slot);
    }
    let entry_label = b.alloc_id();
    push_inst(&mut b.functions, OP_LABEL, &[entry_label]);

    let mut ctx = FnCtx {
        has_f16: b.has_f16,
        b,
        cur_fn: f,
        vars: Vec::new(),
        body: Vec::new(),
        locals,
        scope: flow::ScopeLogs::default(),
        param_ptr_roots,
        const_visiting: HashSet::new(),
        const_memo: HashMap::new(),
        cur_label: entry_label,
        depth: 0,
        ret_ty,
        output_sink: OutputSink::None,
        terminated: false,
        composite_budget: layout::MAX_COMPOSITE_EXPAND_NODES,
        loop_stack: Vec::new(),
    };
    ctx.emit_block(&f.body)?;
    if !ctx.terminated {
        ctx.emit_unreachable_return()?;
    }
    ctx.b.functions.extend_from_slice(&ctx.vars);
    ctx.b.functions.extend_from_slice(&ctx.body);
    push_inst(&mut ctx.b.functions, OP_FUNCTION_END, &[]);
    Ok(())
}

pub(crate) fn emit_entry_point(
    b: &mut SpvBuilder<'_>,
    f: &FnDecl,
    stage: WgslStage,
) -> Result<(), WgslError> {
    let void_id = b.intern_type(SpvType::Void)?;
    let fn_ty_id = b.intern_type(SpvType::Fn(Box::new(SpvType::Void), Vec::new()))?;
    let fn_id = b.alloc_id();

    let mut interface_vars = Vec::new();
    let mut locals = HashMap::new();
    let mut preload = Vec::new();
    let mut local_inv_idx_id = None;

    let ep_info = b.module.entry_point(&f.name).cloned();

    // Entry point inputs -> Input storage-class variables
    for (idx, p) in f.params.iter().enumerate() {
        let pt = b.resolve_type(&p.ty)?;
        if let Type::Struct(sn) = &pt {
            let sl = b
                .module
                .struct_layout(sn)
                .ok_or_else(|| WgslError::msg(format!("unknown I/O struct '{sn}'")))?
                .clone();
            let mut field_vals = Vec::with_capacity(sl.fields.len());
            for fl in &sl.fields {
                let binding = fl.binding.as_ref().ok_or_else(|| {
                    WgslError::msg(format!("I/O struct '{sn}.{}' missing @location/@builtin", fl.name))
                })?;
                let vid = emit_io_var(b, SC_INPUT, &fl.ty, binding, stage)?;
                flow::decorate_io_attrs(
                    b,
                    vid,
                    SC_INPUT,
                    stage,
                    &fl.ty,
                    flow::IoDecor {
                        interpolation: fl.interpolation,
                        sampling: fl.sampling,
                        invariant: fl.invariant,
                    },
                );
                interface_vars.push(vid);
                let loaded = flow::load_io_input(b, &mut preload, vid, &fl.ty, binding)?;
                if flow::is_local_inv_index(binding, &fl.ty) { local_inv_idx_id = Some(loaded); }
                field_vals.push(loaded);
            }
            let st_id = b.intern_type(SpvType::Struct { name: sn.clone(), mode: StructLayoutMode::Plain })?;
            let composed = b.alloc_id();
            layout::try_push_inst_parts(&mut preload, OP_COMPOSITE_CONSTRUCT, &[st_id, composed], &field_vals)?;
            locals.insert(p.name.clone(), LocalSlot::Value(Val { id: composed, ty: pt }));
        } else {
            let io = ep_info.as_ref().and_then(|e| e.inputs.get(idx));
            let binding = io
                .and_then(|i| i.binding.clone())
                .or_else(|| flow::attr_to_binding(&p.attrs))
                .ok_or_else(|| {
                    WgslError::msg(format!("entry param '{}' missing @location/@builtin", p.name))
                })?;
            let vid = emit_io_var(b, SC_INPUT, &pt, &binding, stage)?;
            flow::decorate_io_attrs(
                b,
                vid,
                SC_INPUT,
                stage,
                &pt,
                flow::IoDecor {
                    interpolation: io.and_then(|i| i.interpolation),
                    sampling: io.and_then(|i| i.sampling),
                    invariant: io.is_some_and(|i| i.invariant),
                },
            );
            interface_vars.push(vid);
            let loaded = flow::load_io_input(b, &mut preload, vid, &pt, &binding)?;
            if flow::is_local_inv_index(&binding, &pt) { local_inv_idx_id = Some(loaded); }
            locals.insert(p.name.clone(), LocalSlot::Value(Val { id: loaded, ty: pt }));
        }
    }

    // Entry point outputs -> Output storage-class variables
    let ret_ty = match &f.return_ty {
        Some(t) => b.resolve_type(t)?,
        None => Type::Void,
    };
    let mut writes_frag_depth = false;
    let output_sink = match &ret_ty {
        Type::Void => OutputSink::None,
        Type::Struct(sn) => {
            let sl = b
                .module
                .struct_layout(sn)
                .ok_or_else(|| WgslError::msg(format!("unknown output struct '{sn}'")))?
                .clone();
            let mut fields = Vec::with_capacity(sl.fields.len());
            for fl in &sl.fields {
                let binding = fl.binding.as_ref().ok_or_else(|| {
                    WgslError::msg(format!("output struct '{sn}.{}' missing @location/@builtin", fl.name))
                })?;
                if matches!(binding, FieldBinding::Builtin(n) if n == "frag_depth") { writes_frag_depth = true; }
                let vid = emit_io_var(b, SC_OUTPUT, &fl.ty, binding, stage)?;
                let decor = flow::IoDecor { interpolation: fl.interpolation, sampling: fl.sampling, invariant: fl.invariant };
                flow::decorate_io_attrs(b, vid, SC_OUTPUT, stage, &fl.ty, decor);
                interface_vars.push(vid);
                fields.push(IoField { var_id: vid, ty: fl.ty.clone(), sample_mask: flow::is_sample_mask(binding) });
            }
            OutputSink::Struct { fields }
        }
        other => {
            let io = ep_info.as_ref().and_then(|e| e.output.as_ref());
            let binding = io
                .and_then(|i| i.binding.clone())
                .or_else(|| flow::attr_to_binding(&f.return_attrs))
                .ok_or_else(|| {
                    WgslError::msg(format!("entry '{}' return missing @location/@builtin", f.name))
                })?;
            if matches!(&binding, FieldBinding::Builtin(n) if n == "frag_depth") { writes_frag_depth = true; }
            let vid = emit_io_var(b, SC_OUTPUT, other, &binding, stage)?;
            let decor = flow::IoDecor { interpolation: io.and_then(|i| i.interpolation), sampling: io.and_then(|i| i.sampling), invariant: io.is_some_and(|i| i.invariant) };
            flow::decorate_io_attrs(b, vid, SC_OUTPUT, stage, other, decor);
            interface_vars.push(vid);
            OutputSink::Single(IoField { var_id: vid, ty: other.clone(), sample_mask: flow::is_sample_mask(&binding) })
        }
    };

    let wg_init = ptr_wg::prepare_workgroup_init(
        b, f, stage, local_inv_idx_id, &mut interface_vars, &mut preload,
    )?;

    // Emit OpEntryPoint + OpExecutionMode
    let exec_model = match stage {
        WgslStage::Vertex => 0u32,
        WgslStage::Fragment => 4u32,
        WgslStage::Compute => 5u32,
    };
    push_inst_str(&mut b.entry_points, OP_ENTRY_POINT, &[exec_model, fn_id], &f.name, &interface_vars);
    match stage {
        WgslStage::Fragment => {
            push_inst(&mut b.exec_modes, OP_EXECUTION_MODE, &[fn_id, 7]); // OriginUpperLeft
            if writes_frag_depth {
                push_inst(&mut b.exec_modes, OP_EXECUTION_MODE, &[fn_id, 12]); // DepthReplacing
            }
        }
        WgslStage::Compute => {
            let wg = ep_info.as_ref().map_or([1, 1, 1], |e| e.workgroup_size);
            push_inst(&mut b.exec_modes, OP_EXECUTION_MODE, &[fn_id, 17, wg[0], wg[1], wg[2]]);
        }
        WgslStage::Vertex => {}
    }

    let entry_label = b.alloc_id();

    let mut ctx = FnCtx {
        has_f16: b.has_f16,
        b,
        cur_fn: f,
        vars: Vec::new(),
        body: preload,
        locals,
        scope: flow::ScopeLogs::default(),
        param_ptr_roots: HashSet::new(),
        const_visiting: HashSet::new(),
        const_memo: HashMap::new(),
        cur_label: entry_label,
        depth: 0,
        ret_ty,
        output_sink,
        terminated: false,
        composite_budget: layout::MAX_COMPOSITE_EXPAND_NODES,
        loop_stack: Vec::new(),
    };
    if let Some((li_val, wg_globals)) = wg_init {
        ctx.emit_workgroup_zero_init(li_val, &wg_globals)?;
    }
    ctx.emit_block(&f.body)?;
    if !ctx.terminated {
        push_inst(&mut ctx.body, OP_RETURN, &[]);
    }
    ctx.b.functions.reserve(8 + ctx.vars.len() + ctx.body.len());
    push_inst(&mut ctx.b.functions, OP_FUNCTION, &[void_id, fn_id, 0, fn_ty_id]);
    push_inst(&mut ctx.b.functions, OP_LABEL, &[entry_label]);
    ctx.b.functions.extend_from_slice(&ctx.vars);
    ctx.b.functions.extend_from_slice(&ctx.body);
    push_inst(&mut ctx.b.functions, OP_FUNCTION_END, &[]);
    Ok(())
}

fn coerce_local_int(iv: LocalInt, hint: Option<&Type>) -> Option<LocalInt> {
    match hint {
        Some(Type::Scalar(Scalar::U32)) => {
            u32::try_from(iv.val).ok().map(|v| LocalInt { val: i64::from(v), unsigned: true })
        }
        Some(Type::Scalar(Scalar::I32)) => {
            i32::try_from(iv.val).ok().map(|v| LocalInt { val: i64::from(v), unsigned: false })
        }
        _ => Some(iv),
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn handle_slot_for(&self, expr: &Expr) -> Option<LocalSlot> {
        let Expr::Ident(name) = expr else { return None };
        if let Some(slot) = self.locals.get(name) {
            return matches!(slot, LocalSlot::HandlePtr { .. }).then(|| slot.clone());
        }
        let g = self.b.globals.get(name)?;
        (g.storage_class == SC_UNIFORM_CONSTANT && is_handle_type(&g.ty)).then(|| {
            LocalSlot::HandlePtr { ptr_id: g.var_id, ty: g.ty.clone(), arrayed: g.arrayed, ms: g.ms }
        })
    }

    fn emit_block(&mut self, stmts: &[Stmt]) -> Result<(), WgslError> {
        for stmt in stmts {
            if self.terminated {
                break;
            }
            self.emit_stmt(stmt)?;
        }
        Ok(())
    }

    fn emit_stmt(&mut self, stmt: &Stmt) -> Result<(), WgslError> {
        if self.depth >= MAX_SPV_DEPTH {
            return Err(WgslError::msg(format!(
                "SPIR-V: statement nesting exceeded maximum depth ({MAX_SPV_DEPTH})"
            )));
        }
        self.depth += 1;
        let res = self.emit_stmt_inner(stmt);
        self.depth -= 1;
        res
    }

    fn emit_stmt_inner(&mut self, stmt: &Stmt) -> Result<(), WgslError> {
        match stmt {
            Stmt::Block(s) => self.emit_scoped_block(s),
            Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
                let hint = ty.as_ref().map(|t| self.b.resolve_type(t)).transpose()?;
                let is_const = matches!(stmt, Stmt::Const { .. });
                let cval = (is_const && matches!(hint, None | Some(Type::Scalar(Scalar::I32) | Type::Vec(2, Scalar::I32)))).then(|| self.eval_local_const(init)).transpose()?.flatten();
                let ival = if is_const
                    && matches!(hint, None | Some(Type::Scalar(Scalar::I32 | Scalar::U32)))
                {
                    matrix::eval_const_int(self.b.module, &self.locals, init)?
                        .and_then(|iv| coerce_local_int(iv, hint.as_ref()))
                } else {
                    None
                };
                let slot = if !is_const && let Some(h) = self.handle_slot_for(init) {
                    h
                } else if !is_const && let Some((ptr_id, sc, pty, is_mem_obj)) = self.emit_ptr_expr(init)? {
                    if let Some(Type::Ptr { space, .. }) = &hint && ptr_wg::address_space_sc(*space) != sc {
                        return Err(WgslError::msg(format!("SPIR-V: pointer binding '{name}' address space mismatch (expected {space:?})")));
                    }
                    LocalSlot::Ptr { ptr_id, sc, ty: pty, is_mem_obj }
                } else if !is_const && matches!(hint, Some(Type::Ptr { .. })) {
                    return Err(WgslError::msg(format!("SPIR-V: pointer binding '{name}' requires a pointer initializer")));
                } else {
                    let v = self.emit_expr(init, hint.as_ref())?;
                    let v = self.coerce_native_f16(v, hint.as_ref())?;
                    if is_const { LocalSlot::Const { val: v, cval, ival } } else { LocalSlot::Value(v) }
                };
                self.bind_local(name, slot);
                Ok(())
            }
            Stmt::Var { name, ty, init, .. } => {
                let declared = ty.as_ref().map(|t| self.b.resolve_type(t)).transpose()?;
                let init_val = match init {
                    Some(e) => Some(self.emit_expr(e, declared.as_ref())?),
                    None => None,
                };
                let var_ty = declared
                    .or_else(|| init_val.as_ref().map(|v| v.ty.clone()))
                    .ok_or_else(|| WgslError::msg(format!("SPIR-V: var '{name}' needs type")))?;
                let spv_ty = self.b.spv_type_for(&var_ty, false)?;
                let ptr_ty = self.b.intern_type(SpvType::Ptr(SC_FUNCTION, Box::new(spv_ty)))?;
                let ptr_id = self.b.alloc_id();
                push_inst(&mut self.vars, OP_VARIABLE, &[ptr_ty, ptr_id, SC_FUNCTION]);
                let init_id = match init_val {
                    Some(iv) => self.coerce(iv, &var_ty)?.id,
                    None => self.zero_value(&var_ty)?.id,
                };
                push_inst(&mut self.body, OP_STORE, &[ptr_id, init_id]);
                self.bind_local(name, LocalSlot::Var { ptr_id, ty: var_ty });
                Ok(())
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
                self.reject_bare_ptr_target(lhs)?;
                let (ptr_id, dst_ty) = self.emit_lvalue(lhs)?;
                let rhs_hint = match (*op != AssignOp::Assign, &dst_ty) {
                    (true, Type::Vec(_, s) | Type::Mat(_, _, s)) => Type::Scalar(*s),
                    _ => dst_ty.clone(),
                };
                let mut val = self.emit_expr(rhs, Some(&rhs_hint))?;
                let sc = self.lvalue_storage_class(lhs);
                if *op != AssignOp::Assign {
                    let cur = self.load_from_ptr(ptr_id, &dst_ty, sc)?;
                    val = self.emit_binary_vals(matrix::assign_op_to_bin(*op), cur, val)?;
                }
                val = self.coerce(val, &dst_ty)?;
                self.store_value_to_ptr(ptr_id, val.id, &dst_ty, sc)?;
                Ok(())
            }
            Stmt::PhonyAssign { rhs, .. } => {
                if self.emit_ptr_expr(rhs)?.is_none() { let _ = self.emit_expr(rhs, None)?; }
                Ok(())
            }
            Stmt::IncrDecr { lhs, incr, .. } => {
                self.reject_bare_ptr_target(lhs)?;
                let (ptr_id, dst_ty) = self.emit_lvalue(lhs)?;
                let dst_spv = self.b.intern_type(self.b.spv_type_for(&dst_ty, false)?)?;
                let cur_id = self.b.alloc_id();
                push_inst(&mut self.body, OP_LOAD, &[dst_spv, cur_id, ptr_id]);
                let one = match dst_ty {
                    Type::Scalar(Scalar::U32) => Val { id: self.b.intern_const_u32(1)?, ty: dst_ty.clone() },
                    _ => Val { id: self.b.intern_const_i32(1)?, ty: dst_ty.clone() },
                };
                let next = self.emit_binary_vals(
                    if *incr { BinOp::Add } else { BinOp::Sub },
                    Val { id: cur_id, ty: dst_ty },
                    one,
                )?;
                push_inst(&mut self.body, OP_STORE, &[ptr_id, next.id]);
                Ok(())
            }
            Stmt::Return { value, .. } => {
                match (&self.output_sink, value) {
                    (OutputSink::None, None) => {
                        push_inst(&mut self.body, OP_RETURN, &[]);
                    }
                    (OutputSink::None, Some(e)) => {
                        let expected = self.ret_ty.clone();
                        let v = self.emit_expr(e, Some(&expected))?;
                        let v = self.coerce(v, &expected)?;
                        push_inst(&mut self.body, OP_RETURN_VALUE, &[v.id]);
                    }
                    (OutputSink::Single(field), Some(e)) => {
                        let field = field.clone();
                        let v = self.emit_expr(e, Some(&field.ty))?;
                        let v = self.coerce(v, &field.ty)?;
                        flow::store_io_output(self.b, &mut self.body, &field, v.id)?;
                        push_inst(&mut self.body, OP_RETURN, &[]);
                    }
                    (OutputSink::Struct { fields, .. }, Some(e)) => {
                        let fields_owned = fields.clone();
                        let expected = self.ret_ty.clone();
                        let v = self.emit_expr(e, Some(&expected))?;
                        for (idx, field) in fields_owned.iter().enumerate() {
                            let fty_id = self.b.intern_type(self.b.spv_type_for(&field.ty, false)?)?;
                            let ext_id = self.b.alloc_id();
                            push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[fty_id, ext_id, v.id, idx as u32]);
                            flow::store_io_output(self.b, &mut self.body, field, ext_id)?;
                        }
                        push_inst(&mut self.body, OP_RETURN, &[]);
                    }
                    (_, None) => {
                        push_inst(&mut self.body, OP_RETURN, &[]);
                    }
                }
                self.terminated = true;
                Ok(())
            }
            Stmt::If { cond, then_body, else_body, .. } => {
                self.emit_if(cond, then_body, else_body.as_deref())
            }
            Stmt::For { init, cond, update, body, .. } => {
                self.emit_for_loop(init.as_deref(), cond.as_ref(), update.as_deref(), body)
            }
            Stmt::While { cond, body, .. } => self.emit_for_loop(None, Some(cond), None, body),
            Stmt::Loop { body, continuing, .. } => self.emit_loop(body, continuing.as_deref()),
            Stmt::Switch { selector, cases, .. } => self.emit_switch(selector, cases),
            Stmt::Break(_) => {
                let &(merge_lbl, _) = self.loop_stack.last()
                    .ok_or_else(|| WgslError::msg("SPIR-V: break outside loop"))?;
                push_inst(&mut self.body, OP_BRANCH, &[merge_lbl]);
                self.terminated = true;
                Ok(())
            }
            Stmt::Continue(_) => {
                let &(_, cont_lbl) = self.loop_stack.last()
                    .ok_or_else(|| WgslError::msg("SPIR-V: continue outside loop"))?;
                push_inst(&mut self.body, OP_BRANCH, &[cont_lbl]);
                self.terminated = true;
                Ok(())
            }
            Stmt::Discard(_) => {
                push_inst(&mut self.body, OP_KILL, &[]);
                self.terminated = true;
                Ok(())
            }
            Stmt::Expr(e) => {
                let _ = self.emit_expr(e, None)?;
                Ok(())
            }

        }
    }

    pub(super) fn emit_expr(&mut self, expr: &Expr, hint: Option<&Type>) -> Result<Val, WgslError> {
        if self.depth >= MAX_SPV_DEPTH {
            return Err(WgslError::msg(format!(
                "SPIR-V: expression nesting exceeded maximum depth ({MAX_SPV_DEPTH})"
            )));
        }
        self.depth += 1;
        let res = self.emit_expr_inner(expr, hint);
        self.depth -= 1;
        res
    }

    fn emit_expr_inner(&mut self, expr: &Expr, hint: Option<&Type>) -> Result<Val, WgslError> {
        match expr {
            Expr::Lit(Literal::Bool(v)) => {
                Ok(Val { id: self.b.intern_const_bool(*v)?, ty: Type::Scalar(Scalar::Bool) })
            }
            Expr::Lit(Literal::Int(v, suffix)) => match (suffix, hint) {
                (Some('u'), _) | (None, Some(Type::Scalar(Scalar::U32))) => {
                    Ok(Val { id: self.b.intern_const_u32(*v as u32)?, ty: Type::Scalar(Scalar::U32) })
                }
                (None, Some(Type::Scalar(Scalar::F32))) => Ok(Val { id: self.b.intern_const_f32(*v as f32)?, ty: Type::Scalar(Scalar::F32) }),
                (None, Some(Type::Scalar(Scalar::F16))) if self.b.native_f16() => Ok(Val { id: self.b.intern_const_f16(*v as f64)?, ty: Type::Scalar(Scalar::F16) }),
                _ => Ok(Val { id: self.b.intern_const_i32(*v as i32)?, ty: Type::Scalar(Scalar::I32) }),
            },
            Expr::Lit(Literal::Float(v, suffix)) if self.b.is_f16_float_lit(*suffix, hint) => Ok(Val { id: self.b.intern_const_f16(*v)?, ty: Type::Scalar(Scalar::F16) }),
            Expr::Lit(Literal::Float(v, _)) => Ok(Val { id: self.b.intern_const_f32(*v as f32)?, ty: Type::Scalar(Scalar::F32) }),
            Expr::Ident(name) => {
                if self.const_visiting.is_empty()
                    && let Some(slot) = self.locals.get(name).cloned()
                {
                    return match slot {
                        LocalSlot::Value(v) | LocalSlot::Const { val: v, .. } => Ok(v),
                        LocalSlot::Var { ptr_id, ty } => self.load_from_ptr(ptr_id, &ty, SC_FUNCTION),
                        LocalSlot::HandlePtr { ptr_id, ty, arrayed, ms } => {
                            let spv_ty = self.b.intern_type(self.b.handle_spv_type(&ty, arrayed, ms)?)?;
                            let id = self.b.alloc_id();
                            push_inst(&mut self.body, OP_LOAD, &[spv_ty, id, ptr_id]);
                            Ok(Val { id, ty })
                        }
                        LocalSlot::Ptr { .. } => {
                            Err(WgslError::msg(format!("SPIR-V: cannot use pointer '{name}' as a value")))
                        }
                    };
                }
                if let Some(g) = self.b.globals.get(name).cloned() {
                    if g.ms || g.arrayed {
                        let spv_ty = self.b.intern_type(self.b.handle_spv_type(&g.ty, g.arrayed, g.ms)?)?;
                        let id = self.b.alloc_id();
                        push_inst(&mut self.body, OP_LOAD, &[spv_ty, id, g.var_id]);
                        return Ok(Val { id, ty: g.ty });
                    }
                    if g.storage_class == SC_UNIFORM && g.wrapped_block && let Type::Mat(c, r, s) = g.ty && matrix::is_split_uniform_mat(r, s) {
                        return self.load_split_uniform_mat(g.var_id, 0, c, r, s);
                    }
                    let (ptr_id, ty) = if g.wrapped_block {
                        let zero = self.b.intern_const_u32(0)?;
                        let inner = self.b.spv_type_for_sc(&g.ty, g.storage_class)?;
                        let pty = self.b.intern_type(SpvType::Ptr(g.storage_class, Box::new(inner)))?;
                        let ac = self.b.alloc_id();
                        push_inst(&mut self.body, OP_ACCESS_CHAIN, &[pty, ac, g.var_id, zero]);
                        (ac, g.ty)
                    } else {
                        (g.var_id, g.ty)
                    };
                    return self.load_from_ptr(ptr_id, &ty, g.storage_class);
                }
                if let Some(&v) = self.b.opts.overrides.get(name) {
                    if let Some((ty, _)) = self.b.module.overrides.get(name) {
                        return match ty {
                            Type::Scalar(Scalar::Bool) => Ok(Val { id: self.b.intern_const_bool(v != 0.0)?, ty: ty.clone() }),
                            Type::Scalar(Scalar::U32) => Ok(Val { id: self.b.intern_const_u32(v as u32)?, ty: ty.clone() }),
                            Type::Scalar(Scalar::I32) => Ok(Val { id: self.b.intern_const_i32(v as i32)?, ty: ty.clone() }),
                            Type::Scalar(Scalar::F16) if self.b.native_f16() => Ok(Val { id: self.b.intern_const_f16(v)?, ty: ty.clone() }),
                            _ => Ok(Val { id: self.b.intern_const_f32(v as f32)?, ty: Type::Scalar(Scalar::F32) }),
                        };
                    }
                }
                if let Some(cv) = self.b.module.const_value(name) {
                    return match cv {
                        crate::check::ConstValue::Bool(v) => {
                            // Keep the folded compile-time value (preserving abstract precision and
                            // skipping `try_emit_const_ident`'s depth limit) while emitting a
                            // branchless logical op for initializers containing `&&` or `||`.
                            let log_op = self.b.module.ast.consts.iter()
                                .find(|c| c.name == *name)
                                .and_then(|c| flow::expr_logical_op(&c.init));
                            let mut id = self.b.intern_const_bool(v)?;
                            if let Some((spv_op, identity)) = log_op {
                                let bool_ty = self.b.intern_type(SpvType::Bool)?;
                                let rhs = self.b.intern_const_bool(identity)?;
                                let res = self.b.alloc_id();
                                push_inst(&mut self.body, spv_op, &[bool_ty, res, id, rhs]);
                                id = res;
                            }
                            Ok(Val { id, ty: Type::Scalar(Scalar::Bool) })
                        }
                        crate::check::ConstValue::U32(v) => Ok(Val { id: self.b.intern_const_u32(v)?, ty: Type::Scalar(Scalar::U32) }),
                        crate::check::ConstValue::I32(v) => Ok(Val { id: self.b.intern_const_i32(v)?, ty: Type::Scalar(Scalar::I32) }),
                        // `check::eval` already rounded `f16` constants directly from `f64` and widened losslessly to `f32`.
                        crate::check::ConstValue::F32(v) if self.b.native_f16() && self.b.is_const_or_override_f16(name) => Ok(Val { id: self.b.intern_const_f16(f64::from(v))?, ty: Type::Scalar(Scalar::F16) }),
                        crate::check::ConstValue::F32(v) => Ok(Val { id: self.b.intern_const_f32(v)?, ty: Type::Scalar(Scalar::F32) }),
                        crate::check::ConstValue::AbstractInt(v) if self.b.is_f16_const_target(name, hint) => Ok(Val { id: self.b.intern_const_f16(v as f64)?, ty: Type::Scalar(Scalar::F16) }),
                        crate::check::ConstValue::AbstractInt(v) => Ok(Val { id: self.b.intern_const_i32(v as i32)?, ty: Type::Scalar(Scalar::I32) }),
                        crate::check::ConstValue::AbstractFloat(v) if self.b.is_f16_const_target(name, hint) => Ok(Val { id: self.b.intern_const_f16(v)?, ty: Type::Scalar(Scalar::F16) }),
                        crate::check::ConstValue::AbstractFloat(v) => Ok(Val { id: self.b.intern_const_f32(v as f32)?, ty: Type::Scalar(Scalar::F32) }),
                    };
                }
                if let Some(cv) = self.try_emit_const_ident(name)? {
                    return Ok(cv);
                }
                Err(WgslError::msg(format!("SPIR-V: unknown identifier '{name}'")))
            }
            Expr::Unary { op: UnOp::Deref, expr } => {
                let (ptr_id, sc, ty, _) = self.emit_ptr_expr(expr)?.ok_or_else(|| {
                    WgslError::msg("SPIR-V: cannot dereference non-pointer expression")
                })?;
                self.load_from_ptr(ptr_id, &ty, sc)
            }
            Expr::Unary { op: UnOp::AddrOf, .. } => {
                Err(WgslError::msg("SPIR-V: unexpected address-of expression"))
            }
            Expr::Unary { op, expr } => {
                if *op == UnOp::Neg && let Expr::Lit(Literal::Float(v, suffix)) = expr.as_ref() && self.b.is_f16_float_lit(*suffix, hint) {
                    return Ok(Val { id: self.b.intern_const_f16(-*v)?, ty: Type::Scalar(Scalar::F16) });
                }
                let v = self.emit_expr(expr, hint)?;
                if *op == UnOp::Neg && let Type::Mat(c, r, s) = v.ty {
                    return self.emit_matrix_negate(v.id, c, r, s);
                }
                let ty_id = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                let id = self.b.alloc_id();
                let spv_op = match op {
                    UnOp::Neg => if is_float(&v.ty) { OP_F_NEGATE } else { OP_S_NEGATE },
                    UnOp::Not => OP_LOGICAL_NOT,
                    UnOp::BitNot => OP_NOT,
                    UnOp::AddrOf | UnOp::Deref => unreachable!(),
                };
                push_inst(&mut self.body, spv_op, &[ty_id, id, v.id]);
                Ok(Val { id, ty: v.ty })
            }
            Expr::Binary { op, left, right } => {
                if matches!(op, BinOp::LogAnd | BinOp::LogOr) && self.const_visiting.is_empty() {
                    return self.emit_short_circuit(*op, left, right);
                }
                let l = self.emit_expr(left, None)?;
                let r_hint = match &l.ty {
                    Type::Scalar(_) => Some(l.ty.clone()),
                    Type::Vec(_, s) | Type::Mat(_, _, s) => Some(Type::Scalar(*s)),
                    _ => None,
                };
                let r = self.emit_expr(right, r_hint.as_ref())?;
                self.emit_binary_vals(*op, l, r)
            }
            Expr::Member { base, field } => {
                if self.lvalue_storage_class(base) == SC_UNIFORM
                    && let Some(val) = self.try_load_uniform_member(base, field)?
                {
                    return Ok(val);
                }
                // Fast-path: load directly from global/local pointer when indexing a struct member.
                // For nested structs in a Block storage class, copy fields into a Plain struct value
                // so the loaded SSA value has the same Plain SPIR-V type as function parameters/locals.
                if let Some(val) = self.try_load_place(expr)? {
                    return Ok(val);
                }
                let bv = self.emit_value_or_deref(base)?;
                if let Type::Struct(sn) = &bv.ty {
                    let module = self.b.module;
                    let sl = module.struct_layout(sn)
                        .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
                    let (idx, fl) = sl.fields.iter().enumerate()
                        .find(|(_, f)| f.name == *field)
                        .ok_or_else(|| WgslError::msg(format!("unknown field '{sn}.{field}'")))?;
                    let fty = self.b.intern_type(self.b.spv_type_for(&fl.ty, false)?)?;
                    let id = self.b.alloc_id();
                    push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[fty, id, bv.id, idx as u32]);
                    return Ok(Val { id, ty: fl.ty.clone() });
                }
                if let Type::Vec(_, s) = bv.ty {
                    let len = field.len();
                    if !(1..=4).contains(&len) { return Err(WgslError::msg(format!("invalid swizzle '{field}'"))); }
                    let mut w = [0u32; 8];
                    for (slot, c) in w[4..4 + len].iter_mut().zip(field.bytes()) {
                        *slot = match c {
                            b'x' | b'r' => 0,
                            b'y' | b'g' => 1,
                            b'z' | b'b' => 2,
                            b'w' | b'a' => 3,
                            _ => return Err(WgslError::msg(format!("invalid swizzle '{field}'"))),
                        };
                    }
                    if len == 1 {
                        let st = Type::Scalar(s);
                        let st_id = self.b.intern_type(self.b.spv_type_for(&st, false)?)?;
                        let id = self.b.alloc_id();
                        push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[st_id, id, bv.id, w[4]]);
                        return Ok(Val { id, ty: st });
                    }
                    let vt = Type::Vec(len as u8, s);
                    let vt_id = self.b.intern_type(self.b.spv_type_for(&vt, false)?)?;
                    let id = self.b.alloc_id();
                    w[..4].copy_from_slice(&[vt_id, id, bv.id, bv.id]);
                    push_inst(&mut self.body, OP_VECTOR_SHUFFLE, &w[..4 + len]);
                    return Ok(Val { id, ty: vt });
                }
                Err(WgslError::msg(format!("SPIR-V: cannot access '.{field}' on {:?}", bv.ty)))
            }
            Expr::Index { base, index } => {
                if let Some(val) = self.try_load_place(expr)? {
                    return Ok(val);
                }
                // Value-based array index: spill to Function temporary and OpAccessChain
                let bv = self.emit_value_or_deref(base)?;
                let idx = self.emit_expr(index, Some(&Type::Scalar(Scalar::U32)))?;
                let elem_ty = match &bv.ty {
                    Type::Array { elem, .. } => (**elem).clone(),
                    Type::Vec(_, s) => Type::Scalar(*s),
                    Type::Mat(_, r, s) => Type::Vec(*r, *s),
                    other => return Err(WgslError::msg(format!("SPIR-V: cannot index {other:?}"))),
                };
                let b_spv = self.b.spv_type_for(&bv.ty, false)?;
                let p_ty = self.b.intern_type(SpvType::Ptr(SC_FUNCTION, Box::new(b_spv)))?;
                let tmp = self.b.alloc_id();
                push_inst(&mut self.vars, OP_VARIABLE, &[p_ty, tmp, SC_FUNCTION]);
                push_inst(&mut self.body, OP_STORE, &[tmp, bv.id]);
                let e_spv = self.b.spv_type_for(&elem_ty, false)?;
                let ep_ty = self.b.intern_type(SpvType::Ptr(SC_FUNCTION, Box::new(e_spv.clone())))?;
                let ac = self.b.alloc_id();
                push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ep_ty, ac, tmp, idx.id]);
                let e_ty_id = self.b.intern_type(e_spv)?;
                let loaded = self.b.alloc_id();
                push_inst(&mut self.body, OP_LOAD, &[e_ty_id, loaded, ac]);
                Ok(Val { id: loaded, ty: elem_ty })
            }
            Expr::Call { callee, template_args, args } => {
                self.emit_call(callee, template_args, args)
            }
        }
    }
}
