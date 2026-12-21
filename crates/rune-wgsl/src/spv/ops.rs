//! SPIR-V 1.3 scalar widening, binary operators, conversions, `bitcast`, zero values, lvalue
//! access chains, and depth-guarded loads.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::{GLSL_PACK_HALF_2X16, GLSL_UNPACK_HALF_2X16};
use crate::WgslError;
use crate::ast::{BinOp, Expr, FnDecl, Literal, Stmt, TemplateArg, TypeExpr, UnOp};
use crate::check::{Scalar, Type, ValidatedModule, parse_mat_alias, parse_mat_dims};
use crate::spv::f16::OP_F_CONVERT;
use crate::spv::fn_emit::FnCtx;
use crate::spv::{matrix, ptr_wg};
use crate::spv::{
    HalfSymbols, OP_ACCESS_CHAIN, OP_BITCAST, OP_BITWISE_AND, OP_BITWISE_OR, OP_BITWISE_XOR,
    OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_CONVERT_F_TO_S, OP_CONVERT_F_TO_U,
    OP_CONVERT_S_TO_F, OP_CONVERT_U_TO_F, OP_EXT_INST, OP_F_ADD, OP_F_DIV, OP_F_MUL,
    OP_F_ORD_EQUAL, OP_F_ORD_GREATER_THAN, OP_F_ORD_GREATER_THAN_EQUAL, OP_F_ORD_LESS_THAN,
    OP_F_ORD_LESS_THAN_EQUAL, OP_F_REM, OP_F_SUB, OP_F_UNORD_NOT_EQUAL, OP_I_ADD, OP_I_EQUAL,
    OP_I_MUL, OP_I_NOT_EQUAL, OP_I_SUB, OP_LOAD, OP_LOGICAL_AND, OP_LOGICAL_OR, OP_S_DIV,
    OP_S_GREATER_THAN, OP_S_GREATER_THAN_EQUAL, OP_S_LESS_THAN, OP_S_LESS_THAN_EQUAL, OP_S_REM,
    OP_SELECT, OP_SHIFT_LEFT_LOGICAL, OP_SHIFT_RIGHT_ARITHMETIC, OP_SHIFT_RIGHT_LOGICAL, OP_U_DIV,
    OP_U_GREATER_THAN, OP_U_GREATER_THAN_EQUAL, OP_U_LESS_THAN, OP_U_LESS_THAN_EQUAL, OP_U_MOD,
    OP_VECTOR_SHUFFLE, SC_PUSH_CONSTANT, SC_STORAGE_BUFFER, SC_UNIFORM, SpvBuilder,
    SpvType, StructLayoutMode, Val, push_inst, resolve_ast_type,
};

pub(super) const OP_LOGICAL_EQUAL: u16 = 164;
pub(super) const OP_LOGICAL_NOT_EQUAL: u16 = 165;
const MAX_LOAD_DEPTH: usize = 64;

pub(in crate::spv) fn scalar_of(ty: &Type) -> Scalar {
    match ty {
        Type::Scalar(s) | Type::Vec(_, s) | Type::Mat(_, _, s) | Type::Atomic(s) => *s,
        _ => Scalar::F32,
    }
}

pub(in crate::spv) fn is_float(ty: &Type) -> bool {
    matches!(scalar_of(ty), Scalar::F32 | Scalar::F16)
}

pub(in crate::spv) fn is_module_const_or_override_half(m: &ValidatedModule, name: &str) -> bool {
    if let Some(c) = m.ast.consts.iter().find(|c| c.name == name) {
        return c.ty.as_ref().map_or_else(
            || expr_is_half(&c.init, &mut HalfEnv::Slice(&[]), m, &mut HalfLookup::Scan, 0),
            |t| type_expr_is_half(m, t),
        );
    }
    m.overrides.get(name).is_some_and(|(ty, _)| type_is_half(ty))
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

fn is_f32_val_ty(ty: &Type) -> bool {
    matches!(ty, Type::Scalar(Scalar::F32) | Type::Vec(_, Scalar::F32) | Type::Mat(_, _, Scalar::F32))
}

fn type_is_half(ty: &Type) -> bool {
    is_half_val_ty(ty)
        || matches!(ty, Type::Array { elem, .. } | Type::Ptr { inner: elem, .. } if type_is_half(elem))
}

fn type_expr_is_half(module: &ValidatedModule, expr: &TypeExpr) -> bool {
    if let TypeExpr::Named(n) = expr {
        if let Some(a) = module.aliases.get(n) { return type_is_half(a); }
        return matches!(n.as_str(), "f16" | "vec2h" | "vec3h" | "vec4h")
            || matches!(parse_mat_alias(n), Some((_, _, Scalar::F16)));
    }
    resolve_logical_type(module, expr).is_ok_and(|t| type_is_half(&t))
}

/// Resolves a WGSL `TypeExpr` while retaining `Scalar::F16` on half scalars/vectors/matrices/arrays.
pub(in crate::spv) fn resolve_logical_type(module: &ValidatedModule, expr: &TypeExpr) -> Result<Type, WgslError> {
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
        TypeExpr::Template { name, args } if name == "ptr" => {
            ptr_wg::resolve_ptr_type(args, |t| resolve_logical_type_at(module, t, depth + 1))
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

enum HalfLookup<'s, 'm> {
    Indexed(&'s HalfSymbols<'m>),
    // `state`: 0 = unvisited, 1 = visiting, 2 = untyped false, 3 = true, 4 = fixed false.
    Build { syms: &'s HalfSymbols<'m>, consts: &'s HashMap<&'m str, usize>, state: &'s mut [u8], saw_cycle: bool },
    Scan,
}

fn resolve_const(idx: usize, m: &ValidatedModule, lookup: &mut HalfLookup<'_, '_>, d: usize) -> bool {
    let HalfLookup::Build { state, saw_cycle, .. } = lookup else { return false; };
    match state[idx] {
        1 => { *saw_cycle = true; return false; }
        0 if d >= MAX_LOAD_DEPTH => { *saw_cycle = true; return false; }
        0 => state[idx] = 1,
        v => return v == 3,
    }
    let half = expr_is_half(&m.ast.consts[idx].init, &mut HalfEnv::Slice(&[]), m, lookup, d);
    if let HalfLookup::Build { state, .. } = lookup { state[idx] = 2 + u8::from(half); }
    half
}

impl<'a> HalfSymbols<'a> {
    /// Builds SipHash `O(1)` lookup sets for module-scope `f16` symbols, preserving first-match
    /// precedence (`consts` > `overrides` > `globals`) and resolving forward/cyclic `const`s.
    pub(crate) fn new(m: &'a ValidatedModule) -> Self {
        let (mut syms, mut consts) = (Self::default(), HashMap::new());
        let mut state = vec![0u8; m.ast.consts.len()];
        for (i, c) in m.ast.consts.iter().enumerate() {
            let n = c.name.as_str();
            if *consts.entry(n).or_insert(i) != i { state[i] = 4; continue; }
            if let Some(t) = &c.ty { state[i] = if type_expr_is_half(m, t) { 3 } else { 4 }; }
        }
        for (n, (ty, _)) in &m.overrides {
            if !consts.contains_key(n.as_str()) && type_is_half(ty) { syms.values.insert(n.as_str()); }
        }
        let mut seen = HashSet::new();
        for g in &m.globals {
            let n = g.name.as_str();
            if seen.insert(n) && !consts.contains_key(n) && !m.overrides.contains_key(n) && type_is_half(&g.ty) {
                syms.values.insert(n);
            }
        }
        seen.clear();
        for f in &m.ast.functions {
            if seen.insert(f.name.as_str()) && f.return_ty.as_ref().is_some_and(|t| type_expr_is_half(m, t)) {
                syms.funcs.insert(f.name.as_str());
            }
        }
        let mut lookup = HalfLookup::Build { syms: &syms, consts: &consts, state: &mut state, saw_cycle: false };
        for i in 0..m.ast.consts.len() { resolve_const(i, m, &mut lookup, 0); }
        let mut saw_cycle = matches!(lookup, HalfLookup::Build { saw_cycle: true, .. });
        for (i, c) in m.ast.consts.iter().enumerate() { if state[i] == 3 { syms.values.insert(c.name.as_str()); } }
        for _ in 0..MAX_LOAD_DEPTH {
            if !saw_cycle { break; }
            saw_cycle = false;
            for (i, c) in m.ast.consts.iter().enumerate() {
                if state[i] == 2 && expr_is_half(&c.init, &mut HalfEnv::Slice(&[]), m, &mut HalfLookup::Indexed(&syms), 0) {
                    (state[i], saw_cycle) = (3, true);
                    syms.values.insert(c.name.as_str());
                }
            }
        }
        syms
    }
}

enum HalfEnv<'a, 'b, 'c> {
    Slice(&'c [(&'c str, bool)]),
    Lazy { ctx: &'c FnCtx<'a, 'b>, tgt: &'c Expr, resolved: &'c mut Option<Vec<(&'a str, bool)>> },
}

impl HalfEnv<'_, '_, '_> {
    fn get(&mut self, name: &str) -> Option<bool> {
        let slice: &[(&str, bool)] = match self {
            Self::Slice(s) => s,
            Self::Lazy { ctx, tgt, resolved } => {
                if !ctx.const_visiting.is_empty() { return None; }
                resolved.get_or_insert_with(|| {
                    let mut v = Vec::new();
                    if !find_target_env(ctx.b, ctx.cur_fn, tgt, &mut v) { v.clear(); }
                    v
                }).as_slice()
            }
        };
        slice.iter().rev().find_map(|&(k, h)| (k == name).then_some(h))
    }
}

fn scan_stmts<'m>(stmts: &'m [Stmt], tgt: &Expr, b: &SpvBuilder<'_>, env: &mut Vec<(&'m str, bool)>, d: usize) -> bool {
    d < MAX_LOAD_DEPTH && stmts.iter().any(|s| scan_stmt(s, tgt, b, env, d + 1))
}

fn scan_scoped<'m>(stmts: &'m [Stmt], tgt: &Expr, b: &SpvBuilder<'_>, env: &mut Vec<(&'m str, bool)>, d: usize) -> bool {
    let mark = env.len();
    let hit = scan_stmts(stmts, tgt, b, env, d);
    if !hit { env.truncate(mark); }
    hit
}

fn bind_half(ty: Option<&TypeExpr>, init: Option<&Expr>, env: &[(&str, bool)], b: &SpvBuilder<'_>) -> bool {
    ty.map_or_else(
        || init.is_some_and(|e| expr_is_half(e, &mut HalfEnv::Slice(env), b.module, &mut HalfLookup::Indexed(&b.half_syms), 0)),
        |t| type_expr_is_half(b.module, t),
    )
}

fn scan_stmt<'m>(stmt: &'m Stmt, tgt: &Expr, b: &SpvBuilder<'_>, env: &mut Vec<(&'m str, bool)>, d: usize) -> bool {
    match stmt {
        Stmt::Block(s) => scan_scoped(s, tgt, b, env, d),
        Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
            if expr_contains(init, tgt, 0) { return true; }
            let half = bind_half(ty.as_ref(), Some(init), env, b);
            env.push((name.as_str(), half));
            false
        }
        Stmt::Var { name, ty, init, .. } => {
            if init.as_ref().is_some_and(|e| expr_contains(e, tgt, 0)) { return true; }
            let half = bind_half(ty.as_ref(), init.as_ref(), env, b);
            env.push((name.as_str(), half));
            false
        }
        Stmt::Assign { lhs, rhs, .. } => expr_contains(lhs, tgt, 0) || expr_contains(rhs, tgt, 0),
        Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => expr_contains(rhs, tgt, 0),
        Stmt::IncrDecr { lhs, .. } => expr_contains(lhs, tgt, 0),
        Stmt::Return { value, .. } => value.as_ref().is_some_and(|e| expr_contains(e, tgt, 0)),
        Stmt::If { cond, then_body, else_body, .. } => expr_contains(cond, tgt, 0)
            || scan_scoped(then_body, tgt, b, env, d)
            || else_body.as_deref().is_some_and(|eb| scan_scoped(eb, tgt, b, env, d)),
        Stmt::For { init, cond, update, body, .. } => {
            let mark = env.len();
            let hit = init.as_deref().is_some_and(|s| scan_stmt(s, tgt, b, env, d))
                || cond.as_ref().is_some_and(|e| expr_contains(e, tgt, 0))
                || scan_scoped(body, tgt, b, env, d)
                || update.as_deref().is_some_and(|s| scan_stmt(s, tgt, b, env, d));
            if !hit { env.truncate(mark); }
            hit
        }
        Stmt::While { cond, body, .. } => expr_contains(cond, tgt, 0) || scan_scoped(body, tgt, b, env, d),
        Stmt::Loop { body, continuing, .. } => {
            let mark = env.len();
            let hit = scan_stmts(body, tgt, b, env, d)
                || continuing.as_deref().is_some_and(|c| scan_stmts(c, tgt, b, env, d));
            if !hit { env.truncate(mark); }
            hit
        }
        Stmt::Switch { selector, cases, .. } => expr_contains(selector, tgt, 0)
            || cases.iter().any(|c| c.selectors.iter().any(|s| expr_contains(s, tgt, 0)) || scan_scoped(&c.body, tgt, b, env, d)),
        Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => false,
    }
}

fn ident_is_half(name: &str, m: &ValidatedModule, lookup: &mut HalfLookup<'_, '_>, d: usize) -> bool {
    match lookup {
        HalfLookup::Indexed(s) => s.values.contains(name),
        HalfLookup::Build { syms, consts, .. } => {
            let Some(&idx) = consts.get(name) else { return syms.values.contains(name); };
            resolve_const(idx, m, lookup, d + 1)
        }
        HalfLookup::Scan => {
            if let Some(c) = m.ast.consts.iter().find(|c| c.name == name) {
                return c.ty.as_ref().map_or_else(
                    || expr_is_half(&c.init, &mut HalfEnv::Slice(&[]), m, lookup, d + 1),
                    |t| type_expr_is_half(m, t),
                );
            }
            m.overrides.get(name).map_or_else(
                || m.globals.iter().find(|g| g.name == name).is_some_and(|g| type_is_half(&g.ty)),
                |(ty, _)| type_is_half(ty),
            )
        }
    }
}

fn expr_is_half(expr: &Expr, env: &mut HalfEnv<'_, '_, '_>, m: &ValidatedModule, lookup: &mut HalfLookup<'_, '_>, d: usize) -> bool {
    if d >= MAX_LOAD_DEPTH {
        if let HalfLookup::Build { saw_cycle, .. } = lookup { *saw_cycle = true; }
        return false;
    }
    match expr {
        Expr::Lit(Literal::Float(_, Some('h'))) => true,
        Expr::Lit(_) | Expr::Unary { op: UnOp::Not, .. } => false,
        Expr::Ident(n) => env.get(n.as_str()).unwrap_or_else(|| ident_is_half(n.as_str(), m, lookup, d)),
        Expr::Unary { expr: x, .. } | Expr::Member { base: x, .. } | Expr::Index { base: x, .. } => expr_is_half(x, env, m, lookup, d + 1),
        Expr::Binary { op, left, right } => !matches!(
            op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::LogAnd | BinOp::LogOr
        ) && (expr_is_half(left, env, m, lookup, d + 1) || expr_is_half(right, env, m, lookup, d + 1)),
        Expr::Call { callee, template_args, args } => call_is_half(callee, template_args, args, env, m, lookup, d + 1),
    }
}

fn tpl_or_args_is_half(targs: &[TemplateArg], args: &[Expr], env: &mut HalfEnv<'_, '_, '_>, m: &ValidatedModule, lookup: &mut HalfLookup<'_, '_>, d: usize) -> bool {
    match targs.first() {
        Some(TemplateArg::Type(t)) => type_expr_is_half(m, t),
        _ => args.iter().any(|a| expr_is_half(a, env, m, lookup, d)),
    }
}

fn call_is_half(callee: &str, targs: &[TemplateArg], args: &[Expr], env: &mut HalfEnv<'_, '_, '_>, m: &ValidatedModule, lookup: &mut HalfLookup<'_, '_>, d: usize) -> bool {
    match callee {
        "f16" | "vec2h" | "vec3h" | "vec4h" => true,
        "bitcast" => matches!(targs.first(), Some(TemplateArg::Type(t)) if type_expr_is_half(m, t)),
        "vec2" | "vec3" | "vec4" | "array" => tpl_or_args_is_half(targs, args, env, m, lookup, d),
        "select" => args.iter().take(2).any(|a| expr_is_half(a, env, m, lookup, d)),
        "abs" | "acos" | "acosh" | "asin" | "asinh" | "atan" | "atan2" | "atanh" | "ceil" | "clamp"
        | "cos" | "cosh" | "cross" | "degrees" | "determinant" | "distance" | "dot" | "exp" | "exp2"
        | "faceForward" | "floor" | "fma" | "fract" | "inverseSqrt" | "ldexp" | "length" | "log"
        | "log2" | "max" | "min" | "mix" | "normalize" | "pow" | "radians" | "reflect" | "refract"
        | "round" | "saturate" | "sign" | "sin" | "sinh" | "smoothstep" | "sqrt" | "step" | "tan"
        | "tanh" | "transpose" | "trunc" => args.iter().any(|a| expr_is_half(a, env, m, lookup, d)),
        other => match parse_mat_alias(other) {
            Some((_, _, s)) => s == Scalar::F16,
            None if parse_mat_dims(other).is_some() => tpl_or_args_is_half(targs, args, env, m, lookup, d),
            None => m.aliases.get(other).map_or_else(
                || match lookup {
                    HalfLookup::Indexed(s) | HalfLookup::Build { syms: s, .. } => s.funcs.contains(other),
                    HalfLookup::Scan => m.ast.functions.iter().find(|f| f.name == other)
                        .is_some_and(|f| f.return_ty.as_ref().is_some_and(|t| type_expr_is_half(m, t))),
                },
                type_is_half,
            ),
        },
    }
}

/// Scans `f` (the `FnDecl` currently being emitted) into `env` so pointer identity resolves the
/// exact lexical AST node even across shadowed bindings.
fn find_target_env<'f>(b: &SpvBuilder<'_>, f: &'f FnDecl, tgt: &Expr, env: &mut Vec<(&'f str, bool)>) -> bool {
    env.clear();
    env.extend(f.params.iter().map(|p| (p.name.as_str(), type_expr_is_half(b.module, &p.ty))));
    scan_stmts(&f.body, tgt, b, env, 0)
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
    fn is_logical_half_with(&self, expr: &Expr, val_ty: &Type, resolved: &mut Option<Vec<(&'a str, bool)>>) -> bool {
        if !self.has_f16 { return false; }
        if is_half_val_ty(val_ty) { return true; }
        if !is_f32_val_ty(val_ty) { return false; }
        match expr {
            Expr::Lit(Literal::Float(_, Some('h'))) => true,
            Expr::Lit(_) => false,
            _ => expr_is_half(expr, &mut HalfEnv::Lazy { ctx: self, tgt: expr, resolved }, self.b.module, &mut HalfLookup::Indexed(&self.b.half_syms), 0),
        }
    }

    pub(in crate::spv) fn is_logical_half_expr(&self, expr: &Expr, val_ty: &Type) -> bool {
        self.is_logical_half_with(expr, val_ty, &mut None)
    }

    pub(super) fn any_logical_half(&self, pairs: &[(&Expr, &Type)]) -> bool {
        if !self.has_f16 { return false; }
        if pairs.iter().any(|(_, t)| is_half_val_ty(t)) { return true; }
        let mut resolved = None;
        pairs.iter().any(|&(e, t)| self.is_logical_half_with(e, t, &mut resolved))
    }

    pub(super) fn emit_ext(&mut self, res_tid: u32, inst: u32, args: &[u32]) -> u32 {
        let id = self.b.alloc_id();
        let head = [res_tid, id, self.b.glsl_ext_id, inst];
        if args.len() <= 4 {
            let mut w = [0u32; 8];
            w[..4].copy_from_slice(&head);
            w[4..4 + args.len()].copy_from_slice(args);
            push_inst(&mut self.body, OP_EXT_INST, &w[..4 + args.len()]);
        } else {
            let mut w = Vec::with_capacity(4 + args.len());
            w.extend_from_slice(&head);
            w.extend_from_slice(args);
            push_inst(&mut self.body, OP_EXT_INST, &w);
        }
        id
    }

    pub(in crate::spv) fn emit_composite(&mut self, tid: u32, elems: &[u32]) -> u32 {
        let id = self.b.alloc_id();
        if elems.len() <= 16 {
            let mut w = [0u32; 18];
            w[0] = tid;
            w[1] = id;
            w[2..2 + elems.len()].copy_from_slice(elems);
            push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w[..2 + elems.len()]);
        } else {
            let mut w = Vec::with_capacity(2 + elems.len());
            w.push(tid);
            w.push(id);
            w.extend_from_slice(elems);
            push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &w);
        }
        id
    }

    fn emit_raw_bitcast(&mut self, id: u32, dst_spv: SpvType) -> Result<u32, WgslError> {
        let tid = self.b.intern_type(dst_spv)?;
        let out = self.b.alloc_id();
        push_inst(&mut self.body, OP_BITCAST, &[tid, out, id]);
        Ok(out)
    }

    fn emit_bitcast_if_needed(&mut self, id: u32, from: Scalar, to: Scalar, dst_spv: SpvType) -> Result<u32, WgslError> {
        if from == to { Ok(id) } else { self.emit_raw_bitcast(id, dst_spv) }
    }

    pub(super) fn emit_bitcast(&mut self, template_args: &[TemplateArg], arg: &Expr) -> Result<Val, WgslError> {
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
                let dst_spv = self.b.spv_type_for(&target, false)?;
                let id = if self.b.native_f16() {
                    self.emit_raw_bitcast(v.id, dst_spv)?
                } else {
                    let u32_tid = self.b.intern_type(SpvType::U32)?;
                    let packed = self.emit_ext(u32_tid, GLSL_PACK_HALF_2X16, &[v.id]);
                    self.emit_bitcast_if_needed(packed, Scalar::U32, *dst_s, dst_spv)?
                };
                return Ok(Val { id, ty: target });
            }
            (Type::Scalar(src_s), Type::Vec(2, Scalar::F16)) if is_32_bit_numeric(*src_s) => {
                let id = if self.b.native_f16() {
                    self.emit_raw_bitcast(v.id, SpvType::Vec(2, Scalar::F16))?
                } else {
                    let bits = self.emit_bitcast_if_needed(v.id, *src_s, Scalar::U32, SpvType::U32)?;
                    let v2f_tid = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
                    self.emit_ext(v2f_tid, GLSL_UNPACK_HALF_2X16, &[bits])
                };
                return Ok(Val { id, ty: Type::Vec(2, Scalar::F16) });
            }
            (Type::Vec(4, Scalar::F16), Type::Vec(2, dst_s)) if is_32_bit_numeric(*dst_s) => {
                let id = if self.b.native_f16() {
                    self.emit_raw_bitcast(v.id, SpvType::Vec(2, *dst_s))?
                } else {
                    let v2f_tid = self.b.intern_type(SpvType::Vec(2, Scalar::F32))?;
                    let (lo_f, hi_f) = (self.b.alloc_id(), self.b.alloc_id());
                    push_inst(&mut self.body, OP_VECTOR_SHUFFLE, &[v2f_tid, lo_f, v.id, v.id, 0, 1]);
                    push_inst(&mut self.body, OP_VECTOR_SHUFFLE, &[v2f_tid, hi_f, v.id, v.id, 2, 3]);
                    let u32_tid = self.b.intern_type(SpvType::U32)?;
                    let lo_u = self.emit_ext(u32_tid, GLSL_PACK_HALF_2X16, &[lo_f]);
                    let hi_u = self.emit_ext(u32_tid, GLSL_PACK_HALF_2X16, &[hi_f]);
                    let v2u_tid = self.b.intern_type(SpvType::Vec(2, Scalar::U32))?;
                    let packed = self.emit_composite(v2u_tid, &[lo_u, hi_u]);
                    self.emit_bitcast_if_needed(packed, Scalar::U32, *dst_s, SpvType::Vec(2, *dst_s))?
                };
                return Ok(Val { id, ty: target });
            }
            (Type::Vec(2, src_s), Type::Vec(4, Scalar::F16)) if is_32_bit_numeric(*src_s) => {
                let id = if self.b.native_f16() {
                    self.emit_raw_bitcast(v.id, SpvType::Vec(4, Scalar::F16))?
                } else {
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
                    id
                };
                return Ok(Val { id, ty: Type::Vec(4, Scalar::F16) });
            }
            _ => {}
        }
        let (Some((src_lanes, src_s)), Some((dst_lanes, dst_s))) =
            (bitcast_32_shape(&src_ty), bitcast_32_shape(&target))
        else {
            return Err(WgslError::msg(format!("SPIR-V: unsupported bitcast from {src_ty:?} to {target:?}")));
        };
        let (src_bits, dst_bits) = (u32::from(src_lanes) * 32, u32::from(dst_lanes) * 32);
        if src_bits != dst_bits {
            return Err(WgslError::msg(format!("SPIR-V: bitcast width mismatch ({src_bits} bits to {dst_bits} bits)")));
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

    pub(in crate::spv) fn emit_binary_vals(&mut self, op: BinOp, l: Val, r: Val) -> Result<Val, WgslError> {
        if matches!(l.ty, Type::Mat(..)) || matches!(r.ty, Type::Mat(..)) { return self.emit_matrix_binary(op, l, r); }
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
        let s = self.b.spv_scalar(scalar_of(&l.ty));
        if matches!(op, BinOp::Div | BinOp::Mod) && matches!(s, Scalar::U32 | Scalar::I32) {
            r.id = self.sanitize_int_divisor(&l.ty, s, l.id, r.id)?;
        }
        let is_cmp = matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
        let res_ty = if is_cmp { with_scalar(&l.ty, Scalar::Bool) } else { l.ty.clone() };
        let spv_op = match (op, s) {
            (BinOp::Add, Scalar::F32 | Scalar::F16) => OP_F_ADD,
            (BinOp::Add, _) => OP_I_ADD,
            (BinOp::Sub, Scalar::F32 | Scalar::F16) => OP_F_SUB,
            (BinOp::Sub, _) => OP_I_SUB,
            (BinOp::Mul, Scalar::F32 | Scalar::F16) => OP_F_MUL,
            (BinOp::Mul, _) => OP_I_MUL,
            (BinOp::Div, Scalar::F32 | Scalar::F16) => OP_F_DIV,
            (BinOp::Div, Scalar::U32) => OP_U_DIV,
            (BinOp::Div, _) => OP_S_DIV,
            (BinOp::Mod, Scalar::F32 | Scalar::F16) => OP_F_REM,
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
            (BinOp::Eq, Scalar::F32 | Scalar::F16) => OP_F_ORD_EQUAL,
            (BinOp::Eq, _) => OP_I_EQUAL,
            (BinOp::Ne, Scalar::Bool) => OP_LOGICAL_NOT_EQUAL,
            (BinOp::Ne, Scalar::F32 | Scalar::F16) => OP_F_UNORD_NOT_EQUAL,
            (BinOp::Ne, _) => OP_I_NOT_EQUAL,
            (BinOp::Lt, Scalar::F32 | Scalar::F16) => OP_F_ORD_LESS_THAN,
            (BinOp::Lt, Scalar::U32) => OP_U_LESS_THAN,
            (BinOp::Lt, _) => OP_S_LESS_THAN,
            (BinOp::Le, Scalar::F32 | Scalar::F16) => OP_F_ORD_LESS_THAN_EQUAL,
            (BinOp::Le, Scalar::U32) => OP_U_LESS_THAN_EQUAL,
            (BinOp::Le, _) => OP_S_LESS_THAN_EQUAL,
            (BinOp::Gt, Scalar::F32 | Scalar::F16) => OP_F_ORD_GREATER_THAN,
            (BinOp::Gt, Scalar::U32) => OP_U_GREATER_THAN,
            (BinOp::Gt, _) => OP_S_GREATER_THAN,
            (BinOp::Ge, Scalar::F32 | Scalar::F16) => OP_F_ORD_GREATER_THAN_EQUAL,
            (BinOp::Ge, Scalar::U32) => OP_U_GREATER_THAN_EQUAL,
            (BinOp::Ge, _) => OP_S_GREATER_THAN_EQUAL,
        };
        let res_ty_id = self.b.intern_type(self.b.spv_type_for(&res_ty, false)?)?;
        Ok(Val { id: self.emit_bin_op(spv_op, res_ty_id, l.id, r.id), ty: res_ty })
    }

    pub(in crate::spv) fn match_vec_pair(&mut self, l: Val, r: Val) -> Result<(Val, Val), WgslError> {
        let s = if is_half_val_ty(&l.ty) || is_half_val_ty(&r.ty) { Scalar::F16 } else { self.b.common_numeric_scalar(&[&l.ty, &r.ty], false) };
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

    pub(in crate::spv) fn splat_or_coerce(&mut self, v: Val, target: &Type) -> Result<Val, WgslError> {
        if let Type::Vec(n, ts) = *target && matches!(v.ty, Type::Scalar(_)) {
            let spv_ts = self.b.spv_scalar(ts);
            let sv = self.convert_value(v, &Type::Scalar(spv_ts))?;
            let tid = self.b.intern_type(SpvType::Vec(n, spv_ts))?;
            let elems = [sv.id; 4];
            return Ok(Val { id: self.emit_composite(tid, &elems[..usize::from(n)]), ty: Type::Vec(n, ts) });
        }
        self.coerce(v, target)
    }

    pub(in crate::spv) fn coerce(&mut self, v: Val, target: &Type) -> Result<Val, WgslError> {
        if &v.ty == target { Ok(v) } else { self.convert_value(v, target) }
    }

    /// Coerces a typed binding only for native `f16` conversions (`f16` / `vecN<f16>` / `mat<f16>`)
    /// so non-`f16` SPIR-V output stays byte-identical when `shader_f16` is enabled.
    pub(in crate::spv) fn coerce_native_f16(&mut self, v: Val, target: Option<&Type>) -> Result<Val, WgslError> {
        if let Some(t) = target && self.b.native_f16() && (is_half_val_ty(t) || is_half_val_ty(&v.ty)) { self.coerce(v, t) } else { Ok(v) }
    }

    pub(in crate::spv) fn convert_value(&mut self, v: Val, target: &Type) -> Result<Val, WgslError> {
        if &v.ty == target { return Ok(v); }
        let (from_s, to_s) = (self.b.spv_scalar(scalar_of(&v.ty)), self.b.spv_scalar(scalar_of(target)));
        if from_s == to_s { return Ok(Val { id: v.id, ty: target.clone() }); }
        let op = match (from_s, to_s) {
            (Scalar::Bool, Scalar::F32 | Scalar::F16 | Scalar::U32 | Scalar::I32)
            | (Scalar::F32 | Scalar::F16 | Scalar::U32 | Scalar::I32, Scalar::Bool) => {
                let mut out = self.convert_bool_value(v, target, from_s, to_s)?;
                out.ty = target.clone();
                return Ok(out);
            }
            (Scalar::F32, Scalar::F16) | (Scalar::F16, Scalar::F32) => OP_F_CONVERT,
            (Scalar::F32 | Scalar::F16, Scalar::U32) => OP_CONVERT_F_TO_U,
            (Scalar::F32 | Scalar::F16, Scalar::I32) => OP_CONVERT_F_TO_S,
            (Scalar::U32, Scalar::F32 | Scalar::F16) => OP_CONVERT_U_TO_F,
            (Scalar::I32, Scalar::F32 | Scalar::F16) => OP_CONVERT_S_TO_F,
            (Scalar::I32, Scalar::U32) | (Scalar::U32, Scalar::I32) => OP_BITCAST,
            _ => return Ok(v),
        };
        if op == OP_F_CONVERT && let (Type::Mat(c, r, _), Type::Mat(tc, tr, _)) = (&v.ty, target) && c == tc && r == tr {
            let (src_col, dst_col) = (self.b.intern_type(SpvType::Vec(*r, from_s))?, self.b.intern_type(SpvType::Vec(*r, to_s))?);
            let mat_tid = self.b.intern_type(SpvType::Mat(*c, *r, to_s))?;
            let mut cols = [0u32; 4];
            for i in 0..usize::from(*c) {
                let (ext, cvt) = (self.b.alloc_id(), self.b.alloc_id());
                push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[src_col, ext, v.id, i as u32]);
                push_inst(&mut self.body, OP_F_CONVERT, &[dst_col, cvt, ext]);
                cols[i] = cvt;
            }
            return Ok(Val { id: self.emit_composite(mat_tid, &cols[..usize::from(*c)]), ty: target.clone() });
        }
        let norm_target = self.b.normalize_val_ty(target);
        let tid = self.b.intern_type(self.b.spv_type_for(&norm_target, false)?)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, op, &[tid, id, v.id]);
        Ok(Val { id, ty: target.clone() })
    }

    pub(in crate::spv) fn zero_value(&mut self, ty: &Type) -> Result<Val, WgslError> {
        match ty {
            Type::Scalar(Scalar::F32) => Ok(Val { id: self.b.intern_const_f32(0.0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::F16) => Ok(Val { id: self.b.intern_const_float(Scalar::F16, 0.0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::U32) => Ok(Val { id: self.b.intern_const_u32(0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::I32) => Ok(Val { id: self.b.intern_const_i32(0)?, ty: ty.clone() }),
            Type::Scalar(Scalar::Bool) => Ok(Val { id: self.b.intern_const_bool(false)?, ty: ty.clone() }),
            Type::Vec(n, s) => {
                let spv_s = self.b.spv_scalar(*s);
                let z = self.zero_value(&Type::Scalar(spv_s))?;
                let tid = self.b.intern_type(SpvType::Vec(*n, spv_s))?;
                let elems = [z.id; 4];
                Ok(Val { id: self.emit_composite(tid, &elems[..usize::from(*n)]), ty: Type::Vec(*n, *s) })
            }
            Type::Mat(c, r, s) => {
                let spv_s = self.b.spv_scalar(*s);
                let col = self.zero_value(&Type::Vec(*r, spv_s))?;
                let tid = self.b.intern_type(SpvType::Mat(*c, *r, spv_s))?;
                let elems = [col.id; 4];
                Ok(Val { id: self.emit_composite(tid, &elems[..usize::from(*c)]), ty: Type::Mat(*c, *r, *s) })
            }
            Type::Struct(_) | Type::Array { len: Some(_), .. } => self.zero_composite_null(ty),
            _ => Err(WgslError::msg(format!("SPIR-V: cannot zero-init {ty:?}"))),
        }
    }

    pub(in crate::spv) fn load_from_ptr(&mut self, ptr_id: u32, ty: &Type, sc: u32) -> Result<Val, WgslError> {
        self.load_from_ptr_at(ptr_id, ty, sc, 0)
    }

    fn load_from_ptr_at(&mut self, ptr_id: u32, ty: &Type, sc: u32, depth: usize) -> Result<Val, WgslError> {
        if depth > MAX_LOAD_DEPTH {
            return Err(WgslError::msg(format!("SPIR-V: struct load nesting exceeds maximum depth ({MAX_LOAD_DEPTH})")));
        }
        if sc == SC_UNIFORM && let Type::Mat(c, r, s) = *ty && matrix::is_split_uniform_mat(r, s) {
            return self.load_split_uniform_mat(ptr_id, 0, c, r, s);
        }
        let is_block = matches!(sc, SC_UNIFORM | SC_STORAGE_BUFFER | SC_PUSH_CONSTANT);
        if is_block && let Type::Array { elem, len, .. } = ty {
            let n = len.ok_or_else(|| WgslError::msg("SPIR-V: cannot load runtime-sized array by value"))?;
            return self.load_block_array(ptr_id, elem, n, sc);
        }
        if is_block && let Type::Struct(sn) = ty {
            let sl = self.b.module.struct_layout_for(sn, sc == SC_UNIFORM).cloned()
                .ok_or_else(|| WgslError::msg(format!("unknown struct '{sn}'")))?;
            let mut field_vals = Vec::with_capacity(sl.fields.len());
            let mut spv_idx = 0u32;
            for fl in &sl.fields {
                if sc == SC_UNIFORM && let Type::Mat(c, r, s) = fl.ty && matrix::is_split_uniform_mat(r, s) {
                    field_vals.push(self.load_split_uniform_mat(ptr_id, spv_idx, c, r, s)?.id);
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
            let plain_st = self.b.intern_type(SpvType::Struct { name: sn.clone(), mode: StructLayoutMode::Plain })?;
            let id = self.emit_composite(plain_st, &field_vals);
            return Ok(Val { id, ty: ty.clone() });
        }
        let spv_ty = self.b.intern_type(self.b.spv_type_for(ty, false)?)?;
        let id = self.b.alloc_id();
        push_inst(&mut self.body, OP_LOAD, &[spv_ty, id, ptr_id]);
        Ok(Val { id, ty: ty.clone() })
    }
}
