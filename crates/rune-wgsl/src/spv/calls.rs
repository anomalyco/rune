//! SPIR-V 1.3 call, constructor, texture, and GLSL.std.450 builtin emission.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::fn_emit::{FnCtx, LocalSlot};
use super::*;
use crate::{WgslError, WgslStage};
use crate::ast::{Expr, FnDecl, Literal, TemplateArg, UnOp, collect_fn_calls};
use crate::check::{Scalar, Type, ValidatedModule};

#[path = "ext_builtins.rs"]
mod ext_builtins;
#[cfg(test)]
#[path = "ext_builtins_tests.rs"]
mod ext_builtins_tests;
#[path = "ops.rs"]
mod ops;
#[cfg(test)]
#[path = "ops_tests.rs"]
mod ops_tests;

pub(super) use ext_builtins::{
    MEM_SEM_NONE, MEM_SEM_WORKGROUP, OP_ATOMIC_STORE, OP_CONTROL_BARRIER, SCOPE_WORKGROUP,
};
pub(super) use ops::{is_float, is_module_const_or_override_half, resolve_logical_type, scalar_of};
use ops::with_scalar;

const OP_ARRAY_LENGTH: u16 = 68;
pub(super) const OP_DPDX: u16 = 207;
pub(super) const OP_DPDY: u16 = 208;
pub(super) const OP_FWIDTH: u16 = 209;
pub(super) const OP_DPDX_FINE: u16 = 210;
pub(super) const OP_DPDY_FINE: u16 = 211;
pub(super) const OP_FWIDTH_FINE: u16 = 212;
pub(super) const OP_DPDX_COARSE: u16 = 213;
pub(super) const OP_DPDY_COARSE: u16 = 214;
pub(super) const OP_FWIDTH_COARSE: u16 = 215;

// GLSL.std.450 instruction numbers
pub(super) const GLSL_ROUND_EVEN: u32 = 2;
const GLSL_F_ABS: u32 = 4;
const GLSL_S_ABS: u32 = 5;
pub(super) const GLSL_F_SIGN: u32 = 6;
pub(super) const GLSL_S_SIGN: u32 = 7;
const GLSL_FLOOR: u32 = 8;
const GLSL_CEIL: u32 = 9;
const GLSL_FRACT: u32 = 10;
const GLSL_SIN: u32 = 13;
const GLSL_COS: u32 = 14;
pub(super) const GLSL_ATAN: u32 = 18;
pub(super) const GLSL_SINH: u32 = 19;
pub(super) const GLSL_ATAN2: u32 = 25;
const GLSL_POW: u32 = 26;
const GLSL_EXP: u32 = 27;
const GLSL_LOG: u32 = 28;
const GLSL_SQRT: u32 = 31;
const GLSL_INV_SQRT: u32 = 32;
const GLSL_F_MIN: u32 = 37;
const GLSL_U_MIN: u32 = 38;
const GLSL_S_MIN: u32 = 39;
const GLSL_F_MAX: u32 = 40;
const GLSL_U_MAX: u32 = 41;
const GLSL_S_MAX: u32 = 42;
const GLSL_F_CLAMP: u32 = 43;
const GLSL_U_CLAMP: u32 = 44;
const GLSL_S_CLAMP: u32 = 45;
const GLSL_F_MIX: u32 = 46;
pub(super) const GLSL_SMOOTH_STEP: u32 = 49;
const GLSL_PACK_SNORM_4X8: u32 = 54;
const GLSL_PACK_UNORM_4X8: u32 = 55;
const GLSL_PACK_SNORM_2X16: u32 = 56;
const GLSL_PACK_UNORM_2X16: u32 = 57;
const GLSL_PACK_HALF_2X16: u32 = 58;
const GLSL_UNPACK_SNORM_2X16: u32 = 60;
const GLSL_UNPACK_UNORM_2X16: u32 = 61;
const GLSL_UNPACK_HALF_2X16: u32 = 62;
const GLSL_UNPACK_SNORM_4X8: u32 = 63;
const GLSL_UNPACK_UNORM_4X8: u32 = 64;
const GLSL_LENGTH: u32 = 66;
pub(super) const GLSL_CROSS: u32 = 68;
const GLSL_NORMALIZE: u32 = 69;

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn emit_call(
        &mut self,
        callee: &str,
        template_args: &[TemplateArg],
        args: &[Expr],
    ) -> Result<Val, WgslError> {
        // Struct constructor
        let module = self.b.module;
        if let Some(sl) = module.struct_layout(callee) {
            if args.is_empty() {
                return self.zero_value(&Type::Struct(callee.to_owned()));
            }
            if args.len() != sl.fields.len() {
                return Err(WgslError::msg(format!(
                    "SPIR-V: struct '{callee}' expects {} fields, got {}",
                    sl.fields.len(),
                    args.len()
                )));
            }
            let mut vals = Vec::with_capacity(args.len());
            for (a, fl) in args.iter().zip(&sl.fields) {
                let v = self.emit_expr(a, Some(&fl.ty))?;
                vals.push(self.coerce(v, &fl.ty)?.id);
            }
            let st_id = self.b.intern_type(SpvType::Struct {
                name: callee.to_owned(),
                mode: StructLayoutMode::Plain,
            })?;
            let id = self.emit_composite(st_id, &vals)?;
            return Ok(Val { id, ty: Type::Struct(callee.to_owned()) });
        }

        // Scalar constructors & casts: f32/f16/u32/i32/bool (0-arg zero or 1-arg cast)
        if matches!(callee, "f32" | "f16" | "u32" | "i32" | "bool") && args.len() <= 1 {
            let emit_ty = match callee {
                "f32" => Type::Scalar(Scalar::F32),
                "f16" => Type::Scalar(self.b.float_scalar(true)),
                "u32" => Type::Scalar(Scalar::U32),
                "i32" => Type::Scalar(Scalar::I32),
                _ => Type::Scalar(Scalar::Bool),
            };
            let mut out = if args.is_empty() {
                self.zero_value(&emit_ty)?
            } else {
                let v = self.emit_expr(&args[0], Some(&emit_ty))?;
                self.convert_value(v, &emit_ty)?
            };
            if callee == "f16" {
                out.ty = Type::Scalar(Scalar::F16);
            }
            return Ok(out);
        }

        // Vector constructors: vec2/vec3/vec4 / vec2f / vec2h / vec2u / vec2i ...
        if let Some((n, scalar_opt)) = parse_vec_ctor(callee, template_args, self.b.module) {
            return self.emit_vec_ctor(callee, n, scalar_opt, template_args, args);
        }

        // Matrix constructors (including aliases): matCxR / matCxRf / matCxRh
        if let Some(mat_val) = self.try_emit_mat_ctor(callee, template_args, args)? {
            return Ok(mat_val);
        }

        // Fixed array constructor: array(a, b, c) / array<T, N>(...) / array<T, N>()
        if callee == "array" {
            return self.emit_array_ctor(template_args, args);
        }

        // Bitcast (including widened f16 half-float pack/unpack conversions)
        if callee == "bitcast" && args.len() == 1 {
            return self.emit_bitcast(template_args, &args[0]);
        }

        // User-defined helper function call (checked before builtins to match `check/body.rs`)
        if let Some((fn_id, ret_ty, param_tys)) = self.b.helper_fns.get(callee).cloned() {
            let mut arg_ids = Vec::with_capacity(args.len());
            let mut ptr_args = Vec::new();
            for (idx, (a, pt)) in args.iter().zip(&param_tys).enumerate() {
                if is_handle_type(pt) {
                    arg_ids.push(self.emit_handle_ptr(a)?);
                } else if let Type::Ptr { space, inner, .. } = pt {
                    let pending = self.prepare_ptr_call_arg(idx, a, *space, inner)?;
                    arg_ids.push(pending.ptr_id);
                    ptr_args.push(pending);
                } else {
                    let hint = (!is_float(pt) || accepts_f32_hint(a)).then_some(pt);
                    let v = self.emit_expr(a, hint)?;
                    arg_ids.push(self.coerce(v, pt)?.id);
                }
            }
            let copy_backs = self.copy_in_ptr_call_args(&ptr_args, &mut arg_ids)?;
            let rty_id = self.b.intern_type(self.b.spv_type_for(&ret_ty, false)?)?;
            let id = self.b.alloc_id();
            layout::try_push_inst_parts(&mut self.body, OP_FUNCTION_CALL, &[rty_id, id, fn_id], &arg_ids)?;
            self.flush_ptr_copy_backs(&copy_backs)?;
            return Ok(Val { id, ty: ret_ty });
        }

        // Builtin texture & math functions
        if let Some(val) = self.emit_texture_call(callee, args)? {
            return Ok(val);
        }
        if let Some(val) = self.emit_builtin_call(callee, args)? {
            return Ok(val);
        }

        Err(WgslError::msg(format!("SPIR-V: unsupported call '{callee}'")))
    }

    fn emit_vec_ctor(
        &mut self,
        callee: &str,
        n: u8,
        scalar_opt: Option<Scalar>,
        template_args: &[TemplateArg],
        args: &[Expr],
    ) -> Result<Val, WgslError> {
        let explicit_half = matches!(callee, "vec2h" | "vec3h" | "vec4h")
            || matches!(scalar_opt, Some(Scalar::F16))
            || matches!(
                template_args.first(),
                Some(TemplateArg::Type(t))
                    if matches!(resolve_logical_type(self.b.module, t), Ok(Type::Scalar(Scalar::F16)))
            );
        let scalar_opt = if explicit_half && self.b.native_f16() {
            Some(Scalar::F16)
        } else {
            scalar_opt.map(|s| self.b.spv_scalar(s))
        };
        if args.is_empty() {
            let s = scalar_opt.unwrap_or(Scalar::F32);
            let ty = Type::Vec(n, if explicit_half { Scalar::F16 } else { s });
            return Ok(Val { id: self.zero_value(&Type::Vec(n, s))?.id, ty });
        }
        let mut evals = Vec::with_capacity(args.len());
        let hint = scalar_opt.map(Type::Scalar);
        for a in args {
            evals.push(self.emit_expr(a, hint.as_ref())?);
        }
        let logical_half = explicit_half
            || (scalar_opt.is_none()
                && evals.iter().zip(args).any(|(v, a)| self.is_logical_half_expr(a, &v.ty)));
        let finish = |id: u32, s: Scalar| Val {
            id,
            ty: Type::Vec(n, if logical_half { Scalar::F16 } else { s }),
        };
        let s = scalar_opt.unwrap_or_else(|| {
            if evals.iter().any(|v| is_float(&v.ty)) {
                self.b.float_scalar(logical_half)
            } else if evals.iter().any(|v| scalar_of(&v.ty) == Scalar::U32) {
                Scalar::U32
            } else {
                evals.first().map_or(Scalar::F32, |v| self.b.spv_scalar(scalar_of(&v.ty)))
            }
        });
        let target = Type::Vec(n, s);
        let target_id = self.b.intern_type(self.b.spv_type_for(&target, false)?)?;
        if evals.len() == 1 && matches!(evals[0].ty, Type::Vec(m, _) if m == n) {
            let cv = self.convert_value(evals.pop().unwrap(), &target)?;
            return Ok(finish(cv.id, s));
        }
        if evals.len() == 1 && matches!(evals[0].ty, Type::Scalar(_)) {
            let sv = self.convert_value(evals.pop().unwrap(), &Type::Scalar(s))?;
            let elems = [sv.id; 4];
            return Ok(finish(self.emit_composite(target_id, &elems[..usize::from(n)])?, s));
        }
        let (mut stack, mut heap) = ([0u32; 4], Vec::new());
        let comps = if evals.len() <= stack.len() {
            &mut stack[..evals.len()]
        } else {
            heap.resize(evals.len(), 0);
            heap.as_mut_slice()
        };
        for (slot, v) in comps.iter_mut().zip(evals) {
            *slot = match v.ty {
                Type::Scalar(_) => self.convert_value(v, &Type::Scalar(s))?.id,
                Type::Vec(_, vs) if self.b.spv_scalar(vs) == s => v.id,
                Type::Vec(m, _) => self.convert_value(v, &Type::Vec(m, s))?.id,
                _ => v.id,
            };
        }
        Ok(finish(self.emit_composite(target_id, comps)?, s))
    }

    fn emit_array_ctor(
        &mut self,
        template_args: &[TemplateArg],
        args: &[Expr],
    ) -> Result<Val, WgslError> {
        let elem_hint = match template_args.first() {
            Some(TemplateArg::Type(t)) => Some(resolve_logical_type(self.b.module, t)?),
            _ => None,
        };
        let tpl_len = matrix::resolve_array_len(self.b.module, template_args.get(1))?;
        if args.is_empty() {
            let (Some(elem_ty), Some(n)) = (elem_hint, tpl_len) else {
                return Err(WgslError::msg(
                    "SPIR-V: zero-value array constructor requires element type and length",
                ));
            };
            return self.zero_value(&Type::Array { elem: Box::new(elem_ty), len: Some(n), stride: 0 });
        }
        if let Some(n) = tpl_len
            && args.len() != n as usize
        {
            return Err(WgslError::msg(format!(
                "SPIR-V: array constructor expects {n} elements, got {}",
                args.len()
            )));
        }
        if args.len() > layout::MAX_COMPOSITE_CONSTITUENTS as usize {
            return Err(WgslError::msg(format!(
                "SPIR-V: array constructor with {} elements exceeds OpCompositeConstruct limit",
                args.len()
            )));
        }
        let emit_hint = elem_hint.as_ref().map(|t| self.b.normalize_val_ty(t));
        let mut elems = Vec::with_capacity(args.len());
        for a in args {
            elems.push(self.emit_expr(a, emit_hint.as_ref())?);
        }
        let elem_ty = elem_hint.unwrap_or_else(|| match (args.first(), elems.first()) {
            (Some(a), Some(v)) if self.is_logical_half_expr(a, &v.ty) => {
                with_scalar(&v.ty, Scalar::F16)
            }
            (_, Some(v)) => v.ty.clone(),
            _ => Type::Scalar(Scalar::F32),
        });
        let arr_ty = Type::Array {
            elem: Box::new(elem_ty.clone()),
            len: Some(elems.len() as u32),
            stride: 0,
        };
        let arr_id = self.b.intern_type(self.b.spv_type_for(&arr_ty, false)?)?;
        let mut ids = Vec::with_capacity(elems.len());
        for e in elems {
            ids.push(self.coerce(e, &elem_ty)?.id);
        }
        Ok(Val { id: self.emit_composite(arr_id, &ids)?, ty: arr_ty })
    }

    fn emit_dot(&mut self, a_expr: &Expr, b_expr: &Expr) -> Result<Val, WgslError> {
        let a = self.emit_expr(a_expr, None)?;
        let b_hint = match a.ty {
            Type::Vec(n, s) => Some(Type::Vec(n, self.b.spv_scalar(s))),
            _ => None,
        };
        let b = self.emit_expr(b_expr, b_hint.as_ref())?;
        let n = match (&a.ty, &b.ty) {
            (Type::Vec(na, _), Type::Vec(nb, _)) if na == nb && *na >= 2 => *na,
            _ => {
                return Err(WgslError::msg(format!(
                    "SPIR-V: dot() expects matching vectors, got {:?} and {:?}",
                    a.ty, b.ty
                )));
            }
        };
        if is_float(&a.ty) || is_float(&b.ty) {
            let is_half = self.is_logical_half_expr(a_expr, &a.ty)
                || self.is_logical_half_expr(b_expr, &b.ty);
            let fs = self.b.float_scalar(is_half);
            let vty = Type::Vec(n, fs);
            let (a, b) = (self.coerce(a, &vty)?, self.coerce(b, &vty)?);
            let f_tid = self.b.intern_type(self.b.spv_type_for(&Type::Scalar(fs), false)?)?;
            let id = self.b.alloc_id();
            push_inst(&mut self.body, OP_DOT, &[f_tid, id, a.id, b.id]);
            return Ok(Val { id, ty: Type::Scalar(if is_half { Scalar::F16 } else { Scalar::F32 }) });
        }
        let s = match (self.b.spv_scalar(scalar_of(&a.ty)), self.b.spv_scalar(scalar_of(&b.ty))) {
            (Scalar::U32, Scalar::U32 | Scalar::I32) | (Scalar::I32, Scalar::U32) => Scalar::U32,
            (Scalar::I32, Scalar::I32) => Scalar::I32,
            (sa, sb) => {
                return Err(WgslError::msg(format!(
                    "SPIR-V: dot() expects numeric vectors, got {sa:?} and {sb:?}"
                )));
            }
        };
        let vty = Type::Vec(n, s);
        let (a, b) = (self.coerce(a, &vty)?, self.coerce(b, &vty)?);
        let vec_tid = self.b.intern_type(SpvType::Vec(n, s))?;
        let prod = self.b.alloc_id();
        push_inst(&mut self.body, OP_I_MUL, &[vec_tid, prod, a.id, b.id]);
        let elem_tid = self.b.intern_type(if s == Scalar::U32 { SpvType::U32 } else { SpvType::I32 })?;
        let mut acc = self.b.alloc_id();
        push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[elem_tid, acc, prod, 0]);
        for i in 1..u32::from(n) {
            let (comp, sum) = (self.b.alloc_id(), self.b.alloc_id());
            push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[elem_tid, comp, prod, i]);
            push_inst(&mut self.body, OP_I_ADD, &[elem_tid, sum, acc, comp]);
            acc = sum;
        }
        Ok(Val { id: acc, ty: Type::Scalar(s) })
    }

    fn emit_array_length(&mut self, arg: &Expr) -> Result<Val, WgslError> {
        let target = match arg {
            Expr::Unary { op: UnOp::AddrOf, expr } => expr.as_ref(),
            other => other,
        };
        let (struct_ptr_id, member_idx) = match target {
            Expr::Ident(name) => {
                let g = self.b.globals.get(name).ok_or_else(|| {
                    WgslError::msg(format!("SPIR-V: arrayLength() unknown global '{name}'"))
                })?;
                if g.storage_class != SC_STORAGE_BUFFER
                    || !g.wrapped_block
                    || !matches!(g.ty, Type::Array { len: None, .. })
                {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: arrayLength() requires a runtime-sized storage array, got '{name}'"
                    )));
                }
                (g.var_id, 0u32)
            }
            Expr::Member { base, field } => {
                let Expr::Ident(name) = base.as_ref() else {
                    return Err(WgslError::msg(
                        "SPIR-V: arrayLength() expects a storage global or top-level struct member",
                    ));
                };
                let g = self.b.globals.get(name).ok_or_else(|| {
                    WgslError::msg(format!("SPIR-V: arrayLength() unknown global '{name}'"))
                })?;
                if g.storage_class != SC_STORAGE_BUFFER {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: arrayLength() requires a storage buffer global, got '{name}'"
                    )));
                }
                if g.wrapped_block {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: arrayLength(&{name}.{field}) requires an unwrapped TopBlock storage struct"
                    )));
                }
                let Type::Struct(sn) = &g.ty else {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: arrayLength() member base '{name}' is not a struct"
                    )));
                };
                let sl = self.b.module.struct_layout_for(sn, false).ok_or_else(|| {
                    WgslError::msg(format!("SPIR-V: unknown struct '{sn}' in arrayLength()"))
                })?;
                let (idx, fl) =
                    sl.fields.iter().enumerate().find(|(_, f)| f.name == *field).ok_or_else(
                        || WgslError::msg(format!("SPIR-V: unknown field '{sn}.{field}'")),
                    )?;
                if !matches!(fl.ty, Type::Array { len: None, .. }) || idx + 1 != sl.fields.len() {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: arrayLength(&{name}.{field}) requires a trailing runtime-sized array field"
                    )));
                }
                (g.var_id, idx as u32)
            }
            _ => {
                return Err(WgslError::msg(
                    "SPIR-V: arrayLength() expects a storage runtime-sized array reference",
                ));
            }
        };
        let u32_ty = self.b.intern_type(SpvType::U32)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_ARRAY_LENGTH, &[u32_ty, id, struct_ptr_id, member_idx]);
        Ok(Val { id, ty: Type::Scalar(Scalar::U32) })
    }

    fn emit_builtin_call(&mut self, callee: &str, args: &[Expr]) -> Result<Option<Val>, WgslError> {
        let f32_ty = Type::Scalar(Scalar::F32);
        let val = match callee {
            "select" if args.len() == 3 => {
                let f = self.emit_expr(&args[0], None)?;
                let hint = matches!(f.ty, Type::Scalar(_) | Type::Vec(..))
                    .then(|| Type::Scalar(self.b.spv_scalar(scalar_of(&f.ty))));
                let t = self.emit_expr(&args[1], hint.as_ref())?;
                let (f, t, res_ty) = if matches!(f.ty, Type::Scalar(_) | Type::Vec(..)) {
                    let is_half = self.is_logical_half_expr(&args[0], &f.ty)
                        || self.is_logical_half_expr(&args[1], &t.ty);
                    let target = wide_ty(&[&f.ty, &t.ty], self.b.common_numeric_scalar(&[&f.ty, &t.ty], is_half));
                    let (f, t) = (self.coerce(f, &target)?, self.coerce(t, &target)?);
                    (f, t, maybe_half_ty(target, is_half))
                } else {
                    let t = self.coerce(t, &f.ty)?;
                    let res_ty = f.ty.clone();
                    (f, t, res_ty)
                };
                let mut c = self.emit_expr(&args[2], Some(&Type::Scalar(Scalar::Bool)))?;
                if let Type::Vec(n, _) = res_ty
                    && c.ty == Type::Scalar(Scalar::Bool)
                {
                    let bvec_id = self.b.intern_type(SpvType::Vec(n, Scalar::Bool))?;
                    let elems = [c.id; 4];
                    c = Val {
                        id: self.emit_composite(bvec_id, &elems[..usize::from(n)])?,
                        ty: Type::Vec(n, Scalar::Bool),
                    };
                }
                let res_id_ty = self.b.intern_type(self.b.spv_type_for(&res_ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_SELECT, &[res_id_ty, id, c.id, t.id, f.id]);
                Val { id, ty: res_ty }
            }
            "any" | "all" if args.len() == 1 => {
                let v = self.emit_expr(&args[0], None)?;
                let bool_ty = self.b.intern_type(SpvType::Bool)?;
                let id = self.b.alloc_id();
                let op = if callee == "any" { OP_ANY } else { OP_ALL };
                push_inst(&mut self.body, op, &[bool_ty, id, v.id]);
                Val { id, ty: Type::Scalar(Scalar::Bool) }
            }
            "arrayLength" if args.len() == 1 => self.emit_array_length(&args[0])?,
            "dot" if args.len() == 2 => self.emit_dot(&args[0], &args[1])?,
            "cross" if args.len() == 2 => {
                let a = self.emit_expr(&args[0], None)?;
                let b = self.emit_expr(&args[1], None)?;
                if !matches!(a.ty, Type::Vec(3, s) if s != Scalar::Bool)
                    || !matches!(b.ty, Type::Vec(3, s) if s != Scalar::Bool)
                {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: cross() expects numeric vec3 operands, got {:?} and {:?}",
                        a.ty, b.ty
                    )));
                }
                let is_half = self.any_logical_half(&[(&args[0], &a.ty), (&args[1], &b.ty)]);
                let fs = self.b.float_scalar(is_half);
                let v3 = Type::Vec(3, fs);
                let (a, b) = (self.coerce(a, &v3)?, self.coerce(b, &v3)?);
                let tid = self.b.intern_type(SpvType::Vec(3, fs))?;
                Val { id: self.emit_ext(tid, GLSL_CROSS, &[a.id, b.id]), ty: maybe_half_ty(v3, is_half) }
            }
            "transpose" if args.len() == 1 => self.emit_transpose(&args[0])?,
            "determinant" if args.len() == 1 => self.emit_determinant(&args[0])?,
            "length" if args.len() == 1 => {
                let a = self.emit_expr(&args[0], Some(&f32_ty))?;
                let is_half = self.is_logical_half_expr(&args[0], &a.ty);
                let fs = self.b.float_scalar(is_half);
                let target_ty = wide_ty(&[&a.ty], fs);
                let a = self.splat_or_coerce(a, &target_ty)?;
                let f_ty = Type::Scalar(fs);
                let f_tid = self.b.intern_type(self.b.spv_type_for(&f_ty, false)?)?;
                Val { id: self.emit_ext(f_tid, GLSL_LENGTH, &[a.id]), ty: maybe_half_ty(f_ty, is_half) }
            }
            "round" | "floor" | "ceil" | "fract" | "sin" | "cos" | "atan" | "sinh" | "exp"
            | "log" | "sqrt" | "inverseSqrt" | "normalize"
                if args.len() == 1 =>
            {
                let a = self.emit_expr(&args[0], accepts_f32_hint(&args[0]).then_some(&f32_ty))?;
                let is_half = self.is_logical_half_expr(&args[0], &a.ty);
                let ok_shape = if callee == "normalize" {
                    matches!(a.ty, Type::Vec(_, s) if s != Scalar::Bool)
                } else {
                    matches!(a.ty, Type::Scalar(s) | Type::Vec(_, s) if s != Scalar::Bool)
                };
                if !ok_shape {
                    let kind = if callee == "normalize" { "vector" } else { "scalar or vector" };
                    return Err(WgslError::msg(format!(
                        "SPIR-V: {callee}() requires a numeric {kind}, got {:?}",
                        a.ty
                    )));
                }
                let target_ty = wide_ty(&[&a.ty], self.b.float_scalar(is_half));
                let a = self.splat_or_coerce(a, &target_ty)?;
                let inst = match callee {
                    "round" => GLSL_ROUND_EVEN,
                    "floor" => GLSL_FLOOR,
                    "ceil" => GLSL_CEIL,
                    "fract" => GLSL_FRACT,
                    "sin" => GLSL_SIN,
                    "cos" => GLSL_COS,
                    "atan" => GLSL_ATAN,
                    "sinh" => GLSL_SINH,
                    "exp" => GLSL_EXP,
                    "log" => GLSL_LOG,
                    "sqrt" => GLSL_SQRT,
                    "inverseSqrt" => GLSL_INV_SQRT,
                    _ => GLSL_NORMALIZE,
                };
                let tid = self.b.intern_type(self.b.spv_type_for(&target_ty, false)?)?;
                Val { id: self.emit_ext(tid, inst, &[a.id]), ty: maybe_half_ty(target_ty, is_half) }
            }
            "dpdx" | "dpdy" | "fwidth" | "dpdxFine" | "dpdyFine" | "fwidthFine" | "dpdxCoarse"
            | "dpdyCoarse" | "fwidthCoarse"
                if args.len() == 1 =>
            {
                self.require_stage(callee, WgslStage::Fragment)?;
                let a = self.emit_expr(&args[0], accepts_f32_hint(&args[0]).then_some(&f32_ty))?;
                if self.is_logical_half_expr(&args[0], &a.ty) {
                    return Err(WgslError::msg(format!("SPIR-V: {callee}() does not support f16 operands")));
                }
                if !matches!(a.ty, Type::Scalar(s) | Type::Vec(_, s) if s != Scalar::Bool) {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: {callee}() requires an f32 scalar or vector, got {:?}",
                        a.ty
                    )));
                }
                let target_ty = wide_ty(&[&a.ty], Scalar::F32);
                let a = self.coerce(a, &target_ty)?;
                let (op, need_ctrl) = match callee {
                    "dpdx" => (OP_DPDX, false),
                    "dpdy" => (OP_DPDY, false),
                    "fwidth" => (OP_FWIDTH, false),
                    "dpdxFine" => (OP_DPDX_FINE, true),
                    "dpdyFine" => (OP_DPDY_FINE, true),
                    "fwidthFine" => (OP_FWIDTH_FINE, true),
                    "dpdxCoarse" => (OP_DPDX_COARSE, true),
                    "dpdyCoarse" => (OP_DPDY_COARSE, true),
                    _ => (OP_FWIDTH_COARSE, true),
                };
                self.b.need_derivative_control |= need_ctrl;
                let tid = self.b.intern_type(self.b.spv_type_for(&target_ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, op, &[tid, id, a.id]);
                Val { id, ty: target_ty }
            }
            "abs" | "sign" if args.len() == 1 => {
                let a = self.emit_expr(&args[0], None)?;
                let is_half = self.is_logical_half_expr(&args[0], &a.ty);
                let s = self.b.common_numeric_scalar(&[&a.ty], is_half);
                let res_ty = maybe_half_ty(self.b.normalize_val_ty(&a.ty), is_half);
                let a = self.coerce(a, &res_ty)?;
                let inst = if callee == "abs" {
                    if matches!(s, Scalar::F32 | Scalar::F16) { GLSL_F_ABS } else { GLSL_S_ABS }
                } else {
                    match s {
                        Scalar::F32 | Scalar::F16 => GLSL_F_SIGN,
                        Scalar::I32 => GLSL_S_SIGN,
                        other => {
                            return Err(WgslError::msg(format!(
                                "SPIR-V: sign() requires float or signed integer operand, got {other:?}"
                            )));
                        }
                    }
                };
                let tid = self.b.intern_type(self.b.spv_type_for(&res_ty, false)?)?;
                Val { id: self.emit_ext(tid, inst, &[a.id]), ty: res_ty }
            }
            _ => {
                if let Some(val) = self.emit_subgroup_builtin(callee, args)? {
                    return Ok(Some(val));
                }
                return self.emit_ext_builtin_call(callee, args);
            }
        };
        Ok(Some(val))
    }

    /// Enforces that `callee` is emitted only for `required`, rejecting both incompatible entry
    /// points and helpers statically reachable from any incompatible entry point (mirroring
    /// `check::io::validate_entry_point_derivatives`).
    pub(super) fn require_stage(&self, callee: &str, required: WgslStage) -> Result<(), WgslError> {
        let req = stage_label(required);
        if let Some(stage) = entry_stage(&self.cur_fn.attrs) {
            return if stage == required {
                Ok(())
            } else {
                Err(WgslError::msg(format!("SPIR-V: {callee}() is only valid in {req} shaders")))
            };
        }
        let target = self.cur_fn.name.as_str();
        let funcs = &self.b.module.ast.functions;
        let helpers: HashMap<&str, &FnDecl> = funcs
            .iter()
            .filter(|f| entry_stage(&f.attrs).is_none())
            .map(|f| (f.name.as_str(), f))
            .collect();
        let mut visited: HashSet<&str> = HashSet::new();
        let mut stack: Vec<&FnDecl> = Vec::new();
        let mut calls: Vec<&str> = Vec::new();
        for ep in funcs {
            let Some(stage) = entry_stage(&ep.attrs) else { continue };
            if stage == required {
                continue;
            }
            visited.clear();
            stack.clear();
            stack.push(ep);
            while let Some(cur) = stack.pop() {
                calls.clear();
                collect_fn_calls(&cur.body, &mut calls);
                for &name in &calls {
                    if name == target {
                        let caller = stage_label(stage);
                        return Err(WgslError::msg(format!(
                            "SPIR-V: {callee}() in helper '{target}' is only valid in {req} shaders (called from @{caller} entry point '{}')",
                            ep.name
                        )));
                    }
                    if let Some(&dep) = helpers.get(name)
                        && visited.insert(name)
                    {
                        stack.push(dep);
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn emit_handle_ptr(&self, expr: &Expr) -> Result<u32, WgslError> {
        if let Expr::Ident(name) = expr {
            if let Some(LocalSlot::HandlePtr { ptr_id, .. }) = self.locals.get(name) {
                return Ok(*ptr_id);
            }
            if let Some(g) = self.b.globals.get(name) {
                return Ok(g.var_id);
            }
        }
        Err(WgslError::msg(
            "SPIR-V: texture/sampler argument must be a resource variable or parameter",
        ))
    }
}

fn stage_label(stage: WgslStage) -> &'static str {
    match stage {
        WgslStage::Vertex => "vertex",
        WgslStage::Fragment => "fragment",
        WgslStage::Compute => "compute",
    }
}

fn accepts_f32_hint(mut expr: &Expr) -> bool {
    while let Expr::Unary { op: UnOp::Neg, expr: inner } = expr {
        expr = inner;
    }
    matches!(expr, Expr::Lit(Literal::Int(_, None)))
}

fn maybe_half_ty(ty: Type, is_half: bool) -> Type {
    if is_half { with_scalar(&ty, Scalar::F16) } else { ty }
}

fn wide_ty(tys: &[&Type], s: Scalar) -> Type {
    tys.iter()
        .find_map(|t| match t {
            Type::Vec(n, _) => Some(Type::Vec(*n, s)),
            _ => None,
        })
        .unwrap_or(Type::Scalar(s))
}

pub(super) fn is_handle_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Texture2d(_)
            | Type::Texture3d(_)
            | Type::Texture2dArray(_)
            | Type::TextureCube(_)
            | Type::TextureDepth2d
            | Type::TextureStorage2d { .. }
            | Type::Sampler
            | Type::SamplerComparison
    )
}

pub(super) fn parse_vec_ctor(
    callee: &str,
    template_args: &[TemplateArg],
    module: &ValidatedModule,
) -> Option<(u8, Option<Scalar>)> {
    match callee {
        "vec2f" | "vec2h" => Some((2, Some(Scalar::F32))),
        "vec3f" | "vec3h" => Some((3, Some(Scalar::F32))),
        "vec4f" | "vec4h" => Some((4, Some(Scalar::F32))),
        "vec2u" => Some((2, Some(Scalar::U32))),
        "vec3u" => Some((3, Some(Scalar::U32))),
        "vec4u" => Some((4, Some(Scalar::U32))),
        "vec2i" => Some((2, Some(Scalar::I32))),
        "vec3i" => Some((3, Some(Scalar::I32))),
        "vec4i" => Some((4, Some(Scalar::I32))),
        "vec2" | "vec3" | "vec4" => {
            let n = callee.as_bytes()[3] - b'0';
            let s = match template_args.first() {
                Some(TemplateArg::Type(t)) => match resolve_ast_type(module, t).ok()? {
                    Type::Scalar(s) => Some(s),
                    _ => None,
                },
                _ => None,
            };
            Some((n, s))
        }
        _ => None,
    }
}
