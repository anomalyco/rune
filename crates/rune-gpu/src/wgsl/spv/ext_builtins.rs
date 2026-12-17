//! Extended SPIR-V 1.3 builtins: pack/unpack, min/max/clamp/mix/smoothstep/pow/atan2,
//! unary and multi-arg `GLSL.std.450` float math, `OpQuantizeToF16`, integer bit builtins
//! (with WGSL-clamped `extractBits`/`insertBits` and zero-guarded `count*Zeros`), compute
//! control barriers, and scalar-returning `StorageBuffer` atomics.

#![forbid(unsafe_code)]

use super::ops::{common_numeric_scalar, scalar_of, spv_scalar, with_scalar};
use super::{
    GLSL_ATAN2, GLSL_F_CLAMP, GLSL_F_MAX, GLSL_F_MIN, GLSL_F_MIX, GLSL_PACK_HALF_2X16,
    GLSL_PACK_SNORM_2X16, GLSL_PACK_SNORM_4X8, GLSL_PACK_UNORM_2X16, GLSL_PACK_UNORM_4X8,
    GLSL_POW, GLSL_S_CLAMP, GLSL_S_MAX, GLSL_S_MIN, GLSL_SMOOTH_STEP, GLSL_U_CLAMP, GLSL_U_MAX,
    GLSL_U_MIN, GLSL_UNPACK_HALF_2X16, GLSL_UNPACK_SNORM_2X16, GLSL_UNPACK_SNORM_4X8,
    GLSL_UNPACK_UNORM_2X16, GLSL_UNPACK_UNORM_4X8, accepts_f32_hint, maybe_half_ty, wide_ty,
};
use crate::wgsl::ast::{AccessMode, BinOp, Expr, Literal, UnOp};
use crate::wgsl::check::{ConstValue, Scalar, Type};
use crate::wgsl::spv::fn_emit::{FnCtx, LocalSlot};
use crate::wgsl::spv::texture::MAX_CONST_DEPTH;
use crate::wgsl::spv::{
    OP_BITCAST, OP_I_EQUAL, OP_I_SUB, OP_SELECT, SC_STORAGE_BUFFER, SpvType, Val, push_inst,
};
use crate::wgsl::{WgslError, WgslStage};

// SPIR-V 1.3 core opcodes (verified against unified SPIR-V spec grammar).
pub(super) const OP_QUANTIZE_TO_F16: u16 = 116;
pub(super) const OP_BIT_FIELD_INSERT: u16 = 201;
pub(super) const OP_BIT_FIELD_S_EXTRACT: u16 = 202;
pub(super) const OP_BIT_FIELD_U_EXTRACT: u16 = 203;
pub(super) const OP_BIT_REVERSE: u16 = 204;
pub(super) const OP_BIT_COUNT: u16 = 205;
pub(super) const OP_CONTROL_BARRIER: u16 = 224;
pub(super) const OP_ATOMIC_LOAD: u16 = 227;
pub(super) const OP_ATOMIC_STORE: u16 = 228;
pub(super) const OP_ATOMIC_EXCHANGE: u16 = 229;
pub(super) const OP_ATOMIC_I_ADD: u16 = 234;
pub(super) const OP_ATOMIC_I_SUB: u16 = 235;
pub(super) const OP_ATOMIC_S_MIN: u16 = 236;
pub(super) const OP_ATOMIC_U_MIN: u16 = 237;
pub(super) const OP_ATOMIC_S_MAX: u16 = 238;
pub(super) const OP_ATOMIC_U_MAX: u16 = 239;
pub(super) const OP_ATOMIC_AND: u16 = 240;
pub(super) const OP_ATOMIC_OR: u16 = 241;
pub(super) const OP_ATOMIC_XOR: u16 = 242;

// SPIR-V Scope and MemorySemantics constants.
pub(super) const SCOPE_DEVICE: u32 = 1;
pub(super) const SCOPE_WORKGROUP: u32 = 2;
pub(super) const MEM_SEM_NONE: u32 = 0;
/// `AcquireRelease (0x08) | UniformMemory (0x40)` (covers `StorageBuffer` in GLSL450).
pub(super) const MEM_SEM_STORAGE: u32 = 0x48;
/// `AcquireRelease (0x08) | WorkgroupMemory (0x100)`.
pub(super) const MEM_SEM_WORKGROUP: u32 = 0x108;
/// `AcquireRelease (0x08) | ImageMemory (0x800)`.
pub(super) const MEM_SEM_TEXTURE: u32 = 0x808;

// GLSL.std.450 instruction numbers (verified against GLSL.std.450 grammar).
pub(super) const GLSL_TRUNC: u32 = 3;
pub(super) const GLSL_RADIANS: u32 = 11;
pub(super) const GLSL_DEGREES: u32 = 12;
pub(super) const GLSL_TAN: u32 = 15;
pub(super) const GLSL_ASIN: u32 = 16;
pub(super) const GLSL_ACOS: u32 = 17;
pub(super) const GLSL_COSH: u32 = 20;
pub(super) const GLSL_TANH: u32 = 21;
pub(super) const GLSL_ASINH: u32 = 22;
pub(super) const GLSL_ACOSH: u32 = 23;
pub(super) const GLSL_ATANH: u32 = 24;
pub(super) const GLSL_EXP2: u32 = 29;
pub(super) const GLSL_LOG2: u32 = 30;
pub(super) const GLSL_STEP: u32 = 48;
pub(super) const GLSL_FMA: u32 = 50;
pub(super) const GLSL_LDEXP: u32 = 53;
pub(super) const GLSL_DISTANCE: u32 = 67;
pub(super) const GLSL_FACE_FORWARD: u32 = 70;
pub(super) const GLSL_REFLECT: u32 = 71;
pub(super) const GLSL_REFRACT: u32 = 72;
pub(super) const GLSL_FIND_I_LSB: u32 = 73;
pub(super) const GLSL_FIND_S_MSB: u32 = 74;
pub(super) const GLSL_FIND_U_MSB: u32 = 75;

fn is_numeric_scalar_or_vec(ty: &Type) -> bool {
    matches!(ty, Type::Scalar(s) | Type::Vec(_, s) if *s != Scalar::Bool)
}

fn int_scalar_of(ty: &Type) -> Option<Scalar> {
    match *ty {
        Type::Scalar(s @ (Scalar::I32 | Scalar::U32))
        | Type::Vec(_, s @ (Scalar::I32 | Scalar::U32)) => Some(s),
        _ => None,
    }
}

fn require_int_scalar(callee: &str, ty: &Type) -> Result<Scalar, WgslError> {
    int_scalar_of(ty).ok_or_else(|| {
        WgslError::msg(format!("SPIR-V: {callee}() requires i32 or u32 scalar or vector, got {ty:?}"))
    })
}

fn vec_width(ty: &Type) -> Option<u8> {
    match *ty {
        Type::Vec(n, _) => Some(n),
        _ => None,
    }
}

fn root_ident(mut expr: &Expr) -> Option<&str> {
    loop {
        match expr {
            Expr::Ident(name) => return Some(name.as_str()),
            Expr::Member { base, .. } | Expr::Index { base, .. } => expr = base,
            _ => return None,
        }
    }
}

fn check_compatible_vec_widths(callee: &str, tys: &[&Type]) -> Result<(), WgslError> {
    let mut width: Option<u8> = None;
    for ty in tys {
        if let Some(n) = vec_width(ty) {
            if let Some(prev) = width
                && prev != n
            {
                return Err(WgslError::msg(format!(
                    "SPIR-V: {callee}() requires matching vector widths, got vec{prev} and vec{n}"
                )));
            }
            width = Some(n);
        }
    }
    Ok(())
}

impl<'a, 'b> FnCtx<'a, 'b> {
    fn is_abstract_int_operand(&self, expr: &Expr, allow_locals: bool, depth: usize) -> bool {
        if depth >= MAX_CONST_DEPTH {
            return false;
        }
        match expr {
            Expr::Lit(Literal::Int(_, None)) => true,
            Expr::Ident(name) => {
                if allow_locals && let Some(slot) = self.locals.get(name) {
                    return matches!(slot, LocalSlot::Const { .. });
                }
                matches!(self.b.module.const_value(name), Some(ConstValue::AbstractInt(_)))
                    || self.b.module.ast.consts.iter().any(|c| {
                        c.name == *name
                            && c.ty.is_none()
                            && self.is_abstract_int_operand(&c.init, false, depth + 1)
                    })
            }
            Expr::Unary { op: UnOp::Neg | UnOp::BitNot, expr } => {
                self.is_abstract_int_operand(expr, allow_locals, depth + 1)
            }
            Expr::Binary { op, left, right }
                if matches!(
                    op,
                    BinOp::Add
                        | BinOp::Sub
                        | BinOp::Mul
                        | BinOp::Div
                        | BinOp::Mod
                        | BinOp::BitAnd
                        | BinOp::BitOr
                        | BinOp::BitXor
                        | BinOp::Shl
                        | BinOp::Shr
                ) =>
            {
                self.is_abstract_int_operand(left, allow_locals, depth + 1)
                    && self.is_abstract_int_operand(right, allow_locals, depth + 1)
            }
            Expr::Call { callee, template_args, args }
                if matches!(callee.as_str(), "vec2" | "vec3" | "vec4")
                    && template_args.is_empty()
                    && !args.is_empty() =>
            {
                args.iter().all(|a| self.is_abstract_int_operand(a, allow_locals, depth + 1))
            }
            _ => false,
        }
    }

    fn emit_numeric_arg(&mut self, callee: &str, expr: &Expr) -> Result<Val, WgslError> {
        let f32_ty = Type::Scalar(Scalar::F32);
        let v = self.emit_expr(expr, accepts_f32_hint(expr).then_some(&f32_ty))?;
        if !is_numeric_scalar_or_vec(&v.ty) {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() requires a numeric scalar or vector, got {:?}",
                v.ty
            )));
        }
        Ok(v)
    }

    fn emit_matching_float_vecs(
        &mut self,
        callee: &str,
        exprs: &[Expr],
    ) -> Result<(u8, Vec<u32>, bool), WgslError> {
        let mut vals = Vec::with_capacity(exprs.len());
        let mut width: Option<u8> = None;
        let mut is_half = false;
        for expr in exprs {
            let v = self.emit_numeric_arg(callee, expr)?;
            let Type::Vec(w, _) = v.ty else {
                return Err(WgslError::msg(format!(
                    "SPIR-V: {callee}() requires matching numeric vectors, got {:?}",
                    v.ty
                )));
            };
            if let Some(prev) = width
                && prev != w
            {
                return Err(WgslError::msg(format!(
                    "SPIR-V: {callee}() requires matching vector widths, got vec{prev} and vec{w}"
                )));
            }
            width = Some(w);
            is_half |= self.is_logical_half_expr(expr, &v.ty);
            vals.push(v);
        }
        let w = width.unwrap_or(2);
        let vty = Type::Vec(w, Scalar::F32);
        let mut ids = Vec::with_capacity(vals.len());
        for v in vals {
            ids.push(self.coerce(v, &vty)?.id);
        }
        Ok((w, ids, is_half))
    }

    fn emit_int_const(&mut self, ty: &Type, s: Scalar, val: u32) -> Result<u32, WgslError> {
        let c = if s == Scalar::U32 {
            self.b.intern_const_u32(val)?
        } else {
            self.b.intern_const_i32(val as i32)?
        };
        if let Type::Vec(n, _) = *ty {
            let tid = self.b.intern_type(SpvType::Vec(n, s))?;
            let elems = [c; 4];
            Ok(self.emit_composite(tid, &elems[..usize::from(n)]))
        } else {
            Ok(c)
        }
    }

    fn bool_mask_tid(&mut self, ty: &Type) -> Result<u32, WgslError> {
        let bty = match *ty {
            Type::Vec(n, _) => SpvType::Vec(n, Scalar::Bool),
            _ => SpvType::Bool,
        };
        self.b.intern_type(bty)
    }

    /// Clamps `(offset, count)` to `o = min(offset, 32)`, `c = min(count, 32 - o)` per WGSL.
    fn clamp_bit_range(
        &mut self,
        callee: &str,
        off_expr: &Expr,
        cnt_expr: &Expr,
    ) -> Result<(u32, u32), WgslError> {
        let u32_ty = Type::Scalar(Scalar::U32);
        let off = self.emit_expr(off_expr, Some(&u32_ty))?;
        let cnt = self.emit_expr(cnt_expr, Some(&u32_ty))?;
        if !matches!(off.ty, Type::Scalar(Scalar::I32 | Scalar::U32))
            || !matches!(cnt.ty, Type::Scalar(Scalar::I32 | Scalar::U32))
        {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() offset and count must be scalar integers, got {:?} and {:?}",
                off.ty, cnt.ty
            )));
        }
        let off = self.coerce(off, &u32_ty)?;
        let cnt = self.coerce(cnt, &u32_ty)?;
        let u32_tid = self.b.intern_type(SpvType::U32)?;
        let c32 = self.b.intern_const_u32(32)?;
        let clamped_off = self.emit_ext(u32_tid, GLSL_U_MIN, &[off.id, c32]);
        let rem = self.b.alloc_id();
        push_inst(&mut self.body, OP_I_SUB, &[u32_tid, rem, c32, clamped_off]);
        let clamped_cnt = self.emit_ext(u32_tid, GLSL_U_MIN, &[cnt.id, rem]);
        Ok((clamped_off, clamped_cnt))
    }

    fn emit_bit_builtin(&mut self, callee: &str, args: &[Expr]) -> Result<Option<Val>, WgslError> {
        let val = match callee {
            "countOneBits" | "reverseBits" | "firstTrailingBit" | "firstLeadingBit"
                if args.len() == 1 =>
            {
                let v = self.emit_expr(&args[0], None)?;
                let s = require_int_scalar(callee, &v.ty)?;
                let tid = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                let id = match callee {
                    "countOneBits" => {
                        let id = self.b.alloc_id();
                        push_inst(&mut self.body, OP_BIT_COUNT, &[tid, id, v.id]);
                        id
                    }
                    "reverseBits" => {
                        let id = self.b.alloc_id();
                        push_inst(&mut self.body, OP_BIT_REVERSE, &[tid, id, v.id]);
                        id
                    }
                    "firstTrailingBit" => self.emit_ext(tid, GLSL_FIND_I_LSB, &[v.id]),
                    _ => {
                        let inst = if s == Scalar::I32 { GLSL_FIND_S_MSB } else { GLSL_FIND_U_MSB };
                        self.emit_ext(tid, inst, &[v.id])
                    }
                };
                Val { id, ty: v.ty }
            }
            "countTrailingZeros" if args.len() == 1 => {
                let v = self.emit_expr(&args[0], None)?;
                let s = require_int_scalar("countTrailingZeros", &v.ty)?;
                let tid = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                let lsb = self.emit_ext(tid, GLSL_FIND_I_LSB, &[v.id]);
                let zero = self.emit_int_const(&v.ty, s, 0)?;
                let c32 = self.emit_int_const(&v.ty, s, 32)?;
                let bool_tid = self.bool_mask_tid(&v.ty)?;
                let is_zero = self.b.alloc_id();
                push_inst(&mut self.body, OP_I_EQUAL, &[bool_tid, is_zero, v.id, zero]);
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_SELECT, &[tid, id, is_zero, c32, lsb]);
                Val { id, ty: v.ty }
            }
            "countLeadingZeros" if args.len() == 1 => {
                let v = self.emit_expr(&args[0], None)?;
                let s = require_int_scalar("countLeadingZeros", &v.ty)?;
                // Use FindUMsb on bitcast u32 so negative i32 values (MSB = 1) yield 0, not 31 - (-1).
                let u_ty = with_scalar(&v.ty, Scalar::U32);
                let u_tid = self.b.intern_type(self.b.spv_type_for(&u_ty, false)?)?;
                let u_id = if s == Scalar::U32 {
                    v.id
                } else {
                    let bc = self.b.alloc_id();
                    push_inst(&mut self.body, OP_BITCAST, &[u_tid, bc, v.id]);
                    bc
                };
                let msb = self.emit_ext(u_tid, GLSL_FIND_U_MSB, &[u_id]);
                let zero = self.emit_int_const(&u_ty, Scalar::U32, 0)?;
                let c31 = self.emit_int_const(&u_ty, Scalar::U32, 31)?;
                let c32 = self.emit_int_const(&u_ty, Scalar::U32, 32)?;
                let diff = self.b.alloc_id();
                push_inst(&mut self.body, OP_I_SUB, &[u_tid, diff, c31, msb]);
                let bool_tid = self.bool_mask_tid(&v.ty)?;
                let is_zero = self.b.alloc_id();
                push_inst(&mut self.body, OP_I_EQUAL, &[bool_tid, is_zero, u_id, zero]);
                let clz_u = self.b.alloc_id();
                push_inst(&mut self.body, OP_SELECT, &[u_tid, clz_u, is_zero, c32, diff]);
                let id = if s == Scalar::U32 {
                    clz_u
                } else {
                    let tid = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                    let bc = self.b.alloc_id();
                    push_inst(&mut self.body, OP_BITCAST, &[tid, bc, clz_u]);
                    bc
                };
                Val { id, ty: v.ty }
            }
            "extractBits" if args.len() == 3 => {
                let e = self.emit_expr(&args[0], None)?;
                let s = require_int_scalar("extractBits", &e.ty)?;
                let (off, cnt) = self.clamp_bit_range("extractBits", &args[1], &args[2])?;
                let op = if s == Scalar::I32 {
                    OP_BIT_FIELD_S_EXTRACT
                } else {
                    OP_BIT_FIELD_U_EXTRACT
                };
                let tid = self.b.intern_type(self.b.spv_type_for(&e.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, op, &[tid, id, e.id, off, cnt]);
                Val { id, ty: e.ty }
            }
            "insertBits" if args.len() == 4 => {
                let e = self.emit_expr(&args[0], None)?;
                let _ = require_int_scalar("insertBits", &e.ty)?;
                let nb_hint = e.ty.clone();
                let nb = self.emit_expr(&args[1], Some(&nb_hint))?;
                if int_scalar_of(&nb.ty).is_none() || vec_width(&e.ty) != vec_width(&nb.ty) {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: insertBits() newbits must match operand shape and integer type, got {:?} and {:?}",
                        e.ty, nb.ty
                    )));
                }
                let nb = self.coerce(nb, &nb_hint)?;
                let (off, cnt) = self.clamp_bit_range("insertBits", &args[2], &args[3])?;
                let tid = self.b.intern_type(self.b.spv_type_for(&e.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_BIT_FIELD_INSERT, &[tid, id, e.id, nb.id, off, cnt]);
                Val { id, ty: e.ty }
            }
            _ => return Ok(None),
        };
        Ok(Some(val))
    }

    fn emit_atomic_call(&mut self, callee: &str, args: &[Expr]) -> Result<Option<Val>, WgslError> {
        let (expected_args, is_load, is_store) = match callee {
            "atomicLoad" => (1, true, false),
            "atomicStore" => (2, false, true),
            "atomicExchange" | "atomicAdd" | "atomicSub" | "atomicMin" | "atomicMax"
            | "atomicAnd" | "atomicOr" | "atomicXor" => (2, false, false),
            _ => return Ok(None),
        };
        if args.len() != expected_args {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() expects {expected_args} argument(s), got {}",
                args.len()
            )));
        }
        let Expr::Unary { op: UnOp::AddrOf, expr: target } = &args[0] else {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() requires an address-of place (&place) pointing to an atomic"
            )));
        };
        let sc = self.lvalue_storage_class(target);
        if sc != SC_STORAGE_BUFFER {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() only supports storage buffer atomics"
            )));
        }
        if !is_load
            && let Some(root) = root_ident(target)
            && !self.locals.contains_key(root)
            && self
                .b
                .module
                .globals()
                .iter()
                .any(|g| g.name == root && g.access == Some(AccessMode::Read))
        {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() requires a read_write storage buffer, got read-only '{root}'"
            )));
        }
        let (ptr_id, dst_ty) = self.emit_lvalue(target)?;
        let Type::Atomic(scalar @ (Scalar::I32 | Scalar::U32)) = dst_ty else {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() requires pointer to atomic<i32> or atomic<u32>, got {dst_ty:?}"
            )));
        };
        let scope_id = self.b.intern_const_u32(SCOPE_DEVICE)?;
        let sem_id = self.b.intern_const_u32(MEM_SEM_NONE)?;
        if is_load {
            let tid =
                self.b.intern_type(if scalar == Scalar::I32 { SpvType::I32 } else { SpvType::U32 })?;
            let id = self.b.alloc_id();
            push_inst(&mut self.body, OP_ATOMIC_LOAD, &[tid, id, ptr_id, scope_id, sem_id]);
            return Ok(Some(Val { id, ty: Type::Scalar(scalar) }));
        }
        let val_ty = Type::Scalar(scalar);
        let raw = self.emit_expr(&args[1], Some(&val_ty))?;
        if !matches!(raw.ty, Type::Scalar(Scalar::I32 | Scalar::U32)) {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() value must be scalar integer, got {:?}",
                raw.ty
            )));
        }
        let val = self.coerce(raw, &val_ty)?;
        if is_store {
            push_inst(&mut self.body, OP_ATOMIC_STORE, &[ptr_id, scope_id, sem_id, val.id]);
            return Ok(Some(Val { id: 0, ty: Type::Void }));
        }
        let op = match callee {
            "atomicExchange" => OP_ATOMIC_EXCHANGE,
            "atomicAdd" => OP_ATOMIC_I_ADD,
            "atomicSub" => OP_ATOMIC_I_SUB,
            "atomicMin" if scalar == Scalar::I32 => OP_ATOMIC_S_MIN,
            "atomicMin" => OP_ATOMIC_U_MIN,
            "atomicMax" if scalar == Scalar::I32 => OP_ATOMIC_S_MAX,
            "atomicMax" => OP_ATOMIC_U_MAX,
            "atomicAnd" => OP_ATOMIC_AND,
            "atomicOr" => OP_ATOMIC_OR,
            _ => OP_ATOMIC_XOR,
        };
        let tid =
            self.b.intern_type(if scalar == Scalar::I32 { SpvType::I32 } else { SpvType::U32 })?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, op, &[tid, id, ptr_id, scope_id, sem_id, val.id]);
        Ok(Some(Val { id, ty: val_ty }))
    }

    pub(super) fn emit_ext_builtin_call(
        &mut self,
        callee: &str,
        args: &[Expr],
    ) -> Result<Option<Val>, WgslError> {
        let f32_ty = Type::Scalar(Scalar::F32);
        let val = match callee {
            "pack2x16snorm" | "pack2x16unorm" | "pack4x8snorm" | "pack4x8unorm"
            | "pack2x16float"
                if args.len() == 1 =>
            {
                let (lanes, inst) = match callee {
                    "pack2x16snorm" => (2, GLSL_PACK_SNORM_2X16),
                    "pack2x16unorm" => (2, GLSL_PACK_UNORM_2X16),
                    "pack4x8snorm" => (4, GLSL_PACK_SNORM_4X8),
                    "pack4x8unorm" => (4, GLSL_PACK_UNORM_4X8),
                    _ => (2, GLSL_PACK_HALF_2X16),
                };
                let in_ty = Type::Vec(lanes, Scalar::F32);
                let v = self.emit_expr(&args[0], Some(&in_ty))?;
                if !matches!(v.ty, Type::Vec(m, _) if m == lanes) {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: {callee}() expects vec{lanes}, got {:?}",
                        v.ty
                    )));
                }
                let v = self.coerce(v, &in_ty)?;
                let u32_tid = self.b.intern_type(SpvType::U32)?;
                Val { id: self.emit_ext(u32_tid, inst, &[v.id]), ty: Type::Scalar(Scalar::U32) }
            }
            "unpack2x16snorm" | "unpack2x16unorm" | "unpack4x8snorm" | "unpack4x8unorm"
            | "unpack2x16float"
                if args.len() == 1 =>
            {
                let (lanes, inst) = match callee {
                    "unpack2x16snorm" => (2, GLSL_UNPACK_SNORM_2X16),
                    "unpack2x16unorm" => (2, GLSL_UNPACK_UNORM_2X16),
                    "unpack4x8snorm" => (4, GLSL_UNPACK_SNORM_4X8),
                    "unpack4x8unorm" => (4, GLSL_UNPACK_UNORM_4X8),
                    _ => (2, GLSL_UNPACK_HALF_2X16),
                };
                let u32_ty = Type::Scalar(Scalar::U32);
                let v = self.emit_expr(&args[0], Some(&u32_ty))?;
                if !matches!(v.ty, Type::Scalar(_)) {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: {callee}() expects u32 scalar, got {:?}",
                        v.ty
                    )));
                }
                let v = self.coerce(v, &u32_ty)?;
                let out_tid = self.b.intern_type(SpvType::Vec(lanes, Scalar::F32))?;
                Val { id: self.emit_ext(out_tid, inst, &[v.id]), ty: Type::Vec(lanes, Scalar::F32) }
            }
            "min" | "max" if args.len() == 2 => {
                let a = self.emit_expr(&args[0], None)?;
                let hint = Type::Scalar(spv_scalar(scalar_of(&a.ty)));
                let b = self.emit_expr(&args[1], Some(&hint))?;
                let is_half = self.any_logical_half(&[(&args[0], &a.ty), (&args[1], &b.ty)]);
                let s = common_numeric_scalar(&[&a.ty, &b.ty]);
                let target_ty = wide_ty(&[&a.ty, &b.ty], s);
                let (a, b) = (self.splat_or_coerce(a, &target_ty)?, self.splat_or_coerce(b, &target_ty)?);
                let inst = match (callee, s) {
                    ("min", Scalar::F32) => GLSL_F_MIN,
                    ("min", Scalar::U32) => GLSL_U_MIN,
                    ("min", _) => GLSL_S_MIN,
                    ("max", Scalar::F32) => GLSL_F_MAX,
                    ("max", Scalar::U32) => GLSL_U_MAX,
                    _ => GLSL_S_MAX,
                };
                let tid = self.b.intern_type(self.b.spv_type_for(&target_ty, false)?)?;
                Val { id: self.emit_ext(tid, inst, &[a.id, b.id]), ty: maybe_half_ty(target_ty, is_half) }
            }
            "pow" | "atan2" if args.len() == 2 => {
                let a = self.emit_expr(&args[0], Some(&f32_ty))?;
                let b_hint = wide_ty(&[&a.ty], Scalar::F32);
                let b = self.emit_expr(&args[1], Some(&b_hint))?;
                let is_half = self.any_logical_half(&[(&args[0], &a.ty), (&args[1], &b.ty)]);
                let target = wide_ty(&[&a.ty, &b.ty], Scalar::F32);
                let (a, b) = (self.splat_or_coerce(a, &target)?, self.splat_or_coerce(b, &target)?);
                let inst = if callee == "atan2" { GLSL_ATAN2 } else { GLSL_POW };
                let tid = self.b.intern_type(self.b.spv_type_for(&target, false)?)?;
                Val { id: self.emit_ext(tid, inst, &[a.id, b.id]), ty: maybe_half_ty(target, is_half) }
            }
            "clamp" if args.len() == 3 => {
                let a = self.emit_expr(&args[0], None)?;
                let hint = Type::Scalar(spv_scalar(scalar_of(&a.ty)));
                let b = self.emit_expr(&args[1], Some(&hint))?;
                let c = self.emit_expr(&args[2], Some(&hint))?;
                let is_half = self.any_logical_half(&[(&args[0], &a.ty), (&args[1], &b.ty), (&args[2], &c.ty)]);
                let s = common_numeric_scalar(&[&a.ty, &b.ty, &c.ty]);
                let target_ty = wide_ty(&[&a.ty, &b.ty, &c.ty], s);
                let a = self.splat_or_coerce(a, &target_ty)?;
                let b = self.splat_or_coerce(b, &target_ty)?;
                let c = self.splat_or_coerce(c, &target_ty)?;
                let inst = match s {
                    Scalar::F32 => GLSL_F_CLAMP,
                    Scalar::U32 => GLSL_U_CLAMP,
                    _ => GLSL_S_CLAMP,
                };
                let tid = self.b.intern_type(self.b.spv_type_for(&target_ty, false)?)?;
                Val { id: self.emit_ext(tid, inst, &[a.id, b.id, c.id]), ty: maybe_half_ty(target_ty, is_half) }
            }
            "mix" | "smoothstep" if args.len() == 3 => {
                let a = self.emit_expr(&args[0], Some(&f32_ty))?;
                let b = self.emit_expr(&args[1], Some(&f32_ty))?;
                let c = self.emit_expr(&args[2], Some(&f32_ty))?;
                let is_half = self.any_logical_half(&[(&args[0], &a.ty), (&args[1], &b.ty), (&args[2], &c.ty)]);
                let target_ty = wide_ty(&[&a.ty, &b.ty, &c.ty], Scalar::F32);
                let a = self.splat_or_coerce(a, &target_ty)?;
                let b = self.splat_or_coerce(b, &target_ty)?;
                let c = self.splat_or_coerce(c, &target_ty)?;
                let inst = if callee == "mix" { GLSL_F_MIX } else { GLSL_SMOOTH_STEP };
                let tid = self.b.intern_type(self.b.spv_type_for(&target_ty, false)?)?;
                Val { id: self.emit_ext(tid, inst, &[a.id, b.id, c.id]), ty: maybe_half_ty(target_ty, is_half) }
            }
            "trunc" | "radians" | "degrees" | "tan" | "asin" | "acos" | "cosh" | "tanh"
            | "asinh" | "acosh" | "atanh" | "exp2" | "log2"
                if args.len() == 1 =>
            {
                let a = self.emit_numeric_arg(callee, &args[0])?;
                let is_half = self.is_logical_half_expr(&args[0], &a.ty);
                let target = wide_ty(&[&a.ty], Scalar::F32);
                let a = self.splat_or_coerce(a, &target)?;
                let inst = match callee {
                    "trunc" => GLSL_TRUNC,
                    "radians" => GLSL_RADIANS,
                    "degrees" => GLSL_DEGREES,
                    "tan" => GLSL_TAN,
                    "asin" => GLSL_ASIN,
                    "acos" => GLSL_ACOS,
                    "cosh" => GLSL_COSH,
                    "tanh" => GLSL_TANH,
                    "asinh" => GLSL_ASINH,
                    "acosh" => GLSL_ACOSH,
                    "atanh" => GLSL_ATANH,
                    "exp2" => GLSL_EXP2,
                    _ => GLSL_LOG2,
                };
                let tid = self.b.intern_type(self.b.spv_type_for(&target, false)?)?;
                Val { id: self.emit_ext(tid, inst, &[a.id]), ty: maybe_half_ty(target, is_half) }
            }
            "saturate" if args.len() == 1 => {
                let a = self.emit_numeric_arg("saturate", &args[0])?;
                let is_half = self.is_logical_half_expr(&args[0], &a.ty);
                let target = wide_ty(&[&a.ty], Scalar::F32);
                let a = self.splat_or_coerce(a, &target)?;
                let lo_id = self.b.intern_const_f32(0.0)?;
                let hi_id = self.b.intern_const_f32(1.0)?;
                let lo = self.splat_or_coerce(Val { id: lo_id, ty: f32_ty.clone() }, &target)?;
                let hi = self.splat_or_coerce(Val { id: hi_id, ty: f32_ty }, &target)?;
                let tid = self.b.intern_type(self.b.spv_type_for(&target, false)?)?;
                Val {
                    id: self.emit_ext(tid, GLSL_F_CLAMP, &[a.id, lo.id, hi.id]),
                    ty: maybe_half_ty(target, is_half),
                }
            }
            "quantizeToF16" if args.len() == 1 => {
                let a = self.emit_numeric_arg("quantizeToF16", &args[0])?;
                if self.is_logical_half_expr(&args[0], &a.ty) {
                    return Err(WgslError::msg(
                        "SPIR-V: quantizeToF16() requires f32 operands, not f16",
                    ));
                }
                let is_f32 = matches!(a.ty, Type::Scalar(Scalar::F32) | Type::Vec(_, Scalar::F32));
                let is_abs_int = matches!(a.ty, Type::Scalar(Scalar::I32) | Type::Vec(_, Scalar::I32))
                    && self.is_abstract_int_operand(&args[0], true, 0);
                if !is_f32 && !is_abs_int {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: quantizeToF16() requires an f32 scalar or vector, got {:?}",
                        a.ty
                    )));
                }
                let target = wide_ty(&[&a.ty], Scalar::F32);
                let a = self.coerce(a, &target)?;
                let tid = self.b.intern_type(self.b.spv_type_for(&target, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_QUANTIZE_TO_F16, &[tid, id, a.id]);
                Val { id, ty: target }
            }
            "step" if args.len() == 2 => {
                let (a, b) = (self.emit_numeric_arg("step", &args[0])?, self.emit_numeric_arg("step", &args[1])?);
                check_compatible_vec_widths("step", &[&a.ty, &b.ty])?;
                let is_half = self.any_logical_half(&[(&args[0], &a.ty), (&args[1], &b.ty)]);
                let target = wide_ty(&[&a.ty, &b.ty], Scalar::F32);
                let (a, b) = (self.splat_or_coerce(a, &target)?, self.splat_or_coerce(b, &target)?);
                let tid = self.b.intern_type(self.b.spv_type_for(&target, false)?)?;
                Val { id: self.emit_ext(tid, GLSL_STEP, &[a.id, b.id]), ty: maybe_half_ty(target, is_half) }
            }
            "distance" if args.len() == 2 => {
                let (a, b) = (self.emit_numeric_arg("distance", &args[0])?, self.emit_numeric_arg("distance", &args[1])?);
                if vec_width(&a.ty) != vec_width(&b.ty) {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: distance() requires matching operand widths, got {:?} and {:?}",
                        a.ty, b.ty
                    )));
                }
                let is_half = self.any_logical_half(&[(&args[0], &a.ty), (&args[1], &b.ty)]);
                let target = wide_ty(&[&a.ty], Scalar::F32);
                let (a, b) = (self.coerce(a, &target)?, self.coerce(b, &target)?);
                let f32_tid = self.b.intern_type(SpvType::F32)?;
                Val { id: self.emit_ext(f32_tid, GLSL_DISTANCE, &[a.id, b.id]), ty: maybe_half_ty(f32_ty, is_half) }
            }
            "fma" if args.len() == 3 => {
                let a = self.emit_numeric_arg("fma", &args[0])?;
                let b = self.emit_numeric_arg("fma", &args[1])?;
                let c = self.emit_numeric_arg("fma", &args[2])?;
                check_compatible_vec_widths("fma", &[&a.ty, &b.ty, &c.ty])?;
                let is_half =
                    self.any_logical_half(&[(&args[0], &a.ty), (&args[1], &b.ty), (&args[2], &c.ty)]);
                let target = wide_ty(&[&a.ty, &b.ty, &c.ty], Scalar::F32);
                let (a, b, c) = (
                    self.splat_or_coerce(a, &target)?,
                    self.splat_or_coerce(b, &target)?,
                    self.splat_or_coerce(c, &target)?,
                );
                let tid = self.b.intern_type(self.b.spv_type_for(&target, false)?)?;
                Val { id: self.emit_ext(tid, GLSL_FMA, &[a.id, b.id, c.id]), ty: maybe_half_ty(target, is_half) }
            }
            "reflect" | "faceForward"
                if (callee == "reflect" && args.len() == 2)
                    || (callee == "faceForward" && args.len() == 3) =>
            {
                let (w, ids, is_half) = self.emit_matching_float_vecs(callee, args)?;
                let inst = if callee == "reflect" { GLSL_REFLECT } else { GLSL_FACE_FORWARD };
                let tid = self.b.intern_type(SpvType::Vec(w, Scalar::F32))?;
                Val { id: self.emit_ext(tid, inst, &ids), ty: maybe_half_ty(Type::Vec(w, Scalar::F32), is_half) }
            }
            "refract" if args.len() == 3 => {
                let (w, ids, vec_half) = self.emit_matching_float_vecs("refract", &args[..2])?;
                let eta = self.emit_numeric_arg("refract", &args[2])?;
                if !matches!(eta.ty, Type::Scalar(_)) {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: refract() requires scalar numeric eta, got {:?}",
                        eta.ty
                    )));
                }
                let is_half = vec_half || self.is_logical_half_expr(&args[2], &eta.ty);
                let eta = self.coerce(eta, &f32_ty)?;
                let tid = self.b.intern_type(SpvType::Vec(w, Scalar::F32))?;
                Val {
                    id: self.emit_ext(tid, GLSL_REFRACT, &[ids[0], ids[1], eta.id]),
                    ty: maybe_half_ty(Type::Vec(w, Scalar::F32), is_half),
                }
            }
            "ldexp" if args.len() == 2 => {
                let x = self.emit_numeric_arg("ldexp", &args[0])?;
                let i32_ty = Type::Scalar(Scalar::I32);
                let exp = self.emit_expr(&args[1], Some(&i32_ty))?;
                if !matches!(exp.ty, Type::Scalar(Scalar::I32) | Type::Vec(_, Scalar::I32)) {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: ldexp() requires i32 scalar or vector exponent, got {:?}",
                        exp.ty
                    )));
                }
                let w = vec_width(&x.ty);
                if w != vec_width(&exp.ty) {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: ldexp() operand shapes must match, got {:?} and {:?}",
                        x.ty, exp.ty
                    )));
                }
                let is_half = self.is_logical_half_expr(&args[0], &x.ty);
                let x_ty = w.map_or(f32_ty, |n| Type::Vec(n, Scalar::F32));
                let e_ty = w.map_or(i32_ty, |n| Type::Vec(n, Scalar::I32));
                let (x, exp) = (self.coerce(x, &x_ty)?, self.coerce(exp, &e_ty)?);
                let tid = self.b.intern_type(self.b.spv_type_for(&x_ty, false)?)?;
                Val { id: self.emit_ext(tid, GLSL_LDEXP, &[x.id, exp.id]), ty: maybe_half_ty(x_ty, is_half) }
            }
            "workgroupBarrier" | "storageBarrier" | "textureBarrier" => {
                if !args.is_empty() {
                    return Err(WgslError::msg(format!(
                        "SPIR-V: {callee}() expects 0 arguments, got {}",
                        args.len()
                    )));
                }
                self.require_stage(callee, WgslStage::Compute)?;
                let sem_bits = match callee {
                    "workgroupBarrier" => MEM_SEM_WORKGROUP,
                    "storageBarrier" => MEM_SEM_STORAGE,
                    _ => MEM_SEM_TEXTURE,
                };
                let scope = self.b.intern_const_u32(SCOPE_WORKGROUP)?;
                let sem = self.b.intern_const_u32(sem_bits)?;
                push_inst(&mut self.body, OP_CONTROL_BARRIER, &[scope, scope, sem]);
                Val { id: 0, ty: Type::Void }
            }
            _ => {
                if let Some(val) = self.emit_bit_builtin(callee, args)? {
                    return Ok(Some(val));
                }
                return self.emit_atomic_call(callee, args);
            }
        };
        Ok(Some(val))
    }
}
