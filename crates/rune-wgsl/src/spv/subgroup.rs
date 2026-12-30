//! SPIR-V 1.3 lowering for WGSL `enable subgroups;` built-in values and functions
//! (`GroupNonUniform*` capabilities and `OpGroupNonUniform*` instructions).

#![forbid(unsafe_code)]

use super::calls::scalar_of;
use super::fn_emit::FnCtx;
use super::matrix::eval_const_int;
use super::{
    DEC_FLAT, OP_CAPABILITY, OP_DECORATE, SC_INPUT, SpvBuilder, SpvType, Val, push_inst,
};
use crate::ast::Expr;
use crate::check::{Scalar, Type};
use crate::{WgslError, WgslStage};

// SPIR-V 1.3 BuiltIn IDs.
pub(crate) const BI_SUBGROUP_SIZE: u32 = 36;
pub(crate) const BI_SUBGROUP_LOCAL_INVOCATION_ID: u32 = 41;

// SPIR-V 1.3 GroupNonUniform* capabilities (67 is GroupNonUniformClustered, unused by WGSL).
pub(crate) const CAP_GROUP_NON_UNIFORM: u32 = 61;
pub(crate) const CAP_GROUP_NON_UNIFORM_VOTE: u32 = 62;
pub(crate) const CAP_GROUP_NON_UNIFORM_ARITHMETIC: u32 = 63;
pub(crate) const CAP_GROUP_NON_UNIFORM_BALLOT: u32 = 64;
pub(crate) const CAP_GROUP_NON_UNIFORM_SHUFFLE: u32 = 65;
pub(crate) const CAP_GROUP_NON_UNIFORM_SHUFFLE_RELATIVE: u32 = 66;
pub(crate) const CAP_GROUP_NON_UNIFORM_QUAD: u32 = 68;

// SPIR-V 1.3 Scope and GroupOperation enumerants.
pub(crate) const SCOPE_SUBGROUP: u32 = 3;
pub(crate) const GROUP_OP_REDUCE: u32 = 0;
pub(crate) const GROUP_OP_INCLUSIVE_SCAN: u32 = 1;
pub(crate) const GROUP_OP_EXCLUSIVE_SCAN: u32 = 2;

// SPIR-V 1.3 OpGroupNonUniform* opcodes (verified against unified1/spirv.h).
pub(crate) const OP_GROUP_NON_UNIFORM_ELECT: u16 = 333;
pub(crate) const OP_GROUP_NON_UNIFORM_ALL: u16 = 334;
pub(crate) const OP_GROUP_NON_UNIFORM_ANY: u16 = 335;
pub(crate) const OP_GROUP_NON_UNIFORM_BROADCAST: u16 = 337;
pub(crate) const OP_GROUP_NON_UNIFORM_BROADCAST_FIRST: u16 = 338;
pub(crate) const OP_GROUP_NON_UNIFORM_BALLOT: u16 = 339;
pub(crate) const OP_GROUP_NON_UNIFORM_SHUFFLE: u16 = 345;
pub(crate) const OP_GROUP_NON_UNIFORM_SHUFFLE_XOR: u16 = 346;
pub(crate) const OP_GROUP_NON_UNIFORM_SHUFFLE_UP: u16 = 347;
pub(crate) const OP_GROUP_NON_UNIFORM_SHUFFLE_DOWN: u16 = 348;
pub(crate) const OP_GROUP_NON_UNIFORM_I_ADD: u16 = 349;
pub(crate) const OP_GROUP_NON_UNIFORM_F_ADD: u16 = 350;
pub(crate) const OP_GROUP_NON_UNIFORM_I_MUL: u16 = 351;
pub(crate) const OP_GROUP_NON_UNIFORM_F_MUL: u16 = 352;
pub(crate) const OP_GROUP_NON_UNIFORM_S_MIN: u16 = 353;
pub(crate) const OP_GROUP_NON_UNIFORM_U_MIN: u16 = 354;
pub(crate) const OP_GROUP_NON_UNIFORM_F_MIN: u16 = 355;
pub(crate) const OP_GROUP_NON_UNIFORM_S_MAX: u16 = 356;
pub(crate) const OP_GROUP_NON_UNIFORM_U_MAX: u16 = 357;
pub(crate) const OP_GROUP_NON_UNIFORM_F_MAX: u16 = 358;
pub(crate) const OP_GROUP_NON_UNIFORM_BITWISE_AND: u16 = 359;
pub(crate) const OP_GROUP_NON_UNIFORM_BITWISE_OR: u16 = 360;
pub(crate) const OP_GROUP_NON_UNIFORM_BITWISE_XOR: u16 = 361;
pub(crate) const OP_GROUP_NON_UNIFORM_QUAD_BROADCAST: u16 = 365;
pub(crate) const OP_GROUP_NON_UNIFORM_QUAD_SWAP: u16 = 366;

/// Bitmask of SPIR-V 1.3 `GroupNonUniform*` capabilities actually used by an emitted module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SubgroupCaps(u8);

impl SubgroupCaps {
    const BASIC: u8 = 1 << 0;
    const VOTE: u8 = 1 << 1;
    const ARITHMETIC: u8 = 1 << 2;
    const BALLOT: u8 = 1 << 3;
    const SHUFFLE: u8 = 1 << 4;
    const SHUFFLE_RELATIVE: u8 = 1 << 5;
    const QUAD: u8 = 1 << 6;

    #[inline]
    pub(super) fn mark_basic(&mut self) {
        self.0 |= Self::BASIC;
    }

    /// Emits `OpCapability` instructions in ascending capability ID order for every used bit.
    pub(super) fn emit(self, out: &mut Vec<u32>) {
        if self.0 == 0 {
            return;
        }
        const TABLE: [(u8, u32); 7] = [
            (SubgroupCaps::BASIC, CAP_GROUP_NON_UNIFORM),
            (SubgroupCaps::VOTE, CAP_GROUP_NON_UNIFORM_VOTE),
            (SubgroupCaps::ARITHMETIC, CAP_GROUP_NON_UNIFORM_ARITHMETIC),
            (SubgroupCaps::BALLOT, CAP_GROUP_NON_UNIFORM_BALLOT),
            (SubgroupCaps::SHUFFLE, CAP_GROUP_NON_UNIFORM_SHUFFLE),
            (SubgroupCaps::SHUFFLE_RELATIVE, CAP_GROUP_NON_UNIFORM_SHUFFLE_RELATIVE),
            (SubgroupCaps::QUAD, CAP_GROUP_NON_UNIFORM_QUAD),
        ];
        for (bit, cap) in TABLE {
            if (self.0 & bit) != 0 {
                push_inst(out, OP_CAPABILITY, &[cap]);
            }
        }
    }
}

/// Maps `subgroup_size` / `subgroup_invocation_id` to their SPIR-V `BuiltIn` IDs.
pub(super) fn builtin_id(name: &str, stage: WgslStage) -> Option<u32> {
    if !matches!(stage, WgslStage::Compute | WgslStage::Fragment) {
        return None;
    }
    match name {
        "subgroup_size" => Some(BI_SUBGROUP_SIZE),
        "subgroup_invocation_id" => Some(BI_SUBGROUP_LOCAL_INVOCATION_ID),
        _ => None,
    }
}

/// Validates storage class and type of a subgroup `@builtin` I/O variable.
pub(super) fn validate_builtin_io(name: &str, sc: u32, ty: &Type) -> Result<(), WgslError> {
    if !matches!(name, "subgroup_size" | "subgroup_invocation_id") {
        return Ok(());
    }
    if sc != SC_INPUT {
        return Err(WgslError::msg(format!(
            "SPIR-V: @builtin({name}) is only valid on compute or fragment inputs"
        )));
    }
    if *ty != Type::Scalar(Scalar::U32) {
        return Err(WgslError::msg(format!("SPIR-V: @builtin({name}) requires type u32")));
    }
    Ok(())
}

/// Records `GroupNonUniform` and emits `Flat` in fragment shaders (VUID-StandaloneSpirv-Flat-04744).
pub(super) fn decorate_builtin(b: &mut SpvBuilder<'_>, var_id: u32, name: &str, stage: WgslStage) {
    if !matches!(name, "subgroup_size" | "subgroup_invocation_id") {
        return;
    }
    b.subgroup_caps.mark_basic();
    if stage == WgslStage::Fragment {
        push_inst(&mut b.decorations, OP_DECORATE, &[var_id, DEC_FLAT]);
    }
}

fn arith_opcode(callee: &str, scalar: Scalar) -> Result<(u16, u32), WgslError> {
    let is_f = matches!(scalar, Scalar::F32 | Scalar::F16);
    let pair = match callee {
        "subgroupAdd" => (if is_f { OP_GROUP_NON_UNIFORM_F_ADD } else { OP_GROUP_NON_UNIFORM_I_ADD }, GROUP_OP_REDUCE),
        "subgroupInclusiveAdd" => (if is_f { OP_GROUP_NON_UNIFORM_F_ADD } else { OP_GROUP_NON_UNIFORM_I_ADD }, GROUP_OP_INCLUSIVE_SCAN),
        "subgroupExclusiveAdd" => (if is_f { OP_GROUP_NON_UNIFORM_F_ADD } else { OP_GROUP_NON_UNIFORM_I_ADD }, GROUP_OP_EXCLUSIVE_SCAN),
        "subgroupMul" => (if is_f { OP_GROUP_NON_UNIFORM_F_MUL } else { OP_GROUP_NON_UNIFORM_I_MUL }, GROUP_OP_REDUCE),
        "subgroupInclusiveMul" => (if is_f { OP_GROUP_NON_UNIFORM_F_MUL } else { OP_GROUP_NON_UNIFORM_I_MUL }, GROUP_OP_INCLUSIVE_SCAN),
        "subgroupExclusiveMul" => (if is_f { OP_GROUP_NON_UNIFORM_F_MUL } else { OP_GROUP_NON_UNIFORM_I_MUL }, GROUP_OP_EXCLUSIVE_SCAN),
        "subgroupMin" => (match scalar {
            Scalar::F32 | Scalar::F16 => OP_GROUP_NON_UNIFORM_F_MIN,
            Scalar::I32 => OP_GROUP_NON_UNIFORM_S_MIN,
            Scalar::U32 => OP_GROUP_NON_UNIFORM_U_MIN,
            Scalar::Bool => return Err(WgslError::msg("SPIR-V: subgroupMin() requires numeric operand")),
        }, GROUP_OP_REDUCE),
        "subgroupMax" => (match scalar {
            Scalar::F32 | Scalar::F16 => OP_GROUP_NON_UNIFORM_F_MAX,
            Scalar::I32 => OP_GROUP_NON_UNIFORM_S_MAX,
            Scalar::U32 => OP_GROUP_NON_UNIFORM_U_MAX,
            Scalar::Bool => return Err(WgslError::msg("SPIR-V: subgroupMax() requires numeric operand")),
        }, GROUP_OP_REDUCE),
        "subgroupAnd" if !is_f && scalar != Scalar::Bool => (OP_GROUP_NON_UNIFORM_BITWISE_AND, GROUP_OP_REDUCE),
        "subgroupOr" if !is_f && scalar != Scalar::Bool => (OP_GROUP_NON_UNIFORM_BITWISE_OR, GROUP_OP_REDUCE),
        "subgroupXor" if !is_f && scalar != Scalar::Bool => (OP_GROUP_NON_UNIFORM_BITWISE_XOR, GROUP_OP_REDUCE),
        _ => return Err(WgslError::msg(format!("SPIR-V: unsupported operand scalar {scalar:?} for {callee}()"))),
    };
    Ok(pair)
}

impl FnCtx<'_, '_> {
    fn emit_const_lane_u32(&mut self, callee: &str, expr: &Expr) -> Result<u32, WgslError> {
        let Some(iv) = eval_const_int(self.b.module, &self.locals, expr)? else {
            return Err(WgslError::msg(format!(
                "SPIR-V: {callee}() lane index must be a constant integer expression"
            )));
        };
        let idx = u32::try_from(iv.val).map_err(|_| {
            WgslError::msg(format!(
                "SPIR-V: {callee}() lane index must be a non-negative u32 constant, got {}",
                iv.val
            ))
        })?;
        self.b.intern_const_u32(idx)
    }

    fn emit_u32_lane(&mut self, expr: &Expr) -> Result<u32, WgslError> {
        let u32_ty = Type::Scalar(Scalar::U32);
        let v = self.emit_expr(expr, Some(&u32_ty))?;
        Ok(self.coerce(v, &u32_ty)?.id)
    }

    /// Emits a WGSL `subgroups` built-in call, or returns `Ok(None)` for other callees.
    pub(super) fn emit_subgroup_builtin(
        &mut self,
        callee: &str,
        args: &[Expr],
    ) -> Result<Option<Val>, WgslError> {
        let val = match (callee, args) {
            ("subgroupElect", []) => {
                self.b.subgroup_caps.0 |= SubgroupCaps::BASIC;
                let scope = self.b.intern_const_u32(SCOPE_SUBGROUP)?;
                let tid = self.b.intern_type(SpvType::Bool)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_GROUP_NON_UNIFORM_ELECT, &[tid, id, scope]);
                Val { id, ty: Type::Scalar(Scalar::Bool) }
            }
            ("subgroupAll" | "subgroupAny", [pred]) => {
                self.b.subgroup_caps.0 |= SubgroupCaps::VOTE;
                let p = self.emit_expr(pred, Some(&Type::Scalar(Scalar::Bool)))?;
                let scope = self.b.intern_const_u32(SCOPE_SUBGROUP)?;
                let tid = self.b.intern_type(SpvType::Bool)?;
                let id = self.b.alloc_id();
                let op = if callee == "subgroupAll" { OP_GROUP_NON_UNIFORM_ALL } else { OP_GROUP_NON_UNIFORM_ANY };
                push_inst(&mut self.body, op, &[tid, id, scope, p.id]);
                Val { id, ty: Type::Scalar(Scalar::Bool) }
            }
            ("subgroupBallot", [pred]) => {
                self.b.subgroup_caps.0 |= SubgroupCaps::BALLOT;
                let p = self.emit_expr(pred, Some(&Type::Scalar(Scalar::Bool)))?;
                let scope = self.b.intern_const_u32(SCOPE_SUBGROUP)?;
                let res_ty = Type::Vec(4, Scalar::U32);
                let tid = self.b.intern_type(self.b.spv_type_for(&res_ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_GROUP_NON_UNIFORM_BALLOT, &[tid, id, scope, p.id]);
                Val { id, ty: res_ty }
            }
            ("subgroupBroadcastFirst", [e]) => {
                self.b.subgroup_caps.0 |= SubgroupCaps::BALLOT;
                let v = self.emit_expr(e, None)?;
                let scope = self.b.intern_const_u32(SCOPE_SUBGROUP)?;
                let tid = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_GROUP_NON_UNIFORM_BROADCAST_FIRST, &[tid, id, scope, v.id]);
                Val { id, ty: v.ty }
            }
            ("subgroupBroadcast", [e, lane]) => {
                self.b.subgroup_caps.0 |= SubgroupCaps::BALLOT;
                let v = self.emit_expr(e, None)?;
                let lane_id = self.emit_const_lane_u32(callee, lane)?;
                let scope = self.b.intern_const_u32(SCOPE_SUBGROUP)?;
                let tid = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_GROUP_NON_UNIFORM_BROADCAST, &[tid, id, scope, v.id, lane_id]);
                Val { id, ty: v.ty }
            }
            ("subgroupShuffle" | "subgroupShuffleXor" | "subgroupShuffleUp" | "subgroupShuffleDown", [e, arg]) => {
                let (cap, op) = match callee {
                    "subgroupShuffle" => (SubgroupCaps::SHUFFLE, OP_GROUP_NON_UNIFORM_SHUFFLE),
                    "subgroupShuffleXor" => (SubgroupCaps::SHUFFLE, OP_GROUP_NON_UNIFORM_SHUFFLE_XOR),
                    "subgroupShuffleUp" => (SubgroupCaps::SHUFFLE_RELATIVE, OP_GROUP_NON_UNIFORM_SHUFFLE_UP),
                    _ => (SubgroupCaps::SHUFFLE_RELATIVE, OP_GROUP_NON_UNIFORM_SHUFFLE_DOWN),
                };
                self.b.subgroup_caps.0 |= cap;
                let v = self.emit_expr(e, None)?;
                let arg_id = self.emit_u32_lane(arg)?;
                let scope = self.b.intern_const_u32(SCOPE_SUBGROUP)?;
                let tid = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, op, &[tid, id, scope, v.id, arg_id]);
                Val { id, ty: v.ty }
            }
            (
                "subgroupAdd"
                | "subgroupInclusiveAdd"
                | "subgroupExclusiveAdd"
                | "subgroupMul"
                | "subgroupInclusiveMul"
                | "subgroupExclusiveMul"
                | "subgroupMin"
                | "subgroupMax"
                | "subgroupAnd"
                | "subgroupOr"
                | "subgroupXor",
                [e],
            ) => {
                self.b.subgroup_caps.0 |= SubgroupCaps::ARITHMETIC;
                let v = self.emit_expr(e, None)?;
                if !matches!(v.ty, Type::Scalar(_) | Type::Vec(..)) {
                    return Err(WgslError::msg(format!("SPIR-V: {callee}() requires scalar or vector, got {:?}", v.ty)));
                }
                let s = scalar_of(&v.ty);
                let (op, group_op) = arith_opcode(callee, s)?;
                let scope = self.b.intern_const_u32(SCOPE_SUBGROUP)?;
                let tid = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, op, &[tid, id, scope, group_op, v.id]);
                Val { id, ty: v.ty }
            }
            ("quadBroadcast", [e, idx]) => {
                self.b.subgroup_caps.0 |= SubgroupCaps::QUAD;
                let v = self.emit_expr(e, None)?;
                let idx_id = self.emit_const_lane_u32(callee, idx)?;
                let scope = self.b.intern_const_u32(SCOPE_SUBGROUP)?;
                let tid = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_GROUP_NON_UNIFORM_QUAD_BROADCAST, &[tid, id, scope, v.id, idx_id]);
                Val { id, ty: v.ty }
            }
            ("quadSwapX" | "quadSwapY" | "quadSwapDiagonal", [e]) => {
                self.b.subgroup_caps.0 |= SubgroupCaps::QUAD;
                let dir = match callee {
                    "quadSwapX" => 0u32,
                    "quadSwapY" => 1u32,
                    _ => 2u32,
                };
                let v = self.emit_expr(e, None)?;
                let dir_id = self.b.intern_const_u32(dir)?;
                let scope = self.b.intern_const_u32(SCOPE_SUBGROUP)?;
                let tid = self.b.intern_type(self.b.spv_type_for(&v.ty, false)?)?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_GROUP_NON_UNIFORM_QUAD_SWAP, &[tid, id, scope, v.id, dir_id]);
                Val { id, ty: v.ty }
            }
            _ => return Ok(None),
        };
        Ok(Some(val))
    }
}
