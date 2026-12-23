//! MSL lowering for WGSL integer bit builtins (`countOneBits`, `reverseBits`,
//! `countLeadingZeros`, `countTrailingZeros`, `firstLeadingBit`, `firstTrailingBit`,
//! `extractBits`, and `insertBits`).

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt::Write as _;

use super::MslWriter;
use super::bindings::alloc_helper_name;
use super::ext_sizes::{ScalarClass, preferred_scalar, scalar_of_type};
use super::helpers::msl_scalar;
use crate::ast::Expr;
use crate::check::{Scalar, Type};

const BIT_FIRST_LEADING: u8 = 1 << 0;
const BIT_FIRST_TRAILING: u8 = 1 << 1;
const BIT_EXTRACT: u8 = 1 << 2;
const BIT_INSERT: u8 = 1 << 3;

/// Collision-free helper names synthesized for WGSL bit builtins that lack a 1:1 MSL intrinsic.
pub(super) struct MslBitHelperNames {
    pub(super) first_leading: String,
    pub(super) first_trailing: String,
    pub(super) extract: String,
    pub(super) insert: String,
}

impl MslBitHelperNames {
    pub(super) fn allocate(used: &mut HashSet<String>) -> Self {
        Self {
            first_leading: alloc_helper_name(used, "_rune_first_leading_bit"),
            first_trailing: alloc_helper_name(used, "_rune_first_trailing_bit"),
            extract: alloc_helper_name(used, "_rune_extract_bits"),
            insert: alloc_helper_name(used, "_rune_insert_bits"),
        }
    }
}

impl MslWriter<'_> {
    pub(super) fn resolve_bit_builtin_type(
        &self,
        callee: &str,
        args: &[Expr],
        expected: Option<Scalar>,
    ) -> Option<Type> {
        let value_args = match callee {
            "countOneBits" | "reverseBits" | "countLeadingZeros" | "countTrailingZeros"
            | "firstLeadingBit" | "firstTrailingBit"
                if args.len() == 1 =>
            {
                &args[..1]
            }
            "extractBits" if args.len() == 3 => &args[..1],
            "insertBits" if args.len() == 4 => &args[..2],
            _ => return None,
        };
        let s = preferred_scalar(self.args_scalar_class(value_args), expected);
        let width = value_args.iter().find_map(|a| match self.resolve_msl_expr_type(a, s) {
            Some(Type::Vec(n, _)) => Some(n),
            _ => None,
        });
        let scalar = s.or_else(|| {
            value_args
                .iter()
                .find_map(|a| self.resolve_msl_expr_type(a, None))
                .as_ref()
                .and_then(scalar_of_type)
        })?;
        Some(width.map_or(Type::Scalar(scalar), |n| Type::Vec(n, scalar)))
    }

    pub(super) fn bit_builtin_arg_expected(
        &self,
        callee: &str,
        args: &[Expr],
        idx: usize,
        expected: Option<Scalar>,
    ) -> Option<Option<Scalar>> {
        match callee {
            "countOneBits" | "reverseBits" | "countLeadingZeros" | "countTrailingZeros"
            | "firstLeadingBit" | "firstTrailingBit" => {
                Some(preferred_scalar(self.args_scalar_class(args), expected))
            }
            "extractBits" => Some(if idx == 0 {
                preferred_scalar(self.args_scalar_class(&args[..args.len().min(1)]), expected)
            } else {
                Some(Scalar::U32)
            }),
            "insertBits" => Some(if idx < 2 {
                preferred_scalar(self.args_scalar_class(&args[..args.len().min(2)]), expected)
            } else {
                Some(Scalar::U32)
            }),
            _ => None,
        }
    }

    fn packed_int_vec3_scalar(&self, expr: &Expr) -> Option<Scalar> {
        let Expr::Member { base, field } = expr else { return None };
        let base_ty = match self.resolve_msl_expr_type(base, None)? {
            Type::Ptr { inner, .. } => *inner,
            other => other,
        };
        let Type::Struct(sn) = base_ty else { return None };
        if !self.buffer_structs.contains(&sn) {
            return None;
        }
        let sl = self.module.struct_layout(&sn)?;
        match sl.fields.iter().find(|f| f.name == *field)?.ty {
            Type::Vec(3, s @ (Scalar::U32 | Scalar::I32)) => Some(s),
            _ => None,
        }
    }

    fn msl_bit_int_arg(
        &self,
        arg: &Expr,
        emitted: &str,
        target: Option<Scalar>,
        unwrap_packed_vec3: bool,
    ) -> String {
        if unwrap_packed_vec3 && let Some(s) = self.packed_int_vec3_scalar(arg) {
            return format!("{}3({emitted})", msl_scalar(s));
        }
        if self.msl_expr_scalar_class(arg) == ScalarClass::AbstractInt
            && !matches!(self.resolve_msl_expr_type(arg, target), Some(Type::Vec(..)))
        {
            let ty = if target == Some(Scalar::U32) { "uint" } else { "int" };
            return format!("{ty}({emitted})");
        }
        emitted.to_owned()
    }

    pub(super) fn emit_msl_bit_builtin_call(
        &self,
        callee: &str,
        args: &[Expr],
        a: &[String],
        expected: Option<Scalar>,
    ) -> Option<String> {
        Some(match callee {
            "countOneBits" if a.len() == 1 => {
                let target = preferred_scalar(self.args_scalar_class(args), expected);
                format!("metal::popcount({})", self.msl_bit_int_arg(&args[0], &a[0], target, true))
            }
            "reverseBits" if a.len() == 1 => {
                let target = preferred_scalar(self.args_scalar_class(args), expected);
                format!(
                    "metal::reverse_bits({})",
                    self.msl_bit_int_arg(&args[0], &a[0], target, true)
                )
            }
            "countLeadingZeros" if a.len() == 1 => {
                let target = preferred_scalar(self.args_scalar_class(args), expected);
                format!("metal::clz({})", self.msl_bit_int_arg(&args[0], &a[0], target, true))
            }
            "countTrailingZeros" if a.len() == 1 => {
                let target = preferred_scalar(self.args_scalar_class(args), expected);
                format!("metal::ctz({})", self.msl_bit_int_arg(&args[0], &a[0], target, true))
            }
            "firstLeadingBit" if a.len() == 1 => {
                self.need_bit_helpers.set(self.need_bit_helpers.get() | BIT_FIRST_LEADING);
                let target = preferred_scalar(self.args_scalar_class(args), expected);
                format!(
                    "{}({})",
                    self.names.bit.first_leading,
                    self.msl_bit_int_arg(&args[0], &a[0], target, false)
                )
            }
            "firstTrailingBit" if a.len() == 1 => {
                self.need_bit_helpers.set(self.need_bit_helpers.get() | BIT_FIRST_TRAILING);
                let target = preferred_scalar(self.args_scalar_class(args), expected);
                format!(
                    "{}({})",
                    self.names.bit.first_trailing,
                    self.msl_bit_int_arg(&args[0], &a[0], target, false)
                )
            }
            "extractBits" if a.len() == 3 => {
                self.need_bit_helpers.set(self.need_bit_helpers.get() | BIT_EXTRACT);
                let target = preferred_scalar(self.args_scalar_class(&args[..1]), expected);
                let e = self.msl_bit_int_arg(&args[0], &a[0], target, false);
                let o = self.msl_bit_int_arg(&args[1], &a[1], Some(Scalar::U32), false);
                let c = self.msl_bit_int_arg(&args[2], &a[2], Some(Scalar::U32), false);
                format!("{}({e}, {o}, {c})", self.names.bit.extract)
            }
            "insertBits" if a.len() == 4 => {
                self.need_bit_helpers.set(self.need_bit_helpers.get() | BIT_INSERT);
                let target = preferred_scalar(self.args_scalar_class(&args[..2]), expected);
                let e = self.msl_bit_int_arg(&args[0], &a[0], target, false);
                let n = self.msl_bit_int_arg(&args[1], &a[1], target, false);
                let o = self.msl_bit_int_arg(&args[2], &a[2], Some(Scalar::U32), false);
                let c = self.msl_bit_int_arg(&args[3], &a[3], Some(Scalar::U32), false);
                format!("{}({e}, {n}, {o}, {c})", self.names.bit.insert)
            }
            _ => return None,
        })
    }

    pub(super) fn write_msl_bit_helpers(&self, out: &mut String) {
        let mask = self.need_bit_helpers.get();
        if mask == 0 {
            return;
        }
        let flb = &self.names.bit.first_leading;
        let ftb = &self.names.bit.first_trailing;
        let ext = &self.names.bit.extract;
        let ins = &self.names.bit.insert;
        for w in ["", "2", "3", "4"] {
            let (u, i) = (format!("uint{w}"), format!("int{w}"));
            if mask & BIT_FIRST_LEADING != 0 {
                writeln!(
                    out,
                    "inline {u} {flb}({u} x) {{ return metal::select({u}(31u) - metal::clz(x), {u}(0xffffffffu), x == {u}(0u)); }}"
                )
                .ok();
                writeln!(
                    out,
                    "inline {i} {flb}({i} x) {{ {i} v = metal::select(x, ~x, x < {i}(0)); return metal::select({i}(31) - metal::clz(v), {i}(-1), v == {i}(0)); }}"
                )
                .ok();
            }
            if mask & BIT_FIRST_TRAILING != 0 {
                writeln!(
                    out,
                    "inline {u} {ftb}({u} x) {{ return metal::select(metal::ctz(x), {u}(0xffffffffu), x == {u}(0u)); }}"
                )
                .ok();
                writeln!(
                    out,
                    "inline {i} {ftb}({i} x) {{ return metal::select(metal::ctz(x), {i}(-1), x == {i}(0)); }}"
                )
                .ok();
            }
            if mask & BIT_EXTRACT != 0 {
                writeln!(
                    out,
                    "inline {u} {ext}({u} e, uint offset, uint count) {{ uint o = metal::min(offset, 32u); uint c = metal::min(count, 32u - o); return (c == 0u) ? {u}(0u) : metal::extract_bits(e, o, c); }}"
                )
                .ok();
                writeln!(
                    out,
                    "inline {i} {ext}({i} e, uint offset, uint count) {{ uint o = metal::min(offset, 32u); uint c = metal::min(count, 32u - o); return (c == 0u) ? {i}(0) : metal::extract_bits(e, o, c); }}"
                )
                .ok();
            }
            if mask & BIT_INSERT != 0 {
                writeln!(
                    out,
                    "inline {u} {ins}({u} e, {u} n, uint offset, uint count) {{ uint o = metal::min(offset, 32u); uint c = metal::min(count, 32u - o); return (c == 0u) ? e : metal::insert_bits(e, n, o, c); }}"
                )
                .ok();
                writeln!(
                    out,
                    "inline {i} {ins}({i} e, {i} n, uint offset, uint count) {{ uint o = metal::min(offset, 32u); uint c = metal::min(count, 32u - o); return (c == 0u) ? e : metal::insert_bits(e, n, o, c); }}"
                )
                .ok();
            }
        }
        out.push('\n');
    }
}
