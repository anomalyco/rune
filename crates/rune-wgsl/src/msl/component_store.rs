//! Scalar-pointer lowering for single-component vector stores in shared MSL address spaces.
//!
//! WGSL treats each vector component as an independent memory location, so distinct invocations
//! may concurrently write different lanes of the same `workgroup` or `storage` vector without a
//! data race. Metal's compiler lowers plain vector-component assignments (`v[i] = x`, `v.y = x`,
//! `v[i]++`) to full-vector load/insert/store sequences, causing concurrent lane writes to clobber
//! one another. Lowering those targets through a scalar pointer (`((space T*)&(vec))[idx]`) emits
//! an independent scalar store per component while leaving `thread`-space vectors untouched.

#![forbid(unsafe_code)]

use super::MslWriter;
use super::helpers::msl_scalar;
use crate::ast::{AccessMode, AddressSpace, Expr, UnOp};
use crate::check::{Scalar, Type};

enum VecComponent<'a> {
    Field(&'a str),
    Index(&'a Expr),
}

fn vec_component_index(field: &str, len: u8) -> Option<u8> {
    let &[b] = field.as_bytes() else { return None };
    let idx = match b {
        b'x' | b'r' => 0,
        b'y' | b'g' => 1,
        b'z' | b'b' => 2,
        b'w' | b'a' => 3,
        _ => return None,
    };
    (idx < len).then_some(idx)
}

fn unwrap_vec_type(ty: &Type) -> Option<(u8, Scalar, bool)> {
    match ty {
        Type::Vec(n, s) => Some((*n, *s, false)),
        Type::Ptr { inner, .. } => match inner.as_ref() {
            Type::Vec(n, s) => Some((*n, *s, true)),
            _ => None,
        },
        _ => None,
    }
}

impl<'a> MslWriter<'a> {
    /// Emits an assignment or increment/decrement target, lowering single-component accesses on
    /// writable `storage` (`device`) and `workgroup` (`threadgroup`) vectors through a scalar
    /// pointer so Metal emits a per-component store instead of a full-vector read-modify-write.
    pub(super) fn emit_lvalue_expr(&self, lhs: &Expr) -> String {
        self.try_emit_shared_vec_component_lvalue(lhs)
            .unwrap_or_else(|| self.emit_expr(lhs))
    }

    fn try_emit_shared_vec_component_lvalue(&self, lhs: &Expr) -> Option<String> {
        let (base, component) = match lhs {
            Expr::Index { base, index } => (base.as_ref(), VecComponent::Index(index.as_ref())),
            Expr::Member { base, field } => (base.as_ref(), VecComponent::Field(field.as_str())),
            _ => return None,
        };
        let space_kw = match self.resolve_place_view(lhs) {
            (AddressSpace::Storage, AccessMode::ReadWrite) => "device",
            (AddressSpace::Workgroup, AccessMode::ReadWrite) => "threadgroup",
            _ => return None,
        };
        let base_ty = self.resolve_msl_expr_type(base, None)?;
        let (len, scalar, is_ptr) = unwrap_vec_type(&base_ty)?;
        let idx_str = match component {
            VecComponent::Field(field) => vec_component_index(field, len)?.to_string(),
            VecComponent::Index(index) => self.emit_expr(index),
        };
        let base_str = self.emit_expr(base);
        let scalar_ty = msl_scalar(scalar);
        let ptr_str = if !is_ptr {
            format!("&({base_str})")
        } else if matches!(
            base,
            Expr::Unary {
                op: UnOp::AddrOf,
                ..
            }
        ) {
            // `emit_expr` already wraps non-array `AddrOf` results as `(&...)`.
            base_str
        } else {
            format!("({base_str})")
        };
        Some(format!("(({space_kw} {scalar_ty}*){ptr_str})[{idx_str}]"))
    }
}
