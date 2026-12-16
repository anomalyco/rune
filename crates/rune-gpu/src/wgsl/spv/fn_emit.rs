//! SPIR-V 1.3 function body, statement, expression, and GLSL.std.450 builtin code generator.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::*;
use super::calls::{is_float, is_handle_type};
use super::texture::LocalConst;
use crate::wgsl::check::{FieldBinding, Scalar, Type};
use crate::wgsl::{WgslError, WgslStage};

#[derive(Clone)]
pub(super) enum LocalSlot {
    /// Immutable SSA value (`let` or function parameter).
    Value(Val),
    /// Function-local `const` retaining its evaluated integer/offset value for shadowing checks.
    Const { val: Val, cval: Option<LocalConst> },
    /// Mutable `OpVariable ... Function` pointer.
    Var { ptr_id: u32, ty: Type },
    /// `OpTypePointer UniformConstant` handle parameter (texture or sampler passed to helper fn).
    HandlePtr { ptr_id: u32, ty: Type, ms: bool },
}

pub(super) enum OutputSink {
    None,
    Single(IoField),
    Struct { fields: Vec<IoField> },
}

pub(super) struct FnCtx<'a, 'b> {
    pub(super) b: &'a mut SpvBuilder<'b>,
    pub(super) vars: Vec<u32>,
    pub(super) body: Vec<u32>,
    pub(super) locals: HashMap<String, LocalSlot>,
    pub(super) const_visiting: HashSet<String>,
    pub(super) ret_ty: Type,
    pub(super) output_sink: OutputSink,
    pub(super) terminated: bool,
    loop_stack: Vec<(u32, u32)>, // (merge_label, continue_label)
}

pub(crate) fn emit_helper_fn(b: &mut SpvBuilder<'_>, f: &FnDecl) -> Result<(), WgslError> {
    let ret_ty = match &f.return_ty {
        Some(t) => resolve_ast_type(b.module, t)?,
        None => Type::Void,
    };
    let mut param_tys = Vec::with_capacity(f.params.len());
    let mut spv_param_tys = Vec::with_capacity(f.params.len());
    let mut param_ms = Vec::with_capacity(f.params.len());
    for p in &f.params {
        let pt = resolve_ast_type(b.module, &p.ty)?;
        let ms = is_ast_ms_2d(b.module, &p.ty);
        let spt = if is_handle_type(&pt) {
            SpvType::Ptr(SC_UNIFORM_CONSTANT, Box::new(b.handle_spv_type(&pt, ms)?))
        } else {
            b.spv_type_for(&pt, false)?
        };
        spv_param_tys.push(spt);
        param_tys.push(pt);
        param_ms.push(ms);
    }
    let spv_ret = b.spv_type_for(&ret_ty, false)?;
    let ret_ty_id = b.intern_type(spv_ret.clone())?;
    let fn_ty_id = b.intern_type(SpvType::Fn(Box::new(spv_ret), spv_param_tys.clone()))?;
    let fn_id = b.alloc_id();
    b.helper_fns.insert(f.name.clone(), (fn_id, ret_ty.clone(), param_tys.clone()));

    let mut header = Vec::new();
    push_inst(&mut header, OP_FUNCTION, &[ret_ty_id, fn_id, 0, fn_ty_id]);
    let mut locals = HashMap::new();
    for ((p, ms), (pt, spt)) in f.params.iter().zip(param_ms).zip(param_tys.into_iter().zip(spv_param_tys)) {
        let pt_id = b.intern_type(spt)?;
        let pid = b.alloc_id();
        push_inst(&mut header, OP_FUNCTION_PARAMETER, &[pt_id, pid]);
        if is_handle_type(&pt) {
            locals.insert(p.name.clone(), LocalSlot::HandlePtr { ptr_id: pid, ty: pt, ms });
        } else {
            locals.insert(p.name.clone(), LocalSlot::Value(Val { id: pid, ty: pt }));
        }
    }
    let entry_label = b.alloc_id();
    push_inst(&mut header, OP_LABEL, &[entry_label]);

    let mut ctx = FnCtx {
        b,
        vars: Vec::new(),
        body: Vec::new(),
        locals,
        const_visiting: HashSet::new(),
        ret_ty,
        output_sink: OutputSink::None,
        terminated: false,
        loop_stack: Vec::new(),
    };
    ctx.emit_block(&f.body)?;
    if !ctx.terminated {
        ctx.emit_unreachable_return()?;
    }
    ctx.b.functions.extend_from_slice(&header);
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

    // Entry point inputs -> Input storage-class variables
    for p in &f.params {
        let pt = resolve_ast_type(b.module, &p.ty)?;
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
                interface_vars.push(vid);
                let fty_id = b.intern_type(b.spv_type_for(&fl.ty, false)?)?;
                let loaded = b.alloc_id();
                push_inst(&mut preload, OP_LOAD, &[fty_id, loaded, vid]);
                field_vals.push(loaded);
            }
            let st_id = b.intern_type(SpvType::Struct { name: sn.clone(), mode: StructLayoutMode::Plain })?;
            let composed = b.alloc_id();
            let mut w = vec![st_id, composed];
            w.extend_from_slice(&field_vals);
            push_inst(&mut preload, OP_COMPOSITE_CONSTRUCT, &w);
            locals.insert(p.name.clone(), LocalSlot::Value(Val { id: composed, ty: pt }));
        } else {
            let binding = attr_to_binding(&p.attrs).ok_or_else(|| {
                WgslError::msg(format!("entry param '{}' missing @location/@builtin", p.name))
            })?;
            let vid = emit_io_var(b, SC_INPUT, &pt, &binding, stage)?;
            interface_vars.push(vid);
            let fty_id = b.intern_type(b.spv_type_for(&pt, false)?)?;
            let loaded = b.alloc_id();
            push_inst(&mut preload, OP_LOAD, &[fty_id, loaded, vid]);
            locals.insert(p.name.clone(), LocalSlot::Value(Val { id: loaded, ty: pt }));
        }
    }

    // Entry point outputs -> Output storage-class variables
    let ret_ty = match &f.return_ty {
        Some(t) => resolve_ast_type(b.module, t)?,
        None => Type::Void,
    };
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
                let vid = emit_io_var(b, SC_OUTPUT, &fl.ty, binding, stage)?;
                interface_vars.push(vid);
                fields.push(IoField { var_id: vid, ty: fl.ty.clone() });
            }
            OutputSink::Struct { fields }
        }
        other => {
            let binding = attr_to_binding(&f.return_attrs).ok_or_else(|| {
                WgslError::msg(format!("entry '{}' return missing @location/@builtin", f.name))
            })?;
            let vid = emit_io_var(b, SC_OUTPUT, other, &binding, stage)?;
            interface_vars.push(vid);
            OutputSink::Single(IoField { var_id: vid, ty: other.clone() })
        }
    };

    // Emit OpEntryPoint + OpExecutionMode
    let exec_model = match stage {
        WgslStage::Vertex => 0u32,
        WgslStage::Fragment => 4u32,
        WgslStage::Compute => 5u32,
    };
    let mut ep_words = vec![exec_model, fn_id];
    ep_words.extend_from_slice(&encode_str(&f.name));
    ep_words.extend_from_slice(&interface_vars);
    push_inst(&mut b.entry_points, OP_ENTRY_POINT, &ep_words);
    match stage {
        WgslStage::Fragment => {
            push_inst(&mut b.exec_modes, OP_EXECUTION_MODE, &[fn_id, 7]); // OriginUpperLeft
        }
        WgslStage::Compute => {
            let wg = b.module.entry_point(&f.name).map_or([1, 1, 1], |e| e.workgroup_size);
            push_inst(&mut b.exec_modes, OP_EXECUTION_MODE, &[fn_id, 17, wg[0], wg[1], wg[2]]);
        }
        WgslStage::Vertex => {}
    }

    let entry_label = b.alloc_id();
    let mut header = Vec::new();
    push_inst(&mut header, OP_FUNCTION, &[void_id, fn_id, 0, fn_ty_id]);
    push_inst(&mut header, OP_LABEL, &[entry_label]);

    let mut ctx = FnCtx {
        b,
        vars: Vec::new(),
        body: preload,
        locals,
        const_visiting: HashSet::new(),
        ret_ty,
        output_sink,
        terminated: false,
        loop_stack: Vec::new(),
    };
    ctx.emit_block(&f.body)?;
    if !ctx.terminated {
        push_inst(&mut ctx.body, OP_RETURN, &[]);
    }
    ctx.b.functions.extend_from_slice(&header);
    ctx.b.functions.extend_from_slice(&ctx.vars);
    ctx.b.functions.extend_from_slice(&ctx.body);
    push_inst(&mut ctx.b.functions, OP_FUNCTION_END, &[]);
    Ok(())
}

fn attr_to_binding(attrs: &[Attribute]) -> Option<FieldBinding> {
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

impl<'a, 'b> FnCtx<'a, 'b> {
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
        match stmt {
            Stmt::Block(s) => {
                let saved = self.locals.clone();
                let res = self.emit_block(s);
                self.locals = saved;
                res
            }
            Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
                let hint = ty.as_ref().map(|t| resolve_ast_type(self.b.module, t)).transpose()?;
                let is_const = matches!(stmt, Stmt::Const { .. });
                let cval = (is_const && matches!(hint, None | Some(Type::Scalar(Scalar::I32) | Type::Vec(2, Scalar::I32)))).then(|| self.eval_local_const(init)).transpose()?.flatten();
                let v = self.emit_expr(init, hint.as_ref())?;
                let slot = if is_const { LocalSlot::Const { val: v, cval } } else { LocalSlot::Value(v) };
                self.locals.insert(name.clone(), slot);
                Ok(())
            }
            Stmt::Var { name, ty, init, .. } => {
                let declared = ty.as_ref().map(|t| resolve_ast_type(self.b.module, t)).transpose()?;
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
                self.locals.insert(name.clone(), LocalSlot::Var { ptr_id, ty: var_ty });
                Ok(())
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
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
                let _ = self.emit_expr(rhs, None)?;
                Ok(())
            }
            Stmt::IncrDecr { lhs, incr, .. } => {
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
                        let target_ty = field.ty.clone();
                        let target_var = field.var_id;
                        let v = self.emit_expr(e, Some(&target_ty))?;
                        let v = self.coerce(v, &target_ty)?;
                        push_inst(&mut self.body, OP_STORE, &[target_var, v.id]);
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
                            push_inst(&mut self.body, OP_STORE, &[field.var_id, ext_id]);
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
                let c = self.emit_expr(cond, Some(&Type::Scalar(Scalar::Bool)))?;
                let then_lbl = self.b.alloc_id();
                let merge_lbl = self.b.alloc_id();
                let else_lbl = if else_body.is_some() { self.b.alloc_id() } else { merge_lbl };
                push_inst(&mut self.body, OP_SELECTION_MERGE, &[merge_lbl, 0]);
                push_inst(&mut self.body, OP_BRANCH_CONDITIONAL, &[c.id, then_lbl, else_lbl]);

                push_inst(&mut self.body, OP_LABEL, &[then_lbl]);
                self.terminated = false;
                let saved = self.locals.clone();
                self.emit_block(then_body)?;
                let then_term = self.terminated;
                if !then_term {
                    push_inst(&mut self.body, OP_BRANCH, &[merge_lbl]);
                }
                self.locals = saved;

                let else_term = if let Some(eb) = else_body {
                    push_inst(&mut self.body, OP_LABEL, &[else_lbl]);
                    self.terminated = false;
                    let saved_e = self.locals.clone();
                    self.emit_block(eb)?;
                    let et = self.terminated;
                    if !et {
                        push_inst(&mut self.body, OP_BRANCH, &[merge_lbl]);
                    }
                    self.locals = saved_e;
                    et
                } else {
                    false
                };

                push_inst(&mut self.body, OP_LABEL, &[merge_lbl]);
                if then_term && else_term {
                    self.emit_unreachable_return()?;
                } else {
                    self.terminated = false;
                }
                Ok(())
            }
            Stmt::For { init, cond, update, body, .. } => {
                let saved = self.locals.clone();
                if let Some(init_s) = init {
                    self.emit_stmt(init_s)?;
                }
                let header_lbl = self.b.alloc_id();
                let cond_lbl = self.b.alloc_id();
                let body_lbl = self.b.alloc_id();
                let cont_lbl = self.b.alloc_id();
                let merge_lbl = self.b.alloc_id();
                push_inst(&mut self.body, OP_BRANCH, &[header_lbl]);
                push_inst(&mut self.body, OP_LABEL, &[header_lbl]);
                // SPIR-V 1.3 requires OpLoopMerge to IMMEDIATELY precede the block terminator.
                push_inst(&mut self.body, OP_LOOP_MERGE, &[merge_lbl, cont_lbl, 0]);
                if let Some(cond_e) = cond {
                    push_inst(&mut self.body, OP_BRANCH, &[cond_lbl]);
                    push_inst(&mut self.body, OP_LABEL, &[cond_lbl]);
                    let c = self.emit_expr(cond_e, Some(&Type::Scalar(Scalar::Bool)))?;
                    push_inst(&mut self.body, OP_BRANCH_CONDITIONAL, &[c.id, body_lbl, merge_lbl]);
                } else {
                    push_inst(&mut self.body, OP_BRANCH, &[body_lbl]);
                }
                push_inst(&mut self.body, OP_LABEL, &[body_lbl]);
                self.terminated = false;
                let saved_body = self.locals.clone();
                self.loop_stack.push((merge_lbl, cont_lbl));
                self.emit_block(body)?;
                self.loop_stack.pop();
                self.locals = saved_body;
                if !self.terminated {
                    push_inst(&mut self.body, OP_BRANCH, &[cont_lbl]);
                }
                push_inst(&mut self.body, OP_LABEL, &[cont_lbl]);
                self.terminated = false;
                if let Some(upd_s) = update {
                    self.emit_stmt(upd_s)?;
                }
                push_inst(&mut self.body, OP_BRANCH, &[header_lbl]);
                push_inst(&mut self.body, OP_LABEL, &[merge_lbl]);
                self.terminated = false;
                self.locals = saved;
                Ok(())
            }
            Stmt::While { cond, body, .. } => self.emit_stmt(&Stmt::For {
                init: None,
                cond: Some(cond.clone()),
                update: None,
                body: body.clone(),
                span: Default::default(),
            }),
            Stmt::Loop { body, continuing, .. } => {
                let saved = self.locals.clone();
                let header_lbl = self.b.alloc_id();
                let body_lbl = self.b.alloc_id();
                let cont_lbl = self.b.alloc_id();
                let merge_lbl = self.b.alloc_id();
                push_inst(&mut self.body, OP_BRANCH, &[header_lbl]);
                push_inst(&mut self.body, OP_LABEL, &[header_lbl]);
                push_inst(&mut self.body, OP_LOOP_MERGE, &[merge_lbl, cont_lbl, 0]);
                push_inst(&mut self.body, OP_BRANCH, &[body_lbl]);
                push_inst(&mut self.body, OP_LABEL, &[body_lbl]);
                self.terminated = false;
                self.loop_stack.push((merge_lbl, cont_lbl));
                self.emit_block(body)?;
                self.loop_stack.pop();
                if !self.terminated {
                    push_inst(&mut self.body, OP_BRANCH, &[cont_lbl]);
                }
                push_inst(&mut self.body, OP_LABEL, &[cont_lbl]);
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
                    let prefix = if break_if_cond.is_some() { &cont[..cont.len() - 1] } else { cont.as_slice() };
                    self.loop_stack.push((merge_lbl, cont_lbl));
                    self.emit_block(prefix)?;
                    self.loop_stack.pop();
                    if let Some(cond) = break_if_cond && !self.terminated {
                        let c = self.emit_expr(cond, Some(&Type::Scalar(Scalar::Bool)))?;
                        push_inst(&mut self.body, OP_BRANCH_CONDITIONAL, &[c.id, merge_lbl, header_lbl]);
                        self.terminated = true;
                    }
                }
                if !self.terminated {
                    push_inst(&mut self.body, OP_BRANCH, &[header_lbl]);
                }
                push_inst(&mut self.body, OP_LABEL, &[merge_lbl]);
                self.terminated = false;
                self.locals = saved;
                Ok(())
            }
            Stmt::Switch { selector, cases, .. } => {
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
                        let lit = matrix::eval_switch_selector(self.b.module, s_expr, signed)?;
                        sw_words.push(lit);
                        sw_words.push(lbl);
                    }
                }
                push_inst(&mut self.body, OP_SELECTION_MERGE, &[merge_lbl, 0]);
                push_inst(&mut self.body, OP_SWITCH, &sw_words);
                let enclosing_cont = self.loop_stack.last().map(|&(_, c)| c);
                self.loop_stack.push((merge_lbl, enclosing_cont.unwrap_or(merge_lbl)));
                let cases_start = self.body.len();
                for (c, &lbl) in cases.iter().zip(&case_lbls) {
                    push_inst(&mut self.body, OP_LABEL, &[lbl]);
                    self.terminated = false;
                    let saved = self.locals.clone();
                    self.emit_block(&c.body)?;
                    if !self.terminated {
                        push_inst(&mut self.body, OP_BRANCH, &[merge_lbl]);
                    }
                    self.locals = saved;
                }
                self.loop_stack.pop();
                push_inst(&mut self.body, OP_LABEL, &[merge_lbl]);
                if default_lbl != merge_lbl
                    && !matrix::body_branches_to(&self.body[cases_start..], merge_lbl)
                {
                    self.emit_unreachable_return()?;
                } else {
                    self.terminated = false;
                }
                Ok(())
            }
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
        match expr {
            Expr::Lit(Literal::Bool(v)) => {
                Ok(Val { id: self.b.intern_const_bool(*v)?, ty: Type::Scalar(Scalar::Bool) })
            }
            Expr::Lit(Literal::Int(v, suffix)) => match (suffix, hint) {
                (Some('u'), _) | (None, Some(Type::Scalar(Scalar::U32))) => {
                    Ok(Val { id: self.b.intern_const_u32(*v as u32)?, ty: Type::Scalar(Scalar::U32) })
                }
                (None, Some(Type::Scalar(Scalar::F32))) => {
                    Ok(Val { id: self.b.intern_const_f32(*v as f32)?, ty: Type::Scalar(Scalar::F32) })
                }
                _ => Ok(Val { id: self.b.intern_const_i32(*v as i32)?, ty: Type::Scalar(Scalar::I32) }),
            },
            Expr::Lit(Literal::Float(v, _)) => {
                Ok(Val { id: self.b.intern_const_f32(*v as f32)?, ty: Type::Scalar(Scalar::F32) })
            }
            Expr::Ident(name) => {
                if let Some(slot) = self.locals.get(name).cloned() {
                    return match slot {
                        LocalSlot::Value(v) | LocalSlot::Const { val: v, .. } => Ok(v),
                        LocalSlot::Var { ptr_id, ty } => self.load_from_ptr(ptr_id, &ty, SC_FUNCTION),
                        LocalSlot::HandlePtr { ptr_id, ty, ms } => {
                            let spv_ty = self.b.intern_type(self.b.handle_spv_type(&ty, ms)?)?;
                            let id = self.b.alloc_id();
                            push_inst(&mut self.body, OP_LOAD, &[spv_ty, id, ptr_id]);
                            Ok(Val { id, ty })
                        }
                    };
                }
                if let Some(g) = self.b.globals.get(name).cloned() {
                    if g.ms {
                        let spv_ty = self.b.intern_type(self.b.handle_spv_type(&g.ty, true)?)?;
                        let id = self.b.alloc_id();
                        push_inst(&mut self.body, OP_LOAD, &[spv_ty, id, g.var_id]);
                        return Ok(Val { id, ty: g.ty });
                    }
                    if g.storage_class == SC_UNIFORM && g.wrapped_block && let Type::Mat(c, 2, _) = g.ty {
                        return self.load_split_uniform_mat(g.var_id, 0, c);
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
                            _ => Ok(Val { id: self.b.intern_const_f32(v as f32)?, ty: Type::Scalar(Scalar::F32) }),
                        };
                    }
                }
                if let Some(cv) = self.b.module.const_value(name) {
                    return match cv {
                        crate::wgsl::check::ConstValue::Bool(v) => Ok(Val { id: self.b.intern_const_bool(v)?, ty: Type::Scalar(Scalar::Bool) }),
                        crate::wgsl::check::ConstValue::U32(v) => Ok(Val { id: self.b.intern_const_u32(v)?, ty: Type::Scalar(Scalar::U32) }),
                        crate::wgsl::check::ConstValue::I32(v) => Ok(Val { id: self.b.intern_const_i32(v)?, ty: Type::Scalar(Scalar::I32) }),
                        crate::wgsl::check::ConstValue::F32(v) => Ok(Val { id: self.b.intern_const_f32(v)?, ty: Type::Scalar(Scalar::F32) }),
                        crate::wgsl::check::ConstValue::AbstractInt(v) => Ok(Val { id: self.b.intern_const_i32(v as i32)?, ty: Type::Scalar(Scalar::I32) }),
                        crate::wgsl::check::ConstValue::AbstractFloat(v) => Ok(Val { id: self.b.intern_const_f32(v as f32)?, ty: Type::Scalar(Scalar::F32) }),
                    };
                }
                if let Some(cv) = self.try_emit_const_ident(name)? {
                    return Ok(cv);
                }
                Err(WgslError::msg(format!("SPIR-V: unknown identifier '{name}'")))
            }
            Expr::Unary { op, expr } => {
                let v = self.emit_expr(expr, hint)?;
                if *op == UnOp::Neg && let Type::Mat(c, r, _) = v.ty {
                    return self.emit_matrix_negate(v.id, c, r);
                }
                let ty_id = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                let id = self.b.alloc_id();
                let spv_op = match op {
                    UnOp::Neg => if is_float(&v.ty) { OP_F_NEGATE } else { OP_S_NEGATE },
                    UnOp::Not => OP_LOGICAL_NOT,
                    UnOp::BitNot => OP_NOT,
                    _ => return Ok(v),
                };
                push_inst(&mut self.body, spv_op, &[ty_id, id, v.id]);
                Ok(Val { id, ty: v.ty })
            }
            Expr::Binary { op, left, right } => {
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
                if let Ok((ptr_id, ty)) = self.emit_lvalue(expr) {
                    let sc = self.lvalue_storage_class(expr);
                    return self.load_from_ptr(ptr_id, &ty, sc);
                }
                let bv = self.emit_expr(base, None)?;
                if let Type::Struct(sn) = &bv.ty {
                    let sl = self.b.module.struct_layout(sn).cloned()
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
                    let indices: Vec<u32> = field
                        .bytes()
                        .map(|c| match c {
                            b'x' | b'r' => Ok(0u32),
                            b'y' | b'g' => Ok(1u32),
                            b'z' | b'b' => Ok(2u32),
                            b'w' | b'a' => Ok(3u32),
                            _ => Err(WgslError::msg(format!("invalid swizzle '{field}'"))),
                        })
                        .collect::<Result<_, _>>()?;
                    if indices.len() == 1 {
                        let st = Type::Scalar(s);
                        let st_id = self.b.intern_type(self.b.spv_type_for(&st, false)?)?;
                        let id = self.b.alloc_id();
                        push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[st_id, id, bv.id, indices[0]]);
                        return Ok(Val { id, ty: st });
                    }
                    let vt = Type::Vec(indices.len() as u8, s);
                    let vt_id = self.b.intern_type(self.b.spv_type_for(&vt, false)?)?;
                    let id = self.b.alloc_id();
                    let mut w = vec![vt_id, id, bv.id, bv.id];
                    w.extend_from_slice(&indices);
                    push_inst(&mut self.body, OP_VECTOR_SHUFFLE, &w);
                    return Ok(Val { id, ty: vt });
                }
                Err(WgslError::msg(format!("SPIR-V: cannot access '.{field}' on {:?}", bv.ty)))
            }
            Expr::Index { base, index } => {
                if let Ok((ptr_id, ty)) = self.emit_lvalue(expr) {
                    let sc = self.lvalue_storage_class(expr);
                    return self.load_from_ptr(ptr_id, &ty, sc);
                }
                // Value-based array index: spill to Function temporary and OpAccessChain
                let bv = self.emit_expr(base, None)?;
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
