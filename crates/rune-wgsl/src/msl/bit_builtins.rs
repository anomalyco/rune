//! MSL lowering for WGSL integer bit builtins (`countOneBits`, `reverseBits`,
//! `countLeadingZeros`, `countTrailingZeros`, `firstLeadingBit`, `firstTrailingBit`,
//! `extractBits`, and `insertBits`) and 2x16 / 4x8 pack/unpack builtins.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt::Write as _;

use super::MslWriter;
use super::bindings::alloc_helper_name;
use super::ext_sizes::{ScalarClass, merge_scalar_class, preferred_scalar, scalar_of_type};
use super::helpers::msl_scalar;
use crate::ast::{BinOp, Expr, UnOp};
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

fn int_expected(expected: Option<Scalar>) -> Option<Scalar> {
    expected.filter(|s| matches!(s, Scalar::I32 | Scalar::U32))
}

fn type_to_bit_shape(ty: Option<&Type>) -> (ScalarClass, Option<u8>) {
    let Some(mut ty) = ty else {
        return (ScalarClass::Unknown, None);
    };
    while let Type::Ptr { inner, .. } = ty {
        ty = inner;
    }
    let cls = scalar_of_type(ty).map_or(ScalarClass::Unknown, ScalarClass::Concrete);
    let width = match ty {
        Type::Vec(n, _) => Some(*n),
        _ => None,
    };
    (cls, width)
}

impl MslWriter<'_> {
    fn is_shadowed_bit_builtin(&self, callee: &str) -> bool {
        self.fn_by_name.contains_key(callee)
            || self.struct_names.contains(callee)
            || self.module.aliases.contains_key(callee)
    }

    fn bit_builtin_value_args<'b>(&self, callee: &str, args: &'b [Expr]) -> Option<&'b [Expr]> {
        if self.is_shadowed_bit_builtin(callee) {
            return None;
        }
        match callee {
            "countOneBits" | "reverseBits" | "countLeadingZeros" | "countTrailingZeros"
            | "firstLeadingBit" | "firstTrailingBit"
                if args.len() == 1 =>
            {
                Some(&args[..1])
            }
            "extractBits" if args.len() == 3 => Some(&args[..1]),
            "insertBits" if args.len() == 4 => Some(&args[..2]),
            _ => None,
        }
    }

    /// Resolves an operand's scalar class and optional vector width in a single traversal so
    /// deeply nested bit-builtin calls do not re-enter type inference once per query.
    fn resolve_bit_operand(&self, expr: &Expr) -> (ScalarClass, Option<u8>) {
        match expr {
            Expr::Call { callee, template_args, args } => {
                if let Some(value_args) = self.bit_builtin_value_args(callee, args) {
                    return self.resolve_bit_value_args(value_args);
                }
                if template_args.is_empty() && matches!(callee.as_str(), "vec2" | "vec3" | "vec4") {
                    let width = callee.as_bytes()[3] - b'0';
                    let (cls, _) = self.resolve_bit_value_args(args);
                    return (cls, Some(width));
                }
                type_to_bit_shape(self.resolve_msl_expr_type(expr, None).as_ref())
            }
            Expr::Lit(_) => (self.msl_expr_scalar_class(expr), None),
            Expr::Unary { op: UnOp::Neg | UnOp::BitNot, expr: inner } => {
                self.resolve_bit_operand(inner)
            }
            Expr::Binary { op, left, right } => match op {
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                | BinOp::LogAnd | BinOp::LogOr => (ScalarClass::Concrete(Scalar::Bool), None),
                BinOp::Shl | BinOp::Shr => self.resolve_bit_operand(left),
                _ => {
                    let (lc, lw) = self.resolve_bit_operand(left);
                    let (rc, rw) = self.resolve_bit_operand(right);
                    (merge_scalar_class(lc, rc), lw.or(rw))
                }
            },
            Expr::Ident(_) => {
                let cls = self.msl_expr_scalar_class(expr);
                let width = match self.resolve_expr_type(expr) {
                    Some(Type::Vec(n, _)) => Some(n),
                    _ => None,
                };
                (cls, width)
            }
            _ => type_to_bit_shape(self.resolve_msl_expr_type(expr, None).as_ref()),
        }
    }

    fn resolve_bit_value_args(&self, value_args: &[Expr]) -> (ScalarClass, Option<u8>) {
        let mut cls = ScalarClass::Unknown;
        let mut width = None;
        for arg in value_args {
            let (arg_cls, arg_width) = self.resolve_bit_operand(arg);
            cls = merge_scalar_class(cls, arg_cls);
            if width.is_none() {
                width = arg_width;
            }
        }
        (cls, width)
    }

    pub(super) fn resolve_pack_builtin_type(&self, callee: &str, args: &[Expr]) -> Option<Type> {
        if args.len() != 1 || self.is_shadowed_bit_builtin(callee) {
            return None;
        }
        match callee {
            "pack2x16float" | "pack2x16snorm" | "pack2x16unorm" | "pack4x8snorm"
            | "pack4x8unorm" => Some(Type::Scalar(Scalar::U32)),
            "unpack2x16float" | "unpack2x16snorm" | "unpack2x16unorm" => {
                Some(Type::Vec(2, Scalar::F32))
            }
            "unpack4x8snorm" | "unpack4x8unorm" => Some(Type::Vec(4, Scalar::F32)),
            _ => None,
        }
    }

    pub(super) fn resolve_bit_builtin_type(
        &self,
        callee: &str,
        args: &[Expr],
        expected: Option<Scalar>,
    ) -> Option<Type> {
        if let Some(ty) = self.resolve_pack_builtin_type(callee, args) {
            return Some(ty);
        }
        let value_args = self.bit_builtin_value_args(callee, args)?;
        let expected = int_expected(expected);
        let (cls, width) = self.resolve_bit_value_args(value_args);
        let scalar = match cls {
            ScalarClass::Concrete(s) => Some(s),
            ScalarClass::AbstractInt => Some(expected.unwrap_or(Scalar::I32)),
            ScalarClass::AbstractFloat | ScalarClass::Unknown => expected,
        }?;
        Some(width.map_or(Type::Scalar(scalar), |n| Type::Vec(n, scalar)))
    }

    pub(super) fn bit_builtin_arg_expected(
        &self,
        callee: &str,
        args: &[Expr],
        idx: usize,
        expected: Option<Scalar>,
    ) -> Option<Option<Scalar>> {
        if self.is_shadowed_bit_builtin(callee) {
            return None;
        }
        let expected = int_expected(expected);
        match callee {
            "countOneBits" | "reverseBits" | "countLeadingZeros" | "countTrailingZeros"
            | "firstLeadingBit" | "firstTrailingBit" => {
                Some(preferred_scalar(self.resolve_bit_value_args(args).0, expected))
            }
            "extractBits" => Some(if idx == 0 {
                preferred_scalar(
                    self.resolve_bit_value_args(&args[..args.len().min(1)]).0,
                    expected,
                )
            } else {
                Some(Scalar::U32)
            }),
            "insertBits" => Some(if idx < 2 {
                preferred_scalar(
                    self.resolve_bit_value_args(&args[..args.len().min(2)]).0,
                    expected,
                )
            } else {
                Some(Scalar::U32)
            }),
            "pack2x16float" | "pack2x16snorm" | "pack2x16unorm" | "pack4x8snorm"
            | "pack4x8unorm"
                if args.len() == 1 && idx == 0 =>
            {
                Some(Some(Scalar::F32))
            }
            "unpack2x16float" | "unpack2x16snorm" | "unpack2x16unorm" | "unpack4x8snorm"
            | "unpack4x8unorm"
                if args.len() == 1 && idx == 0 =>
            {
                Some(Some(Scalar::U32))
            }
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
        let (cls, width) = self.resolve_bit_operand(arg);
        if cls == ScalarClass::AbstractInt && width.is_none() {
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
        if self.is_shadowed_bit_builtin(callee) {
            return None;
        }
        let expected = int_expected(expected);
        Some(match callee {
            "countOneBits" if a.len() == 1 => {
                let target = preferred_scalar(self.resolve_bit_value_args(args).0, expected);
                format!("metal::popcount({})", self.msl_bit_int_arg(&args[0], &a[0], target, true))
            }
            "reverseBits" if a.len() == 1 => {
                let target = preferred_scalar(self.resolve_bit_value_args(args).0, expected);
                format!(
                    "metal::reverse_bits({})",
                    self.msl_bit_int_arg(&args[0], &a[0], target, true)
                )
            }
            "countLeadingZeros" if a.len() == 1 => {
                let target = preferred_scalar(self.resolve_bit_value_args(args).0, expected);
                format!("metal::clz({})", self.msl_bit_int_arg(&args[0], &a[0], target, true))
            }
            "countTrailingZeros" if a.len() == 1 => {
                let target = preferred_scalar(self.resolve_bit_value_args(args).0, expected);
                format!("metal::ctz({})", self.msl_bit_int_arg(&args[0], &a[0], target, true))
            }
            "firstLeadingBit" if a.len() == 1 => {
                self.need_bit_helpers.set(self.need_bit_helpers.get() | BIT_FIRST_LEADING);
                let target = preferred_scalar(self.resolve_bit_value_args(args).0, expected);
                format!(
                    "{}({})",
                    self.names.bit.first_leading,
                    self.msl_bit_int_arg(&args[0], &a[0], target, false)
                )
            }
            "firstTrailingBit" if a.len() == 1 => {
                self.need_bit_helpers.set(self.need_bit_helpers.get() | BIT_FIRST_TRAILING);
                let target = preferred_scalar(self.resolve_bit_value_args(args).0, expected);
                format!(
                    "{}({})",
                    self.names.bit.first_trailing,
                    self.msl_bit_int_arg(&args[0], &a[0], target, false)
                )
            }
            "extractBits" if a.len() == 3 => {
                self.need_bit_helpers.set(self.need_bit_helpers.get() | BIT_EXTRACT);
                let target = preferred_scalar(self.resolve_bit_value_args(&args[..1]).0, expected);
                let e = self.msl_bit_int_arg(&args[0], &a[0], target, false);
                let o = self.msl_bit_int_arg(&args[1], &a[1], Some(Scalar::U32), false);
                let c = self.msl_bit_int_arg(&args[2], &a[2], Some(Scalar::U32), false);
                format!("{}({e}, {o}, {c})", self.names.bit.extract)
            }
            "insertBits" if a.len() == 4 => {
                self.need_bit_helpers.set(self.need_bit_helpers.get() | BIT_INSERT);
                let target = preferred_scalar(self.resolve_bit_value_args(&args[..2]).0, expected);
                let e = self.msl_bit_int_arg(&args[0], &a[0], target, false);
                let n = self.msl_bit_int_arg(&args[1], &a[1], target, false);
                let o = self.msl_bit_int_arg(&args[2], &a[2], Some(Scalar::U32), false);
                let c = self.msl_bit_int_arg(&args[3], &a[3], Some(Scalar::U32), false);
                format!("{}({e}, {n}, {o}, {c})", self.names.bit.insert)
            }
            "pack2x16float" if a.len() == 1 => format!("as_type<uint>(half2({}))", a[0]),
            "unpack2x16float" if a.len() == 1 => {
                let x = self.msl_bit_int_arg(&args[0], &a[0], Some(Scalar::U32), false);
                format!("float2(as_type<half2>({x}))")
            }
            "pack2x16unorm" if a.len() == 1 => format!("metal::pack_float_to_unorm2x16({})", a[0]),
            "pack2x16snorm" if a.len() == 1 => format!("metal::pack_float_to_snorm2x16({})", a[0]),
            "pack4x8unorm" if a.len() == 1 => format!("metal::pack_float_to_unorm4x8({})", a[0]),
            "pack4x8snorm" if a.len() == 1 => format!("metal::pack_float_to_snorm4x8({})", a[0]),
            "unpack2x16unorm" | "unpack2x16snorm" | "unpack4x8unorm" | "unpack4x8snorm"
                if a.len() == 1 =>
            {
                let intrinsic = match callee {
                    "unpack2x16unorm" => "metal::unpack_unorm2x16_to_float",
                    "unpack2x16snorm" => "metal::unpack_snorm2x16_to_float",
                    "unpack4x8unorm" => "metal::unpack_unorm4x8_to_float",
                    _ => "metal::unpack_snorm4x8_to_float",
                };
                let x = self.msl_bit_int_arg(&args[0], &a[0], Some(Scalar::U32), false);
                format!("{intrinsic}({x})")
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
