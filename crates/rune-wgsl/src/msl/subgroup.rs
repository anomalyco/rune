//! MSL lowering for WGSL `enable subgroups;` built-in functions (SIMD-group and quad-group ops).

#![forbid(unsafe_code)]

use super::MslWriter;
use crate::ast::Expr;
use crate::check::{Scalar, Type};

impl MslWriter<'_> {
    fn is_shadowed_subgroup_builtin(&self, callee: &str) -> bool {
        self.fn_by_name.contains_key(callee)
            || self.struct_names.contains(callee)
            || self.module.aliases.contains_key(callee)
    }

    /// Infers the WGSL return type of a subgroup built-in call for MSL `let`/`var` typing.
    pub(super) fn resolve_subgroup_builtin_type(
        &self,
        callee: &str,
        args: &[Expr],
        expected: Option<Scalar>,
    ) -> Option<Type> {
        if self.is_shadowed_subgroup_builtin(callee) {
            return None;
        }
        match callee {
            "subgroupElect" | "subgroupAll" | "subgroupAny" => Some(Type::Scalar(Scalar::Bool)),
            "subgroupBallot" => Some(Type::Vec(4, Scalar::U32)),
            "subgroupAdd"
            | "subgroupExclusiveAdd"
            | "subgroupInclusiveAdd"
            | "subgroupMul"
            | "subgroupExclusiveMul"
            | "subgroupInclusiveMul"
            | "subgroupMin"
            | "subgroupMax"
            | "subgroupAnd"
            | "subgroupOr"
            | "subgroupXor"
            | "subgroupBroadcast"
            | "subgroupBroadcastFirst"
            | "subgroupShuffle"
            | "subgroupShuffleXor"
            | "subgroupShuffleUp"
            | "subgroupShuffleDown"
            | "quadBroadcast"
            | "quadSwapX"
            | "quadSwapY"
            | "quadSwapDiagonal" => {
                args.first().and_then(|a| self.resolve_msl_expr_type(a, expected))
            }
            _ => None,
        }
    }

    /// Returns the expected scalar type for argument `idx` of a subgroup built-in call.
    pub(super) fn subgroup_builtin_arg_expected(
        &self,
        callee: &str,
        idx: usize,
        expected: Option<Scalar>,
    ) -> Option<Option<Scalar>> {
        if self.is_shadowed_subgroup_builtin(callee) {
            return None;
        }
        match callee {
            "subgroupAll" | "subgroupAny" | "subgroupBallot" => Some(Some(Scalar::Bool)),
            "subgroupBroadcast"
            | "subgroupShuffle"
            | "subgroupShuffleXor"
            | "subgroupShuffleUp"
            | "subgroupShuffleDown"
            | "quadBroadcast"
                if idx == 1 =>
            {
                Some(Some(Scalar::U32))
            }
            "subgroupAdd"
            | "subgroupExclusiveAdd"
            | "subgroupInclusiveAdd"
            | "subgroupMul"
            | "subgroupExclusiveMul"
            | "subgroupInclusiveMul"
            | "subgroupMin"
            | "subgroupMax"
            | "subgroupAnd"
            | "subgroupOr"
            | "subgroupXor"
            | "subgroupBroadcast"
            | "subgroupBroadcastFirst"
            | "subgroupShuffle"
            | "subgroupShuffleXor"
            | "subgroupShuffleUp"
            | "subgroupShuffleDown"
            | "quadBroadcast"
            | "quadSwapX"
            | "quadSwapY"
            | "quadSwapDiagonal" => Some(expected),
            _ => None,
        }
    }

    /// Emits the MSL expression for a WGSL subgroup or quad built-in call, if `callee` matches.
    pub(super) fn emit_msl_subgroup_call(&self, callee: &str, a: &[String]) -> Option<String> {
        if self.is_shadowed_subgroup_builtin(callee) {
            return None;
        }
        let out = match (callee, a) {
            ("subgroupElect", []) => "metal::simd_is_first()".to_owned(),
            ("subgroupAll", [e]) => format!("metal::simd_all({e})"),
            ("subgroupAny", [e]) => format!("metal::simd_any({e})"),
            ("subgroupBallot", [e]) => format!(
                "uint4(as_type<uint2>(static_cast<uint64_t>(static_cast<metal::simd_vote::vote_t>(metal::simd_ballot({e})))), 0u, 0u)"
            ),
            ("subgroupAdd", [e]) => format!("metal::simd_sum({e})"),
            ("subgroupExclusiveAdd", [e]) => format!("metal::simd_prefix_exclusive_sum({e})"),
            ("subgroupInclusiveAdd", [e]) => format!("metal::simd_prefix_inclusive_sum({e})"),
            ("subgroupMul", [e]) => format!("metal::simd_product({e})"),
            ("subgroupExclusiveMul", [e]) => format!("metal::simd_prefix_exclusive_product({e})"),
            ("subgroupInclusiveMul", [e]) => format!("metal::simd_prefix_inclusive_product({e})"),
            ("subgroupMin", [e]) => format!("metal::simd_min({e})"),
            ("subgroupMax", [e]) => format!("metal::simd_max({e})"),
            ("subgroupAnd", [e]) => format!("metal::simd_and({e})"),
            ("subgroupOr", [e]) => format!("metal::simd_or({e})"),
            ("subgroupXor", [e]) => format!("metal::simd_xor({e})"),
            ("subgroupBroadcast", [e, id]) => format!("metal::simd_broadcast({e}, ushort({id}))"),
            ("subgroupBroadcastFirst", [e]) => format!("metal::simd_broadcast_first({e})"),
            ("subgroupShuffle", [e, id]) => format!("metal::simd_shuffle({e}, ushort({id}))"),
            ("subgroupShuffleXor", [e, m]) => format!("metal::simd_shuffle_xor({e}, ushort({m}))"),
            ("subgroupShuffleUp", [e, d]) => format!("metal::simd_shuffle_up({e}, ushort({d}))"),
            ("subgroupShuffleDown", [e, d]) => {
                format!("metal::simd_shuffle_down({e}, ushort({d}))")
            }
            ("quadBroadcast", [e, id]) => format!("metal::quad_broadcast({e}, ushort({id}))"),
            ("quadSwapX", [e]) => format!("metal::quad_shuffle_xor({e}, ushort(1u))"),
            ("quadSwapY", [e]) => format!("metal::quad_shuffle_xor({e}, ushort(2u))"),
            ("quadSwapDiagonal", [e]) => format!("metal::quad_shuffle_xor({e}, ushort(3u))"),
            _ => return None,
        };
        Some(out)
    }
}
