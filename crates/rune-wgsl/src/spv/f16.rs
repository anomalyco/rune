//! Native IEEE-754 binary16 (`f16`) SPIR-V 1.3 helpers: constant encoding, capability tracking,
//! scalar normalization, and storage-class checks when [`super::SpvOptions::shader_f16`] is set.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use super::{
    OP_CAPABILITY, OP_CONSTANT, SC_INPUT, SC_OUTPUT, SC_PUSH_CONSTANT, SC_STORAGE_BUFFER,
    SC_UNIFORM, SpvBuilder, SpvType, calls, push_inst, resolve_ast_type,
};
use crate::WgslError;
use crate::ast::TypeExpr;
use crate::check::{ConstValue, Scalar, Type};

/// SPIR-V `OpFConvert` opcode (converts between floating-point widths).
pub(crate) const OP_F_CONVERT: u16 = 115;

// SPIR-V 1.3 capabilities for native 16-bit floating point (core in Vulkan 1.1/1.2).
pub(crate) const CAP_FLOAT16: u32 = 9;
pub(crate) const CAP_STORAGE_BUFFER_16BIT_ACCESS: u32 = 4433;
pub(crate) const CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS: u32 = 4434;
pub(crate) const CAP_STORAGE_PUSH_CONSTANT_16: u32 = 4435;
pub(crate) const CAP_STORAGE_INPUT_OUTPUT_16: u32 = 4436;

/// Tracks which 16-bit SPIR-V capabilities a module actually uses.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct F16Caps {
    pub(crate) float16: bool,
    pub(crate) storage_buffer: bool,
    pub(crate) uniform_and_storage_buffer: bool,
    pub(crate) push_constant: bool,
    pub(crate) input_output: bool,
}

/// Converts `v` directly to IEEE-754 binary16 bits (round-to-nearest, ties-to-even), avoiding
/// double rounding through `f32` and preserving the sign bit of `-0.0` (`0x8000`).
pub(crate) fn f64_to_f16_bits(v: f64) -> u16 {
    let b = v.to_bits();
    let sign = ((b >> 48) as u16) & 0x8000;
    let exp = ((b >> 52) & 0x7ff) as i32;
    let mant = b & 0x000f_ffff_ffff_ffff;
    if exp == 0x7ff {
        return sign | if mant == 0 { 0x7c00 } else { 0x7e00 };
    }
    let rne = |sig: u64, sh: u32| -> u32 {
        let q = (sig >> sh) as u32;
        let r = sig & ((1u64 << sh) - 1);
        let half = 1u64 << (sh - 1);
        q + u32::from(r > half || (r == half && (q & 1) != 0))
    };
    let e = exp - 1008; // rebias binary64 (1023) to binary16 (15)
    let (h_exp, h_mant) = if e >= 31 {
        (31u32, 0u32)
    } else if e > 0 {
        let m = rne(mant, 42);
        (e as u32 + (m >> 10), m & 0x3ff)
    } else if e >= -10 {
        let m = rne(mant | (1u64 << 52), (43 - e) as u32);
        (m >> 10, m & 0x3ff)
    } else {
        (0u32, 0u32)
    };
    if h_exp >= 31 {
        sign | 0x7c00
    } else {
        sign | ((h_exp as u16) << 10) | (h_mant as u16)
    }
}

/// Losslessly widens an IEEE-754 binary16 bit pattern to `f32`.
pub(super) fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let h_exp = u32::from((bits >> 10) & 0x1f);
    let h_mant = u32::from(bits & 0x3ff);
    f32::from_bits(if h_exp == 31 {
        sign | if h_mant == 0 { 0x7f80_0000 } else { 0x7fc0_0000 }
    } else if h_exp == 0 && h_mant == 0 {
        sign
    } else if h_exp == 0 {
        let sh = h_mant.leading_zeros() - 21;
        sign | ((113 - sh) << 23) | (((h_mant << sh) & 0x3ff) << 13)
    } else {
        sign | ((h_exp + 112) << 23) | (h_mant << 13)
    })
}

/// Rounds `v` directly to IEEE-754 binary16 (round-to-nearest, ties-to-even) and widens to `f32`.
#[inline]
pub(super) fn round_to_f16(v: f64) -> f32 {
    f16_bits_to_f32(f64_to_f16_bits(v))
}

fn const_value_to_f64(cv: ConstValue) -> Option<f64> {
    Some(match cv {
        ConstValue::F32(v) => f64::from(v),
        ConstValue::AbstractFloat(v) => v,
        ConstValue::AbstractInt(v) => v as f64,
        _ => return None,
    })
}

#[inline]
pub(super) fn round_cv_f16(cv: ConstValue) -> Option<f32> {
    const_value_to_f64(cv).map(round_to_f16)
}

#[inline]
pub(super) fn round_cv_f16_bits(cv: ConstValue) -> Option<u16> {
    const_value_to_f64(cv).map(f64_to_f16_bits)
}

impl<'a> SpvBuilder<'a> {
    #[inline]
    pub(crate) fn native_f16(&self) -> bool {
        self.opts.shader_f16
    }

    #[inline]
    pub(crate) fn is_f16_float_lit(&self, suffix: Option<char>, hint: Option<&Type>) -> bool {
        self.opts.shader_f16
            && (matches!(suffix, Some('h'))
                || (suffix.is_none() && matches!(hint, Some(Type::Scalar(Scalar::F16)))))
    }

    #[inline]
    pub(crate) fn is_f16_const_target(&self, name: &str, hint: Option<&Type>) -> bool {
        self.opts.shader_f16
            && (matches!(hint, Some(Type::Scalar(Scalar::F16)))
                || self.is_const_or_override_f16(name))
    }

    /// Maps `Scalar::F16` to `Scalar::F32` unless native `f16` emission is enabled.
    #[inline]
    pub(crate) fn spv_scalar(&self, s: Scalar) -> Scalar {
        if matches!(s, Scalar::F16) && !self.opts.shader_f16 { Scalar::F32 } else { s }
    }

    #[inline]
    pub(crate) fn float_scalar(&self, is_half: bool) -> Scalar {
        if is_half && self.opts.shader_f16 { Scalar::F16 } else { Scalar::F32 }
    }

    pub(crate) fn normalize_val_ty(&self, ty: &Type) -> Type {
        match ty {
            Type::Scalar(s) => Type::Scalar(self.spv_scalar(*s)),
            Type::Vec(n, s) => Type::Vec(*n, self.spv_scalar(*s)),
            Type::Mat(c, r, s) => Type::Mat(*c, *r, self.spv_scalar(*s)),
            other => other.clone(),
        }
    }

    pub(crate) fn common_numeric_scalar(&self, tys: &[&Type], is_half: bool) -> Scalar {
        if tys.iter().any(|t| calls::is_float(t)) {
            self.float_scalar(is_half)
        } else if tys.iter().any(|t| calls::scalar_of(t) == Scalar::U32) {
            Scalar::U32
        } else {
            tys.first().map_or(Scalar::F32, |t| self.spv_scalar(calls::scalar_of(t)))
        }
    }

    /// Resolves a WGSL `TypeExpr`, keeping `Scalar::F16` only when native `f16` emission is active.
    pub(crate) fn resolve_type(&self, expr: &TypeExpr) -> Result<Type, WgslError> {
        if self.opts.shader_f16 {
            calls::resolve_logical_type(self.module, expr)
        } else {
            resolve_ast_type(self.module, expr)
        }
    }

    /// Returns `true` when module-scope `const` or `override` `name` has logical type `f16`.
    pub(crate) fn is_const_or_override_f16(&self, name: &str) -> bool {
        calls::is_module_const_or_override_half(self.module, name)
    }

    /// Interns an `OpConstant` of type `OpTypeFloat 16`, zero-extended into one 32-bit SPIR-V word.
    pub(crate) fn intern_const_f16_bits(&mut self, bits: u16) -> Result<u32, WgslError> {
        if let Some(&id) = self.const_f16.get(&bits) {
            return Ok(id);
        }
        let ty = self.intern_type(SpvType::F16)?;
        let id = self.alloc_id();
        push_inst(&mut self.types_consts, OP_CONSTANT, &[ty, id, u32::from(bits)]);
        self.const_f16.insert(bits, id);
        Ok(id)
    }

    #[inline]
    pub(crate) fn intern_const_f16(&mut self, v: f64) -> Result<u32, WgslError> {
        self.intern_const_f16_bits(f64_to_f16_bits(v))
    }

    pub(crate) fn intern_const_float(&mut self, s: Scalar, v: f64) -> Result<u32, WgslError> {
        if matches!(s, Scalar::F16) && self.opts.shader_f16 {
            self.intern_const_f16(v)
        } else {
            self.intern_const_f32(v as f32)
        }
    }

    pub(super) fn record_f16_storage_class(&mut self, sc: u32) {
        match sc {
            SC_STORAGE_BUFFER => self.f16_caps.storage_buffer = true,
            SC_UNIFORM => self.f16_caps.uniform_and_storage_buffer = true,
            SC_PUSH_CONSTANT => self.f16_caps.push_constant = true,
            SC_INPUT | SC_OUTPUT => self.f16_caps.input_output = true,
            _ => {}
        }
    }

    /// Iteratively reports whether `root` contains any 16-bit floating-point element type.
    pub(super) fn spv_type_contains_f16<'t>(&'t self, root: &'t SpvType) -> bool {
        enum Node<'t> {
            Spv(&'t SpvType),
            Wgsl(&'t Type),
        }
        let mut stack = vec![Node::Spv(root)];
        let mut seen: HashSet<&'t str> = HashSet::new();
        while let Some(node) = stack.pop() {
            match node {
                Node::Spv(st) => match st {
                    SpvType::F16
                    | SpvType::Vec(_, Scalar::F16)
                    | SpvType::Mat(_, _, Scalar::F16)
                    | SpvType::UniformMatCols(_, _, Scalar::F16) => return true,
                    SpvType::Array { elem, .. }
                    | SpvType::WrapBlock { elem, .. }
                    | SpvType::Ptr(_, elem) => stack.push(Node::Spv(elem)),
                    SpvType::Struct { name, mode } => {
                        if seen.insert(name.as_str())
                            && let Some(sl) = self.module.struct_layout_for(name, mode.is_uniform())
                        {
                            for f in &sl.fields {
                                stack.push(Node::Wgsl(&f.ty));
                            }
                        }
                    }
                    _ => {}
                },
                Node::Wgsl(wt) => match wt {
                    Type::Scalar(Scalar::F16)
                    | Type::Vec(_, Scalar::F16)
                    | Type::Mat(_, _, Scalar::F16) => return true,
                    Type::Array { elem, .. } | Type::Ptr { inner: elem, .. } => {
                        stack.push(Node::Wgsl(elem));
                    }
                    Type::Struct(name) => {
                        if seen.insert(name.as_str())
                            && let Some(sl) = self.module.struct_layout(name)
                        {
                            for f in &sl.fields {
                                stack.push(Node::Wgsl(&f.ty));
                            }
                        }
                    }
                    _ => {}
                },
            }
        }
        false
    }

    pub(super) fn emit_f16_capabilities(&self, out: &mut Vec<u32>) {
        if self.f16_caps.float16 {
            push_inst(out, OP_CAPABILITY, &[CAP_FLOAT16]);
        }
        if self.f16_caps.storage_buffer {
            push_inst(out, OP_CAPABILITY, &[CAP_STORAGE_BUFFER_16BIT_ACCESS]);
        }
        if self.f16_caps.uniform_and_storage_buffer {
            push_inst(out, OP_CAPABILITY, &[CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS]);
        }
        if self.f16_caps.push_constant {
            push_inst(out, OP_CAPABILITY, &[CAP_STORAGE_PUSH_CONSTANT_16]);
        }
        if self.f16_caps.input_output {
            push_inst(out, OP_CAPABILITY, &[CAP_STORAGE_INPUT_OUTPUT_16]);
        }
    }
}
