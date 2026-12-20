//! Native IEEE-754 binary16 (`f16`) SPIR-V 1.3 helpers: constant encoding, capability tracking,
//! scalar normalization, and storage-class checks when [`super::SpvOptions::shader_f16`] is set.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use super::{
    OP_CAPABILITY, OP_CONSTANT, SC_INPUT, SC_OUTPUT, SC_PUSH_CONSTANT, SC_STORAGE_BUFFER,
    SC_UNIFORM, SpvBuilder, SpvType, calls, push_inst, resolve_ast_type,
};
use crate::WgslError;
use crate::ast::{AttrArg, Attribute, Expr, Literal, Stmt, TemplateArg, TypeExpr};
use crate::check::{ConstValue, Scalar, Type, ValidatedModule, parse_mat_alias};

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

pub(crate) use crate::check::eval::f64_to_f16_bits;
pub(super) use crate::check::eval::round_to_f16;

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

fn is_f16_name(name: &str) -> bool {
    matches!(name, "f16" | "vec2h" | "vec3h" | "vec4h")
        || matches!(parse_mat_alias(name), Some((_, _, Scalar::F16)))
}

fn type_has_f16(mut ty: &Type) -> bool {
    loop {
        match ty {
            Type::Scalar(Scalar::F16)
            | Type::Vec(_, Scalar::F16)
            | Type::Mat(_, _, Scalar::F16)
            | Type::Atomic(Scalar::F16)
            | Type::Texture2d(Scalar::F16)
            | Type::Texture3d(Scalar::F16)
            | Type::Texture2dArray(Scalar::F16)
            | Type::TextureCube(Scalar::F16) => return true,
            Type::Array { elem, .. } | Type::Ptr { inner: elem, .. } => ty = elem,
            _ => return false,
        }
    }
}

/// Returns `true` when `module` enables `f16` or references any `f16` type, constructor, or
/// `h`-suffixed float literal (validation currently permits `f16` without `enable f16;`).
pub(super) fn module_has_f16(module: &ValidatedModule) -> bool {
    if module.enables_f16()
        || module.aliases.values().any(type_has_f16)
        || module.structs.values().any(|s| s.fields.iter().any(|f| type_has_f16(&f.ty)))
        || module.uniform_structs.values().any(|s| s.fields.iter().any(|f| type_has_f16(&f.ty)))
        || module.overrides.values().any(|(t, _)| type_has_f16(t))
        || module.globals.iter().any(|g| type_has_f16(&g.ty))
    {
        return true;
    }
    enum AstNode<'a> {
        Stmt(&'a Stmt),
        Expr(&'a Expr),
        Type(&'a TypeExpr),
        Tpl(&'a TemplateArg),
    }
    fn push_attrs<'a>(stack: &mut Vec<AstNode<'a>>, attrs: &'a [Attribute]) {
        for attr in attrs {
            for arg in &attr.args {
                if let AttrArg::Expr(e) = arg {
                    stack.push(AstNode::Expr(e));
                }
            }
        }
    }
    let mut stack = Vec::new();
    for a in &module.ast.aliases {
        stack.push(AstNode::Type(&a.ty));
    }
    for s in &module.ast.structs {
        for f in &s.fields {
            push_attrs(&mut stack, &f.attrs);
            stack.push(AstNode::Type(&f.ty));
        }
    }
    for c in &module.ast.consts {
        if let Some(t) = &c.ty {
            stack.push(AstNode::Type(t));
        }
        stack.push(AstNode::Expr(&c.init));
    }
    for o in &module.ast.overrides {
        push_attrs(&mut stack, &o.attrs);
        if let Some(t) = &o.ty {
            stack.push(AstNode::Type(t));
        }
        if let Some(e) = &o.init {
            stack.push(AstNode::Expr(e));
        }
    }
    for g in &module.ast.globals {
        push_attrs(&mut stack, &g.attrs);
        if let Some(t) = &g.ty {
            stack.push(AstNode::Type(t));
        }
        if let Some(e) = &g.init {
            stack.push(AstNode::Expr(e));
        }
    }
    for f in &module.ast.functions {
        push_attrs(&mut stack, &f.attrs);
        for p in &f.params {
            push_attrs(&mut stack, &p.attrs);
            stack.push(AstNode::Type(&p.ty));
        }
        push_attrs(&mut stack, &f.return_attrs);
        if let Some(rt) = &f.return_ty {
            stack.push(AstNode::Type(rt));
        }
        stack.extend(f.body.iter().map(AstNode::Stmt));
    }
    while let Some(node) = stack.pop() {
        match node {
            AstNode::Type(TypeExpr::Named(n)) => {
                if is_f16_name(n) {
                    return true;
                }
            }
            AstNode::Type(TypeExpr::Template { name, args }) => {
                if is_f16_name(name) {
                    return true;
                }
                stack.extend(args.iter().map(AstNode::Tpl));
            }
            AstNode::Tpl(TemplateArg::Type(t)) => stack.push(AstNode::Type(t)),
            AstNode::Tpl(TemplateArg::Expr(e)) => stack.push(AstNode::Expr(e)),
            AstNode::Expr(Expr::Lit(Literal::Float(_, Some('h')))) => return true,
            AstNode::Expr(Expr::Lit(_) | Expr::Ident(_)) => {}
            AstNode::Expr(Expr::Unary { expr, .. } | Expr::Member { base: expr, .. }) => {
                stack.push(AstNode::Expr(expr));
            }
            AstNode::Expr(
                Expr::Binary { left, right, .. } | Expr::Index { base: left, index: right },
            ) => {
                stack.push(AstNode::Expr(left));
                stack.push(AstNode::Expr(right));
            }
            AstNode::Expr(Expr::Call { callee, template_args, args }) => {
                if is_f16_name(callee) {
                    return true;
                }
                stack.extend(template_args.iter().map(AstNode::Tpl));
                stack.extend(args.iter().map(AstNode::Expr));
            }
            AstNode::Stmt(stmt) => match stmt {
                Stmt::Block(b) => stack.extend(b.iter().map(AstNode::Stmt)),
                Stmt::Let { ty, init, .. } | Stmt::Const { ty, init, .. } => {
                    if let Some(t) = ty {
                        stack.push(AstNode::Type(t));
                    }
                    stack.push(AstNode::Expr(init));
                }
                Stmt::Var { ty, init, .. } => {
                    if let Some(t) = ty {
                        stack.push(AstNode::Type(t));
                    }
                    if let Some(e) = init {
                        stack.push(AstNode::Expr(e));
                    }
                }
                Stmt::Assign { lhs, rhs, .. } => {
                    stack.push(AstNode::Expr(lhs));
                    stack.push(AstNode::Expr(rhs));
                }
                Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => {
                    stack.push(AstNode::Expr(rhs));
                }
                Stmt::IncrDecr { lhs, .. } => stack.push(AstNode::Expr(lhs)),
                Stmt::Return { value, .. } => {
                    if let Some(e) = value {
                        stack.push(AstNode::Expr(e));
                    }
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    stack.push(AstNode::Expr(cond));
                    stack.extend(then_body.iter().map(AstNode::Stmt));
                    if let Some(eb) = else_body {
                        stack.extend(eb.iter().map(AstNode::Stmt));
                    }
                }
                Stmt::For { init, cond, update, body, .. } => {
                    if let Some(s) = init {
                        stack.push(AstNode::Stmt(s));
                    }
                    if let Some(e) = cond {
                        stack.push(AstNode::Expr(e));
                    }
                    if let Some(s) = update {
                        stack.push(AstNode::Stmt(s));
                    }
                    stack.extend(body.iter().map(AstNode::Stmt));
                }
                Stmt::While { cond, body, .. } => {
                    stack.push(AstNode::Expr(cond));
                    stack.extend(body.iter().map(AstNode::Stmt));
                }
                Stmt::Loop { body, continuing, .. } => {
                    stack.extend(body.iter().map(AstNode::Stmt));
                    if let Some(c) = continuing {
                        stack.extend(c.iter().map(AstNode::Stmt));
                    }
                }
                Stmt::Switch { selector, cases, .. } => {
                    stack.push(AstNode::Expr(selector));
                    for c in cases {
                        stack.extend(c.selectors.iter().map(AstNode::Expr));
                        stack.extend(c.body.iter().map(AstNode::Stmt));
                    }
                }
                Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
            },
        }
    }
    false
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
    #[inline]
    pub(crate) fn is_const_or_override_f16(&self, name: &str) -> bool {
        self.has_f16 && calls::is_module_const_or_override_half(self.module, name)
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
        if !self.has_f16 {
            return false;
        }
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
