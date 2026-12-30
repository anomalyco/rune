//! SPIR-V 1.3 lowering for fixed-size `binding_array<T, N>` sampled texture arrays
//! (`SPV_EXT_descriptor_indexing` when indexed by a non-literal expression).

#![forbid(unsafe_code)]

use super::fn_emit::FnCtx;
use super::{
    OP_ACCESS_CHAIN, OP_CAPABILITY, OP_DECORATE, OP_LOAD, SC_UNIFORM_CONSTANT, SpvBuilder,
    SpvType, Val, push_inst, push_inst_str,
};
use crate::WgslError;
use crate::ast::Expr;
use crate::check::{Scalar, Type};

pub(crate) const OP_EXTENSION: u16 = 10;
pub(crate) const DEC_NON_UNIFORM: u32 = 5300;
pub(crate) const CAP_SHADER_NON_UNIFORM: u32 = 5301;
pub(crate) const CAP_SAMPLED_IMAGE_ARRAY_NON_UNIFORM_INDEXING: u32 = 5307;

impl SpvBuilder<'_> {
    /// Emits `ShaderNonUniform` + `SampledImageArrayNonUniformIndexing` capabilities and
    /// `OpExtension "SPV_EXT_descriptor_indexing"` right after all other `OpCapability`
    /// instructions and before `OpExtInstImport`.
    pub(super) fn emit_binding_array_caps_and_ext(&self, out: &mut Vec<u32>) {
        if !self.need_sampled_image_non_uniform {
            return;
        }
        push_inst(out, OP_CAPABILITY, &[CAP_SHADER_NON_UNIFORM]);
        push_inst(out, OP_CAPABILITY, &[CAP_SAMPLED_IMAGE_ARRAY_NON_UNIFORM_INDEXING]);
        push_inst_str(out, OP_EXTENSION, &[], "SPV_EXT_descriptor_indexing", &[]);
    }
}

impl FnCtx<'_, '_> {
    fn binding_array_global(&self, base: &Expr) -> Option<(u32, Type, super::HandleFlags)> {
        let Expr::Ident(name) = base else { return None };
        if self.locals.contains_key(name) {
            return None;
        }
        let g = self.b.globals.get(name)?;
        if g.storage_class != SC_UNIFORM_CONSTANT {
            return None;
        }
        let Type::BindingArray { elem, .. } = &g.ty else { return None };
        Some((g.var_id, (**elem).clone(), g.flags))
    }

    pub(super) fn is_non_uniform_binding_array_index(&self, expr: &Expr) -> bool {
        let Expr::Index { base, index } = expr else { return false };
        !matches!(index.as_ref(), Expr::Lit(_)) && self.binding_array_global(base).is_some()
    }

    /// Lowers `arr[idx]` on a `binding_array<T, N>` global via `OpAccessChain` + `OpLoad` in the
    /// `UniformConstant` storage class, decorating non-literal accesses with `NonUniform`.
    pub(super) fn try_emit_binding_array_index(
        &mut self,
        base: &Expr,
        index: &Expr,
    ) -> Result<Option<Val>, WgslError> {
        let Some((var_id, elem_ty, flags)) = self.binding_array_global(base) else {
            return Ok(None);
        };
        let idx = self.emit_expr(index, Some(&Type::Scalar(Scalar::U32)))?;
        let elem_spv = self.b.handle_spv_type(&elem_ty, flags)?;
        let ptr_ty = self.b.intern_type(SpvType::Ptr(SC_UNIFORM_CONSTANT, Box::new(elem_spv.clone())))?;
        let ac = self.b.alloc_id();
        push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, var_id, idx.id]);
        let elem_ty_id = self.b.intern_type(elem_spv)?;
        let loaded = self.b.alloc_id();
        push_inst(&mut self.body, OP_LOAD, &[elem_ty_id, loaded, ac]);
        if !matches!(index, Expr::Lit(_)) {
            self.b.need_sampled_image_non_uniform = true;
            push_inst(&mut self.b.decorations, OP_DECORATE, &[ac, DEC_NON_UNIFORM]);
            push_inst(&mut self.b.decorations, OP_DECORATE, &[loaded, DEC_NON_UNIFORM]);
        }
        Ok(Some(Val { id: loaded, ty: elem_ty }))
    }

    pub(super) fn decorate_sampled_image_if_non_uniform(&mut self, img_expr: &Expr, si: u32) {
        if self.is_non_uniform_binding_array_index(img_expr) {
            push_inst(&mut self.b.decorations, OP_DECORATE, &[si, DEC_NON_UNIFORM]);
        }
    }
}
