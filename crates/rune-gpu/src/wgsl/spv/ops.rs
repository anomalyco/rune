//! SPIR-V 1.3 scalar widening, binary operators, conversions, `bitcast`, zero values, lvalue
//! access chains, and depth-guarded loads.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use super::{GLSL_PACK_HALF_2X16, GLSL_UNPACK_HALF_2X16};
use crate::wgsl::WgslError;
use crate::wgsl::ast::{BinOp, Expr, FnDecl, Literal, Stmt, TemplateArg, TypeExpr, UnOp};
use crate::wgsl::check::{Scalar, Type, ValidatedModule, parse_mat_alias, parse_mat_dims};
use crate::wgsl::spv::fn_emit::{FnCtx, LocalSlot};
use crate::wgsl::spv::matrix;
use crate::wgsl::spv::{
    OP_ACCESS_CHAIN, OP_BITCAST, OP_BITWISE_AND, OP_BITWISE_OR, OP_BITWISE_XOR,
    OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_CONVERT_F_TO_S, OP_CONVERT_F_TO_U,
    OP_CONVERT_S_TO_F, OP_CONVERT_U_TO_F, OP_EXT_INST, OP_F_ADD, OP_F_DIV, OP_F_MUL,
    OP_F_ORD_EQUAL, OP_F_ORD_GREATER_THAN, OP_F_ORD_GREATER_THAN_EQUAL, OP_F_ORD_LESS_THAN,
    OP_F_ORD_LESS_THAN_EQUAL, OP_F_REM, OP_F_SUB, OP_F_UNORD_NOT_EQUAL, OP_I_ADD, OP_I_EQUAL,
    OP_I_MUL, OP_I_NOT_EQUAL, OP_I_SUB, OP_LOAD, OP_LOGICAL_AND, OP_LOGICAL_OR, OP_S_DIV,
    OP_S_GREATER_THAN, OP_S_GREATER_THAN_EQUAL, OP_S_LESS_THAN, OP_S_LESS_THAN_EQUAL, OP_S_REM,
    OP_SELECT, OP_SHIFT_LEFT_LOGICAL, OP_SHIFT_RIGHT_ARITHMETIC, OP_SHIFT_RIGHT_LOGICAL, OP_U_DIV,
    OP_U_GREATER_THAN, OP_U_GREATER_THAN_EQUAL, OP_U_LESS_THAN, OP_U_LESS_THAN_EQUAL, OP_U_MOD,
    OP_VECTOR_SHUFFLE, SC_FUNCTION, SC_PUSH_CONSTANT, SC_STORAGE_BUFFER, SC_UNIFORM,
    SC_UNIFORM_CONSTANT, SpvType, StructLayoutMode, Val, push_inst, resolve_ast_type,
};

pub(super) const OP_LOGICAL_EQUAL: u16 = 164;
pub(super) const OP_LOGICAL_NOT_EQUAL: u16 = 165;
const MAX_LOAD_DEPTH: usize = 64;

/// Widens `Scalar::F16` to `Scalar::F32` for SPIR-V 1.3 emission without `Float16`.
#[inline]
pub(in crate::wgsl::spv) const fn spv_scalar(s: Scalar) -> Scalar {
    if matches!(s, Scalar::F16) { Scalar::F32 } else { s }
}

/// Normalizes widened `f16` scalar, vector, and matrix value types to `f32`.
pub(in crate::wgsl::spv) fn normalize_spv_val_ty(ty: &Type) -> Type {
    match ty {
        Type::Scalar(s) => Type::Scalar(spv_scalar(*s)),
        Type::Vec(n, s) => Type::Vec(*n, spv_scalar(*s)),
        Type::Mat(c, r, s) => Type::Mat(*c, *r, spv_scalar(*s)),
        other => other.clone(),
    }
}

pub(in crate::wgsl::spv) fn scalar_of(ty: &Type) -> Scalar {
    match ty {
        Type::Scalar(s) | Type::Vec(_, s) | Type::Mat(_, _, s) | Type::Atomic(s) => *s,
        _ => Scalar::F32,
    }
}

pub(in crate::wgsl::spv) fn is_float(ty: &Type) -> bool {
    matches!(scalar_of(ty), Scalar::F32 | Scalar::F16)
}

pub(super) fn common_numeric_scalar(tys: &[&Type]) -> Scalar {
    if tys.iter().any(|t| is_float(t)) {
        Scalar::F32
    } else if tys.iter().any(|t| scalar_of(t) == Scalar::U32) {
        Scalar::U32
    } else {
        tys.first().map_or(Scalar::F32, |t| spv_scalar(scalar_of(t)))
    }
}

/// Returns `ty` with its scalar element replaced by `s` for scalar, vector, and matrix types.
pub(super) fn with_scalar(ty: &Type, s: Scalar) -> Type {
    match ty {
        Type::Scalar(_) => Type::Scalar(s),
        Type::Vec(n, _) => Type::Vec(*n, s),
        Type::Mat(c, r, _) => Type::Mat(*c, *r, s),
        other => other.clone(),
    }
}

fn is_half_val_ty(ty: &Type) -> bool {
    matches!(ty, Type::Scalar(Scalar::F16) | Type::Vec(_, Scalar::F16) | Type::Mat(_, _, Scalar::F16))
}

fn type_is_half(ty: &Type) -> bool {
    is_half_val_ty(ty) || matches!(ty, Type::Array { elem, .. } if type_is_half(elem))
}

fn type_expr_is_half(module: &ValidatedModule, expr: &TypeExpr) -> bool {
    resolve_logical_type(module, expr).is_ok_and(|t| type_is_half(&t))
}

/// Resolves a WGSL `TypeExpr` while retaining `Scalar::F16` on half scalars/vectors/matrices/arrays.
pub(super) fn resolve_logical_type(module: &ValidatedModule, expr: &TypeExpr) -> Result<Type, WgslError> {
    resolve_logical_type_at(module, expr, 0)
}

fn resolve_logical_type_at(module: &ValidatedModule, expr: &TypeExpr, depth: usize) -> Result<Type, WgslError> {
    if depth > MAX_LOAD_DEPTH {
        return Err(WgslError::msg("SPIR-V: type nesting exceeds maximum depth"));
    }
    match expr {
        TypeExpr::Named(n) => {
            if let Some(a) = module.aliases.get(n) { return Ok(a.clone()); }
            match n.as_str() {
                "f16" => Ok(Type::Scalar(Scalar::F16)),
                "vec2h" => Ok(Type::Vec(2, Scalar::F16)),
                "vec3h" => Ok(Type::Vec(3, Scalar::F16)),
                "vec4h" => Ok(Type::Vec(4, Scalar::F16)),
                other => match parse_mat_alias(other) {
                    Some((c, r, Scalar::F16)) => Ok(Type::Mat(c, r, Scalar::F16)),
                    _ => resolve_ast_type(module, expr),
                },
            }
        }
        TypeExpr::Template { name, args } if matches!(name.as_str(), "vec2" | "vec3" | "vec4") => {
            let n = name.as_bytes()[3] - b'0';
            let Some(TemplateArg::Type(t)) = args.first() else {
                return Err(WgslError::msg(format!("SPIR-V: missing scalar type argument in '{name}'")));
            };
            let Type::Scalar(s) = resolve_logical_type_at(module, t, depth + 1)? else {
                return Err(WgslError::msg(format!("SPIR-V: expected scalar type in '{name}'")));
            };
            Ok(Type::Vec(n, s))
        }
        TypeExpr::Template { name, args } if name == "array" => {
            let elem = match args.first() {
                Some(TemplateArg::Type(t)) => resolve_logical_type_at(module, t, depth + 1)?,
                _ => Type::Scalar(Scalar::F32),
            };
            Ok(Type::Array { elem: Box::new(elem), len: matrix::resolve_array_len(module, args.get(1))?, stride: 0 })
        }
        TypeExpr::Template { name, args } => if let Some((c, r)) = parse_mat_dims(name) {
            let half = match args.first() {
                Some(TemplateArg::Type(t)) => {
                    matches!(resolve_logical_type_at(module, t, depth + 1)?, Type::Scalar(Scalar::F16))
                }
                _ => false,
            };
            Ok(Type::Mat(c, r, if half { Scalar::F16 } else { Scalar::F32 }))
        } else {
            resolve_ast_type(module, expr)
        },
    }
}

fn expr_contains(expr: &Expr, target: &Expr, d: usize) -> bool {
    std::ptr::eq(expr, target) || (d < MAX_LOAD_DEPTH && match expr {
        Expr::Lit(_) | Expr::Ident(_) => false,
        Expr::Unary { expr: x, .. } | Expr::Member { base: x, .. } => expr_contains(x, target, d + 1),
        Expr::Binary { left: a, right: b, .. } | Expr::Index { base: a, index: b } => {
            expr_contains(a, target, d + 1) || expr_contains(b, target, d + 1)
        }
        Expr::Call { args, .. } => args.iter().any(|a| expr_contains(a, target, d + 1)),
    })
}

fn scan_stmts<'m>(stmts: &'m [Stmt], tgt: &Expr, m: &ValidatedModule, env: &mut HashMap<&'m str, bool>, d: usize) -> bool {
    d < MAX_LOAD_DEPTH && stmts.iter().any(|s| scan_stmt(s, tgt, m, env, d + 1))
}

fn scan_scoped<'m>(stmts: &'m [Stmt], tgt: &Expr, m: &ValidatedModule, env: &mut HashMap<&'m str, bool>, d: usize) -> bool {
    let mut inner = env.clone();
    let hit = scan_stmts(stmts, tgt, m, &mut inner, d);
    if hit { *env = inner; }
    hit
}

fn bind_half(ty: Option<&TypeExpr>, init: Option<&Expr>, env: &HashMap<&str, bool>, m: &ValidatedModule) -> bool {
    ty.map_or_else(|| init.is_some_and(|e| expr_is_half(e, env, m, 0)), |t| type_expr_is_half(m, t))
}

fn scan_stmt<'m>(stmt: &'m Stmt, tgt: &Expr, m: &ValidatedModule, env: &mut HashMap<&'m str, bool>, d: usize) -> bool {
    match stmt {
        Stmt::Block(s) => scan_scoped(s, tgt, m, env, d),
        Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
            if expr_contains(init, tgt, 0) { return true; }
            let half = bind_half(ty.as_ref(), Some(init), env, m);
            env.insert(name.as_str(), half);
            false
        }
        Stmt::Var { name, ty, init, .. } => {
            if init.as_ref().is_some_and(|e| expr_contains(e, tgt, 0)) { return true; }
            let half = bind_half(ty.as_ref(), init.as_ref(), env, m);
            env.insert(name.as_str(), half);
            false
        }
        Stmt::Assign { lhs, rhs, .. } => expr_contains(lhs, tgt, 0) || expr_contains(rhs, tgt, 0),
        Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => expr_contains(rhs, tgt, 0),
        Stmt::IncrDecr { lhs, .. } => expr_contains(lhs, tgt, 0),
        Stmt::Return { value, .. } => value.as_ref().is_some_and(|e| expr_contains(e, tgt, 0)),
        Stmt::If { cond, then_body, else_body, .. } => expr_contains(cond, tgt, 0)
            || scan_scoped(then_body, tgt, m, env, d)
            || else_body.as_deref().is_some_and(|b| scan_scoped(b, tgt, m, env, d)),
        Stmt::For { init, cond, update, body, .. } => {
            let mut inner = env.clone();
            let hit = init.as_deref().is_some_and(|s| scan_stmt(s, tgt, m, &mut inner, d))
                || cond.as_ref().is_some_and(|e| expr_contains(e, tgt, 0))
                || scan_scoped(body, tgt, m, &mut inner, d)
                || update.as_deref().is_some_and(|s| scan_stmt(s, tgt, m, &mut inner, d));
            if hit { *env = inner; }
            hit
        }
        Stmt::While { cond, body, .. } => expr_contains(cond, tgt, 0) || scan_scoped(body, tgt, m, env, d),
        Stmt::Loop { body, continuing, .. } => {
            let mut inner = env.clone();
            let hit = scan_stmts(body, tgt, m, &mut inner, d)
                || continuing.as_deref().is_some_and(|c| scan_stmts(c, tgt, m, &mut inner, d));
            if hit { *env = inner; }
            hit
        }
        Stmt::Switch { selector, cases, .. } => expr_contains(selector, tgt, 0)
            || cases.iter().any(|c| c.selectors.iter().any(|s| expr_contains(s, tgt, 0)) || scan_scoped(&c.body, tgt, m, env, d)),
        Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => false,
    }
}

fn expr_is_half(expr: &Expr, env: &HashMap<&str, bool>, m: &ValidatedModule, d: usize) -> bool {
    if d >= MAX_LOAD_DEPTH { return false; }
    match expr {
        Expr::Lit(Literal::Float(_, Some('h'))) => true,
        Expr::Lit(_) | Expr::Unary { op: UnOp::Not, .. } => false,
        Expr::Ident(n) => env.get(n.as_str()).copied().unwrap_or_else(|| {
            if let Some(c) = m.ast.consts.iter().find(|c| c.name == *n) {
                return c.ty.as_ref().map_or_else(
                    || expr_is_half(&c.init, &HashMap::new(), m, d + 1),
                    |t| type_expr_is_half(m, t),
                );
            }
            m.overrides.get(n).map_or_else(
                || m.globals.iter().find(|g| g.name == *n).is_some_and(|g| type_is_half(&g.ty)),
                |(ty, _)| type_is_half(ty),
            )
        }),
        Expr::Unary { expr: x, .. } | Expr::Member { base: x, .. } | Expr::Index { base: x, .. } => {
            expr_is_half(x, env, m, d + 1)
        }
        Expr::Binary { op, left, right } => !matches!(
            op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::LogAnd | BinOp::LogOr
        ) && (expr_is_half(left, env, m, d + 1) || expr_is_half(right, env, m, d + 1)),
        Expr::Call { callee, template_args, args } => {
            call_is_half(callee, template_args, args, env, m, d + 1)
        }
    }
}

fn call_is_half(callee: &str, targs: &[TemplateArg], args: &[Expr], env: &HashMap<&str, bool>, m: &ValidatedModule, d: usize) -> bool {
    let tpl_or_args = || match targs.first() {
        Some(TemplateArg::Type(t)) => type_expr_is_half(m, t),
        _ => args.iter().any(|a| expr_is_half(a, env, m, d)),
    };
    match callee {
        "f16" | "vec2h" | "vec3h" | "vec4h" => true,
        "bitcast" => matches!(targs.first(), Some(TemplateArg::Type(t)) if type_expr_is_half(m, t)),
        "vec2" | "vec3" | "vec4" | "array" => tpl_or_args(),
        "select" => args.iter().take(2).any(|a| expr_is_half(a, env, m, d)),
        "abs" | "acos" | "acosh" | "asin" | "asinh" | "atan" | "atan2" | "atanh" | "ceil" | "clamp"
        | "cos" | "cosh" | "cross" | "degrees" | "determinant" | "distance" | "dot" | "exp" | "exp2"
        | "faceForward" | "floor" | "fma" | "fract" | "inverseSqrt" | "ldexp" | "length" | "log"
        | "log2" | "max" | "min" | "mix" | "normalize" | "pow" | "radians" | "reflect" | "refract"
        | "round" | "saturate" | "sign" | "sin" | "sinh" | "smoothstep" | "sqrt" | "step" | "tan"
        | "tanh" | "transpose" | "trunc" => args.iter().any(|a| expr_is_half(a, env, m, d)),
        other => match parse_mat_alias(other) {
            Some((_, _, s)) => s == Scalar::F16,
            None if parse_mat_dims(other).is_some() => tpl_or_args(),
            None => m.aliases.get(other).map_or_else(
                || m.ast.functions.iter().find(|f| f.name == other)
                    .is_some_and(|f| f.return_ty.as_ref().is_some_and(|t| type_expr_is_half(m, t))),
                type_is_half,
            ),
        },
    }
}

/// Scans `f` (the cloned `FnDecl` currently being emitted, not `m.ast.functions`) so pointer
/// identity resolves the exact lexical AST node even across shadowed bindings.
fn find_target_env<'f>(m: &ValidatedModule, f: &'f FnDecl, tgt: &Expr) -> HashMap<&'f str, bool> {
    let mut env = f.params.iter().map(|p| (p.name.as_str(), type_expr_is_half(m, &p.ty))).collect();
    if scan_stmts(&f.body, tgt, m, &mut env, 0) { env } else { HashMap::new() }
}

fn is_32_bit_numeric(s: Scalar) -> bool {
    matches!(s, Scalar::I32 | Scalar::U32 | Scalar::F32)
}

fn bitcast_32_shape(ty: &Type) -> Option<(u8, Scalar)> {
    match ty {
        Type::Scalar(s) if is_32_bit_numeric(*s) => Some((1, *s)),
        Type::Vec(n, s) if is_32_bit_numeric(*s) => Some((*n, *s)),
        _ => None,
    }
}

impl<'a, 'b> FnCtx<'a, 'b> {
    pub(super) fn is_logical_half_expr(&self, expr: &Expr, val_ty: &Type) -> bool {
        if is_half_val_ty(val_ty) { return true; }
        if !matches!(val_ty, Type::Scalar(Scalar::F32) | Type::Vec(_, Scalar::F32) | Type::Mat(_, _, Scalar::F32)) {
            return false;
        }
        match expr {
            Expr::Lit(Literal::Float(_, Some('h'))) => true,
            Expr::Lit(_) => false,
            _ => {
                let env = if self.const_visiting.is_empty() { find_target_env(self.b.module, self.cur_fn, expr) } else { HashMap::new() };
                expr_is_half(expr, &env, self.b.module, 0)
            }
        }
    }

    pub(super) fn any_logical_half(&self, pairs: &[(&Expr, &Type)]) -> bool {
        pairs.iter().any(|(e, t)| self.is_logical_half_expr(e, t))
    }

    pub(super) fn emit_ext(&mut self, res_tid: u32, inst: u32, args: &[u32]) -> u32 {
        let id = self.b.alloc_id();
        let mut w = Vec::with_capacity(4 + args.len());
        w.extend_from_slice(&[res_tid, id, self.b.glsl_ext_id, inst]);
        w.extend_from_slice(args);
        push_inst(&mut self.body, OP_EXT_INST, &w);
        id
    }

    pub(super) fn emit_composite(&mut self, tid: u32, elems: &[u32]) -> u32 {
        let id = self.b.alloc_id();
        let mut w = Vec::with_capacity(2 + elems.len());
        w.push(tid);
        w.push(id);
        w.extend_from_slice(elems);
        push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
        id
    }

    fn emit_bitcast_if_needed(&mut self, id: u32, from: Scalar, to: Scalar, dst_spv: SpvType) -> Result<u32, WgslError> {
        if from == to { return Ok(id); }
        let tid = self.b.intern_type(dst_spv)?;
        let out = self.b.alloc_id();
        push_inst(&mut self.body, OP_BITCAST, &[tid, out, id]);
        Ok(out)
    }

    pub(super) fn emit_bitcast(
        &mut self,
        template_args: &[TemplateArg],
        arg: &Expr,
    ) -> Result<Val, WgslError> {
        let Some(TemplateArg::Type(target_expr)) = template_args.first() else {
            return Err(WgslError::msg("SPIR-V: bitcast requires a target type argument"));
        };
        let target = resolve_logical_type(self.b.module, target_expr)?;
        let v = self.emit_expr(arg, None)?;
        let src_ty = if self.is_logical_half_expr(arg, &v.ty) {
            with_scalar(&v.ty, Scalar::F16)
        } else {
            v.ty.clone()
        };
        match (&src_ty, &target) {
            (Type::Scalar(Scalar::F16), Type::Scalar(Scalar::F16)) => {
                return Ok(Val { id: v.id, ty: Type::Scalar(Scalar::F16) });
            }
            (Type::Vec(a, Scalar::F16), Type::Vec(b, Scalar::F16)) if a == b => {
                return Ok(Val { id: v.id, ty: Type::Vec(*a, Scalar::F16) });
            }
            (Type::Vec(2, Scalar::F16), Type::Scalar(dst_s)) if is_32_bit_numeric(*dst_s) => {
                let u32_tid = self.b.intern_type(SpvType::U32)?;
                let packed = self.emit_ext(u32_tid, GLSL_PACK_HALF_2X16, &[v.id]);
                let dst_spv = self.b.spv_type_for(&target, false)?;
                let id = self.emit_bitcast_if_needed(packed, Scalar::U32, *dst_s, dst_spv)?;
                return Ok(Val { id, ty: target });
            }
            (Type::Scalar(src_s), Type::Vec(2, Scalar::F16)) if is_32_bit_numeric(*src_s) => {
                let bits = self.emit_bitcast_if_needed(v.id, *src_s, Scalar::U32, SpvType::U32)?;
                let v2f_tid = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
                let id = self.emit_ext(v2f_tid, GLSL_UNPACK_HALF_2X16, &[bits]);
                return Ok(Val { id, ty: Type::Vec(2, Scalar::F16) });
            }
            (Type::Vec(4, Scalar::F16), Type::Vec(2, dst_s)) if is_32_bit_numeric(*dst_s) => {
                let v2f_tid = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
                let (lo_f, hi_f) = (self.b.alloc_id(), self.b.alloc_id());
                push_inst(&mut self.body, OP_VECTOR_SHUFFLE, &[v2f_tid, lo_f, v.id, v.id, 0, 1]);
                push_inst(&mut self.body, OP_VECTOR_SHUFFLE, &[v2f_tid, hi_f, v.id, v.id, 2, 3]);
                let u32_tid = self.b.intern_type(SpvType::U32)?;
                let lo_u = self.emit_ext(u32_tid, GLSL_PACK_HALF_2X16, &[lo_f]);
                let hi_u = self.emit_ext(u32_tid, GLSL_PACK_HALF_2X16, &[hi_f]);
                let v2u_tid = self.b.intern_type(SpvType::Vec(2, Scalar::U32))?;
                let packed = self.emit_composite(v2u_tid, &[lo_u, hi_u]);
                let id = self.emit_bitcast_if_needed(packed, Scalar::U32, *dst_s, SpvType::Vec(2, *dst_s))?;
                return Ok(Val { id, ty: target });
            }
            (Type::Vec(2, src_s), Type::Vec(4, Scalar::F16)) if is_32_bit_numeric(*src_s) => {
                let bits = self.emit_bitcast_if_needed(v.id, *src_s, Scalar::U32, SpvType::Vec(2, Scalar::U32))?;
                let u32_tid = self.b.intern_type(SpvType::U32)?;
                let (lo_u, hi_u) = (self.b.alloc_id(), self.b.alloc_id());
                push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[u32_tid, lo_u, bits, 0]);
                push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[u32_tid, hi_u, bits, 1]);
                let v2f_tid = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
                let lo_f = self.emit_ext(v2f_tid, GLSL_UNPACK_HALF_2X16, &[lo_u]);
                let hi_f = self.emit_ext(v2f_tid, GLSL_UNPACK_HALF_2X16, &[hi_u]);
                let v4f_tid = self.b.intern_type(SpvType::Vec(4, Scalar::F32))?;
                let id = self.b.alloc_id();
                push_inst(&mut self.body, OP_VECTOR_SHUFFLE, &[v4f_tid, id, lo_f, hi_f, 0, 1, 2, 3]);
                return Ok(Val { id, ty: Type::Vec(4, Scalar::F16) });
            }
            _ => {}
        }
        let (Some((src_lanes, src_s)), Some((dst_lanes, dst_s))) =
            (bitcast_32_shape(&src_ty), bitcast_32_shape(&target))
        else {
            return Err(WgslError::msg(format!(
                "SPIR-V: unsupported bitcast from {src_ty:?} to {target:?}"
            )));
        };
        let (src_bits, dst_bits) = (u32::from(src_lanes) * 32, u32::from(dst_lanes) * 32);
        if src_bits != dst_bits {
            return Err(WgslError::msg(format!(
                "SPIR-V: bitcast width mismatch ({src_bits} bits to {dst_bits} bits)"
            )));
        }
        let dst_spv = self.b.spv_type_for(&target, false)?;
        let id = self.emit_bitcast_if_needed(v.id, src_s, dst_s, dst_spv)?;
        Ok(Val { id, ty: target })
    }

    fn emit_bin_op(&mut self, op: u16, tid: u32, a: u32, b: u32) -> u32 {
        let id = self.b.alloc_id();
        push_inst(&mut self.body, op, &[tid, id, a, b]);
        id
    }

    fn splat_int(&mut self, ty: &Type, s: Scalar, id: u32) -> Result<u32, WgslError> {
        Ok(self.splat_or_coerce(Val { id, ty: Type::Scalar(s) }, ty)?.id)
    }

    fn sanitize_int_divisor(&mut self, ty: &Type, s: Scalar, l: u32, r: u32) -> Result<u32, WgslError> {
        let tid = self.b.intern_type(self.b.spv_type_for(ty, false)?)?;
        let btid = self.b.intern_type(self.b.spv_type_for(&with_scalar(ty, Scalar::Bool), false)?)?;
        let (z, one) = if s == Scalar::U32 {
            (self.b.intern_const_u32(0)?, self.b.intern_const_u32(1)?)
        } else {
            (self.b.intern_const_i32(0)?, self.b.intern_const_i32(1)?)
        };
        let (zv, ov) = (self.splat_int(ty, s, z)?, self.splat_int(ty, s, one)?);
        let mut bad = self.emit_bin_op(OP_I_EQUAL, btid, r, zv);
        if s == Scalar::I32 {
            let (min, neg1) = (self.b.intern_const_i32(i32::MIN)?, self.b.intern_const_i32(-1)?);
            let (minv, neg1v) = (self.splat_int(ty, s, min)?, self.splat_int(ty, s, neg1)?);
            let is_min = self.emit_bin_op(OP_I_EQUAL, btid, l, minv);
            let is_neg1 = self.emit_bin_op(OP_I_EQUAL, btid, r, neg1v);
            let ovf = self.emit_bin_op(OP_LOGICAL_AND, btid, is_min, is_neg1);
            bad = self.emit_bin_op(OP_LOGICAL_OR, btid, bad, ovf);
        }
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_SELECT, &[tid, id, bad, ov, r]);
        Ok(id)
    }

    pub(in crate::wgsl::spv) fn emit_binary_vals(&mut self, op: BinOp, l: Val, r: Val) -> Result<Val, WgslError> {
        if matches!(l.ty, Type::Mat(..)) || matches!(r.ty, Type::Mat(..)) {
            return self.emit_matrix_binary(op, l, r);
        }
        let (l, mut r) = if matches!(op, BinOp::Shl | BinOp::Shr) {
            let u_ty = with_scalar(&l.ty, Scalar::U32);
            let ru = self.splat_or_coerce(r, &u_ty)?;
            let c31 = self.b.intern_const_u32(31)?;
            let mask = self.splat_int(&u_ty, Scalar::U32, c31)?;
            let u_tid = self.b.intern_type(self.b.spv_type_for(&u_ty, false)?)?;
            (l, Val { id: self.emit_bin_op(OP_BITWISE_AND, u_tid, ru.id, mask), ty: u_ty })
        } else {
            self.match_vec_pair(l, r)?
        };
        let s = spv_scalar(scalar_of(&l.ty));
        if matches!(op, BinOp::Div | BinOp::Mod) && matches!(s, Scalar::U32 | Scalar::I32) {
            r.id = self.sanitize_int_divisor(&l.ty, s, l.id, r.id)?;
        }
        let is_cmp = matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
        let res_ty = if is_cmp { with_scalar(&l.ty, Scalar::Bool) } else { l.ty.clone() };
        let spv_op = match (op, s) {
            (BinOp::Add, Scalar::F32) => OP_F_ADD,
            (BinOp::Add, _) => OP_I_ADD,
            (BinOp::Sub, Scalar::F32) => OP_F_SUB,
            (BinOp::Sub, _) => OP_I_SUB,
            (BinOp::Mul, Scalar::F32) => OP_F_MUL,
            (BinOp::Mul, _) => OP_I_MUL,
            (BinOp::Div, Scalar::F32) => OP_F_DIV,
            (BinOp::Div, Scalar::U32) => OP_U_DIV,
            (BinOp::Div, _) => OP_S_DIV,
            (BinOp::Mod, Scalar::F32) => OP_F_REM,
            (BinOp::Mod, Scalar::U32) => OP_U_MOD,
            (BinOp::Mod, _) => OP_S_REM,
            (BinOp::BitAnd | BinOp::LogAnd, Scalar::Bool) => OP_LOGICAL_AND,
            (BinOp::BitOr | BinOp::LogOr, Scalar::Bool) => OP_LOGICAL_OR,
            (BinOp::BitXor, Scalar::Bool) => OP_LOGICAL_NOT_EQUAL,
            (BinOp::BitAnd, _) => OP_BITWISE_AND,
            (BinOp::BitOr, _) => OP_BITWISE_OR,
            (BinOp::BitXor, _) => OP_BITWISE_XOR,
            (BinOp::Shl, _) => OP_SHIFT_LEFT_LOGICAL,
            (BinOp::Shr, Scalar::U32) => OP_SHIFT_RIGHT_LOGICAL,
            (BinOp::Shr, _) => OP_SHIFT_RIGHT_ARITHMETIC,
            (BinOp::LogAnd, _) => OP_LOGICAL_AND,
            (BinOp::LogOr, _) => OP_LOGICAL_OR,
            (BinOp::Eq, Scalar::Bool) => OP_LOGICAL_EQUAL,
            (BinOp::Eq, Scalar::F32) => OP_F_ORD_EQUAL,
            (BinOp::Eq, _) => OP_I_EQUAL,
            (BinOp::Ne, Scalar::Bool) => OP_LOGICAL_NOT_EQUAL,
            (BinOp::Ne, Scalar::F32) => OP_F_UNORD_NOT_EQUAL,
            (BinOp::Ne, _) => OP_I_NOT_EQUAL,
            (BinOp::Lt, Scalar::F32) => OP_F_ORD_LESS_THAN,
            (BinOp::Lt, Scalar::U32) => OP_U_LESS_THAN,
            (BinOp::Lt, _) => OP_S_LESS_THAN,
            (BinOp::Le, Scalar::F32) => OP_F_ORD_LESS_THAN_EQUAL,
            (BinOp::Le, Scalar::U32) => OP_U_LESS_THAN_EQUAL,
            (BinOp::Le, _) => OP_S_LESS_THAN_EQUAL,
            (BinOp::Gt, Scalar::F32) => OP_F_ORD_GREATER_THAN,
            (BinOp::Gt, Scalar::U32) => OP_U_GREATER_THAN,
            (BinOp::Gt, _) => OP_S_GREATER_THAN,
            (BinOp::Ge, Scalar::F32) => OP_F_ORD_GREATER_THAN_EQUAL,
            (BinOp::Ge, Scalar::U32) => OP_U_GREATER_THAN_EQUAL,
            (BinOp::Ge, _) => OP_S_GREATER_THAN_EQUAL,
        };
        let res_ty_id = self.b.intern_type(self.b.spv_type_for(&res_ty, false)?)?;
        Ok(Val { id: self.emit_bin_op(spv_op, res_ty_id, l.id, r.id), ty: res_ty })
    }

    pub(in crate::wgsl::spv) fn match_vec_pair(&mut self, l: Val, r: Val) -> Result<(Val, Val), WgslError> {
        let s = if is_half_val_ty(&l.ty) || is_half_val_ty(&r.ty) {
            Scalar::F16
        } else {
            common_numeric_scalar(&[&l.ty, &r.ty])
        };
        let target = match (&l.ty, &r.ty) {
            (Type::Vec(n, _), _) | (_, Type::Vec(n, _)) => Type::Vec(*n, s),
            (Type::Scalar(_), _) | (_, Type::Scalar(_)) => Type::Scalar(s),
            _ => {
                let lty = l.ty.clone();
                return Ok((l, self.coerce(r, &lty)?));
            }
        };
        Ok((self.splat_or_coerce(l, &target)?, self.splat_or_coerce(r, &target)?))
    }

    pub(in crate::wgsl::spv) fn splat_or_coerce(&mut self, v: Val, target: &Type) -> Result<Val, WgslError> {
        if let Type::Vec(n, ts) = *target && matches!(v.ty, Type::Scalar(_)) {
            let spv_ts = spv_scalar(ts);
            let sv = self.convert_value(v, &Type::Scalar(spv_ts))?;
            let tid = self.b.intern_type(SpvType::Vec(n, spv_ts))?;
            let elems = [sv.id; 4];
            return Ok(Val { id: self.emit_composite(tid, &elems[..usize::from(n)]), ty: Type::Vec(n, ts) });
        }
        self.coerce(v, target)
    }

    pub(in crate::wgsl::spv) fn coerce(&mut self, v: Val, target: &Type) -> Result<Val, WgslError> {
        if &v.ty == target { Ok(v) } else { self.convert_value(v, target) }
    }

    pub(in crate::wgsl::spv) fn convert_value(&mut self, v: Val, target: &Type) -> Result<Val, WgslError> {
        if &v.ty == target { return Ok(v); }
        let (from_s, to_s) = (spv_scalar(scalar_of(&v.ty)), spv_scalar(scalar_of(target)));
        if from_s == to_s { return Ok(Val { id: v.id, ty: target.clone() }); }
        let op = match (from_s, to_s) {
            (Scalar::Bool, Scalar::F32 | Scalar::U32 | Scalar::I32)
            | (Scalar::F32 | Scalar::U32 | Scalar::I32, Scalar::Bool) => {
                let mut out = self.convert_bool_value(v, target, from_s, to_s)?;
                out.ty = target.clone();
                return Ok(out);
            }
            (Scalar::F32, Scalar::U32) => OP_CONVERT_F_TO_U,
            (Scalar::F32, Scalar::I32) => OP_CONVERT_F_TO_S,
            (Scalar::U32, Scalar::F32) => OP_CONVERT_U_TO_F,
            (Scalar::I32, Scalar::F32) => OP_CONVERT_S_TO_F,
            (Scalar::I32, Scalar::U32) | (Scalar::U32, Scalar::I32) => OP_BITCAST,
            _ => return Ok(v),
        };
        let norm_target = normalize_spv_val_ty(target);
        let tid = self.b.intern_type(self.b.spv_type_for(&norm_target, false)?)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, op, &[tid, id, v.id]);
        Ok(Val { id, ty: target.clone() })
    }

    pub(in crate::wgsl::spv) fn zero_value(&mut self, ty: &Type) -> Result<Val, WgslError> {
        match ty {
            Type::Scalar(Scalar::F32 | Scalar::F16) => Ok(Val { id: self.b.intern_const_f32(0.0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::U32) => Ok(Val { id: self.b.intern_const_u32(0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::I32) => Ok(Val { id: self.b.intern_const_i32(0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::Bool) => Ok(Val { id: self.b.intern_const_bool(false)?, ty: ty.clone() }),
            Type::Vec(n, s) => {
                let spv_s = spv_scalar(*s);
                let z = self.zero_value(&Type::Scalar(spv_s))?;
                let tid = self.b.intern_type(SpvType::Vec(*n, spv_s))?;
                let elems = [z.id; 4];
                Ok(Val { id: self.emit_composite(tid, &elems[..usize::from(*n)]), ty: Type::Vec(*n, *s) })
            }
            Type::Mat(c, r, s) => {
                let col = self.zero_value(&Type::Vec(*r, Scalar::F32))?;
                let tid = self.b.intern_type(SpvType::Mat(*c, *r, Scalar::F32))?;
                let elems = [col.id; 4];
                Ok(Val { id: self.emit_composite(tid, &elems[..usize::from(*c)]), ty: Type::Mat(*c, *r, *s) })
            }
            Type::Struct(_) | Type::Array { len: Some(_), .. } => self.zero_composite_null(ty),
            _ => Err(WgslError::msg(format!("SPIR-V: cannot zero-init {ty:?}"))),
        }
    }

    pub(in crate::wgsl::spv) fn load_from_ptr(
        &mut self,
        ptr_id: u32,
        ty: &Type,
        sc: u32,
    ) -> Result<Val, WgslError> {
        self.load_from_ptr_at(ptr_id, ty, sc, 0)
    }

    fn load_from_ptr_at(
        &mut self,
        ptr_id: u32,
        ty: &Type,
        sc: u32,
        depth: usize,
    ) -> Result<Val, WgslError> {
        if depth > MAX_LOAD_DEPTH {
            return Err(WgslError::msg(format!(
                "SPIR-V: struct load nesting exceeds maximum depth ({MAX_LOAD_DEPTH})"
            )));
        }
        if sc == SC_UNIFORM && let Type::Mat(c, 2, _) = *ty {
            return self.load_split_uniform_mat(ptr_id, 0, c);
        }
        let is_block = matches!(sc, SC_UNIFORM | SC_STORAGE_BUFFER | SC_PUSH_CONSTANT);
        if is_block && let Type::Array { elem, len, .. } = ty {
            let n = len.ok_or_else(|| {
                WgslError::msg("SPIR-V: cannot load runtime-sized array by value")
            })?;
            return self.load_block_array(ptr_id, elem, n, sc);
        }
        if is_block && let Type::Struct(sn) = ty {
            let sl = self
                .b
                .module
                .struct_layout_for(sn, sc == SC_UNIFORM)
                .cloned()
                .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
            let mut field_vals = Vec::with_capacity(sl.fields.len());
            let mut spv_idx = 0u32;
            for fl in &sl.fields {
                if sc == SC_UNIFORM && let Type::Mat(c, 2, _) = fl.ty {
                    field_vals.push(self.load_split_uniform_mat(ptr_id, spv_idx, c)?.id);
                    spv_idx += u32::from(c);
                } else {
                    let idx_id = self.b.intern_const_i32(spv_idx as i32)?;
                    let fspv = self.b.spv_type_for_sc(&fl.ty, sc)?;
                    let fptr_ty = self.b.intern_type(SpvType::Ptr(sc, Box::new(fspv)))?;
                    let ac = self.b.alloc_id();
                    push_inst(&mut self.body, OP_ACCESS_CHAIN, &[fptr_ty, ac, ptr_id, idx_id]);
                    field_vals.push(self.load_from_ptr_at(ac, &fl.ty, sc, depth + 1)?.id);
                    spv_idx += 1;
                }
            }
            let plain_st = self.b.intern_type(SpvType::Struct {
                name: sn.clone(),
                mode: StructLayoutMode::Plain,
            })?;
            let id = self.emit_composite(plain_st, &field_vals);
            return Ok(Val { id, ty: ty.clone() });
        }
        let spv_ty = self.b.intern_type(self.b.spv_type_for(ty, false)?)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_LOAD, &[spv_ty, id, ptr_id]);
        Ok(Val { id, ty: ty.clone() })
    }

    pub(in crate::wgsl::spv) fn emit_lvalue(
        &mut self,
        expr: &Expr,
    ) -> Result<(u32, Type), WgslError> {
        match expr {
            Expr::Ident(name) => {
                if let Some(slot) = self.locals.get(name) {
                    return match slot {
                        LocalSlot::Var { ptr_id, ty } => Ok((*ptr_id, ty.clone())),
                        _ => Err(WgslError::msg(format!("SPIR-V: cannot assign to '{name}'"))),
                    };
                }
                if let Some(g) = self.b.globals.get(name).cloned() {
                    if g.wrapped_block {
                        if g.storage_class == SC_UNIFORM && matches!(g.ty, Type::Mat(_, 2, _)) {
                            return Err(WgslError::msg(
                                "SPIR-V: split uniform matCx2 is not addressable",
                            ));
                        }
                        let zero = self.b.intern_const_u32(0)?;
                        let inner_spv = self.b.spv_type_for_sc(&g.ty, g.storage_class)?;
                        let ptr_ty =
                            self.b.intern_type(SpvType::Ptr(g.storage_class, Box::new(inner_spv)))?;
                        let ac = self.b.alloc_id();
                        push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, g.var_id, zero]);
                        return Ok((ac, g.ty));
                    }
                    return Ok((g.var_id, g.ty));
                }
                Err(WgslError::msg(format!("SPIR-V: cannot assign to '{name}'")))
            }
            Expr::Member { base, field } => {
                let (base_ptr, base_ty) = self.emit_lvalue(base)?;
                let sc = self.lvalue_storage_class(base);
                if let Type::Vec(n, s) = &base_ty
                    && field.len() == 1
                {
                    let idx = match field.as_bytes()[0] {
                        b'x' | b'r' => 0u32,
                        b'y' | b'g' => 1,
                        b'z' | b'b' => 2,
                        b'w' | b'a' => 3,
                        _ => {
                            return Err(WgslError::msg(format!(
                                "SPIR-V: member lvalue '.{field}' on {base_ty:?}"
                            )));
                        }
                    };
                    if idx >= u32::from(*n) {
                        return Err(WgslError::msg(format!(
                            "SPIR-V: vector component '.{field}' out of range for vec{n}"
                        )));
                    }
                    let idx_id = self.b.intern_const_u32(idx)?;
                    let elem_spv = self.b.spv_type_for_sc(&Type::Scalar(*s), sc)?;
                    let ptr_ty = self.b.intern_type(SpvType::Ptr(sc, Box::new(elem_spv)))?;
                    let ac = self.b.alloc_id();
                    push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, base_ptr, idx_id]);
                    return Ok((ac, Type::Scalar(*s)));
                }
                if let Type::Struct(sn) = &base_ty {
                    let sl = self
                        .b
                        .module
                        .struct_layout_for(sn, sc == SC_UNIFORM)
                        .cloned()
                        .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
                    let (idx, fl) = sl
                        .fields
                        .iter()
                        .enumerate()
                        .find(|(_, f)| f.name == *field)
                        .ok_or_else(|| WgslError::msg(format!("unknown field '{sn}.{field}'")))?;
                    if sc == SC_UNIFORM && matches!(fl.ty, Type::Mat(_, 2, _)) {
                        return Err(WgslError::msg(
                            "SPIR-V: split uniform matCx2 is not addressable",
                        ));
                    }
                    let spv_idx = matrix::spv_struct_member_index(&sl, idx, sc == SC_UNIFORM);
                    let idx_id = self.b.intern_const_i32(spv_idx as i32)?;
                    let fspv = self.b.spv_type_for_sc(&fl.ty, sc)?;
                    let ptr_ty = self.b.intern_type(SpvType::Ptr(sc, Box::new(fspv)))?;
                    let ac = self.b.alloc_id();
                    push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, base_ptr, idx_id]);
                    return Ok((ac, fl.ty.clone()));
                }
                Err(WgslError::msg(format!("SPIR-V: member lvalue on {base_ty:?}")))
            }
            Expr::Index { base, index } => {
                let (base_ptr, base_ty) = self.emit_lvalue(base)?;
                let sc = self.lvalue_storage_class(base);
                if sc == SC_UNIFORM && matches!(base_ty, Type::Mat(_, 2, _)) {
                    return Err(WgslError::msg(
                        "SPIR-V: split uniform matCx2 column uses value indexing",
                    ));
                }
                let idx = self.emit_expr(index, Some(&Type::Scalar(Scalar::U32)))?;
                let elem_ty = match &base_ty {
                    Type::Array { elem, .. } => (**elem).clone(),
                    Type::Vec(_, s) => Type::Scalar(*s),
                    Type::Mat(_, r, s) => Type::Vec(*r, *s),
                    other => return Err(WgslError::msg(format!("SPIR-V: cannot index {other:?}"))),
                };
                let espv = if sc == SC_UNIFORM && let Type::Mat(c, 2, _) = elem_ty {
                    SpvType::UniformMatCols(c)
                } else {
                    self.b.spv_type_for_sc(&elem_ty, sc)?
                };
                let ptr_ty = self.b.intern_type(SpvType::Ptr(sc, Box::new(espv)))?;
                let ac = self.b.alloc_id();
                push_inst(&mut self.body, OP_ACCESS_CHAIN, &[ptr_ty, ac, base_ptr, idx.id]);
                Ok((ac, elem_ty))
            }
            _ => Err(WgslError::msg("SPIR-V: invalid assignment target")),
        }
    }

    pub(in crate::wgsl::spv) fn lvalue_storage_class(&self, expr: &Expr) -> u32 {
        match expr {
            Expr::Ident(n) => match self.locals.get(n) {
                Some(LocalSlot::HandlePtr { .. }) => SC_UNIFORM_CONSTANT,
                Some(_) => SC_FUNCTION,
                None => self.b.globals.get(n).map_or(SC_FUNCTION, |g| g.storage_class),
            },
            Expr::Member { base, .. } | Expr::Index { base, .. } => self.lvalue_storage_class(base),
            _ => SC_FUNCTION,
        }
    }
}
