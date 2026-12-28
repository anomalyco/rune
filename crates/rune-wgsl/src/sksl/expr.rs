//! Expression, lvalue, swizzle, and binary-operator lowering for the SkSL/AGSL emitter.

#![forbid(unsafe_code)]

use super::ast::*;
use super::builtins::{emit_builtin, emit_type_ctor};
use super::emit::{Emitter, FnSig, TypedExpr, coerce_to, to_float_code};
use super::prelude::uniform_read_expr;
use super::{MAX_NESTING_DEPTH, SkslError, SkslScalar, SkslType};
use crate::lexer::Span;

impl Emitter {
    pub(super) fn emit_lvalue(&mut self, e: &Expr) -> Result<(String, SkslType), SkslError> {
        match &e.kind {
            ExprKind::Ident(name) => {
                let Some(b) = self.lookup_var(name) else {
                    if self.uniform_idx.contains_key(name) {
                        return Err(SkslError::at(e.span, format!("cannot assign to uniform '{name}'")));
                    }
                    return Err(SkslError::at(e.span, format!("unknown identifier '{name}'")));
                };
                if !b.mutable {
                    return Err(SkslError::at(e.span, format!("cannot assign to const '{name}'")));
                }
                let code = if b.is_ptr { format!("(*{})", b.wgsl) } else { b.wgsl.clone() };
                Ok((code, b.ty))
            }
            ExprKind::Member { base, field } => {
                let (bc, bt) = self.emit_lvalue(base)?;
                let (sw, st) = normalize_swizzle(bt, field, e.span)?;
                if sw.len() != 1 {
                    return Err(SkslError::at(e.span, "multi-component swizzle is only assignable directly"));
                }
                Ok((format!("{bc}.{sw}"), st))
            }
            ExprKind::Index { base, index } => {
                let (bc, bt) = self.emit_lvalue(base)?;
                let iv = self.emit_expr(index)?;
                let ic = coerce_to(&iv, SkslType::INT, index.span)?;
                let elem = match bt {
                    SkslType::Vec(_, s) => SkslType::Scalar(s),
                    SkslType::Mat(_, r) => SkslType::Vec(r, SkslScalar::Float),
                    _ => return Err(SkslError::at(e.span, format!("cannot index into {bt}"))),
                };
                Ok((format!("{bc}[{ic}]"), elem))
            }
            _ => Err(SkslError::at(e.span, "expression is not assignable")),
        }
    }

    pub(super) fn emit_expr(&mut self, e: &Expr) -> Result<TypedExpr, SkslError> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(SkslError::at(e.span, format!("nesting depth exceeds limit of {MAX_NESTING_DEPTH}")));
        }
        self.depth += 1;
        let res = self.emit_expr_inner(e);
        self.depth -= 1;
        res
    }

    fn emit_expr_inner(&mut self, e: &Expr) -> Result<TypedExpr, SkslError> {
        match &e.kind {
            ExprKind::Bool(b) => {
                Ok(TypedExpr::new(if *b { "true" } else { "false" }.to_owned(), SkslType::BOOL))
            }
            ExprKind::Int(v) => Ok(TypedExpr { code: v.to_string(), ty: SkslType::INT, int_lit: true }),
            ExprKind::Float(s) => Ok(TypedExpr::new(s.clone(), SkslType::FLOAT)),
            ExprKind::Ident(name) => {
                if let Some(b) = self.lookup_var(name) {
                    let code = if b.is_ptr { format!("(*{})", b.wgsl) } else { b.wgsl.clone() };
                    return Ok(TypedExpr::new(code, b.ty));
                }
                if let Some(&idx) = self.uniform_idx.get(name) {
                    let ty = self.uniforms[idx].ty;
                    return Ok(TypedExpr::new(uniform_read_expr(idx, ty), ty));
                }
                Err(SkslError::at(e.span, format!("unknown identifier '{name}'")))
            }
            ExprKind::Unary { op, expr } => {
                if matches!(op, UnOp::PreInc | UnOp::PreDec) {
                    return Err(SkslError::at(
                        e.span,
                        "'++'/'--' is only supported as a statement or for-loop update",
                    ));
                }
                let v = self.emit_expr(expr)?;
                match op {
                    UnOp::Pos => Ok(v),
                    UnOp::Neg => {
                        if !v.ty.is_numeric_scalar_or_vec() && !matches!(v.ty, SkslType::Mat(..)) {
                            return Err(SkslError::at(e.span, format!("unary '-' invalid on {}", v.ty)));
                        }
                        let code = if v.int_lit && !v.code.starts_with('-') {
                            format!("-{}", v.code)
                        } else {
                            format!("(-({}))", v.code)
                        };
                        Ok(TypedExpr { code, ty: v.ty, int_lit: v.int_lit })
                    }
                    UnOp::Not => {
                        if v.ty.scalar() != Some(SkslScalar::Bool) {
                            return Err(SkslError::at(e.span, format!("unary '!' requires bool, got {}", v.ty)));
                        }
                        Ok(TypedExpr::new(format!("(!({}))", v.code), v.ty))
                    }
                    UnOp::BitNot => {
                        if v.ty.scalar() != Some(SkslScalar::Int) {
                            return Err(SkslError::at(e.span, format!("unary '~' requires int, got {}", v.ty)));
                        }
                        Ok(TypedExpr::new(format!("(~({}))", v.code), v.ty))
                    }
                    UnOp::PreInc | UnOp::PreDec => unreachable!(),
                }
            }
            ExprKind::Postfix { .. } => Err(SkslError::at(
                e.span,
                "'++'/'--' is only supported as a statement or for-loop update",
            )),
            ExprKind::Assign { .. } => Err(SkslError::at(
                e.span,
                "assignment is only supported as a statement or for-loop update",
            )),
            ExprKind::Binary { op, left, right } => {
                let l = self.emit_expr(left)?;
                let r = self.emit_expr(right)?;
                emit_binary(*op, &l, &r, e.span)
            }
            ExprKind::Ternary { cond, then_expr, else_expr } => {
                let c = self.emit_expr(cond)?;
                let cs = coerce_to(&c, SkslType::BOOL, cond.span)?;
                let t = self.emit_expr(then_expr)?;
                let f = self.emit_expr(else_expr)?;
                let (tc, fc, ty) = if t.ty == f.ty {
                    (t.code, f.code, t.ty)
                } else if t.int_lit && f.ty == SkslType::FLOAT {
                    (to_float_code(&t.code), f.code, SkslType::FLOAT)
                } else if f.int_lit && t.ty == SkslType::FLOAT {
                    (t.code, to_float_code(&f.code), SkslType::FLOAT)
                } else {
                    return Err(SkslError::at(
                        e.span,
                        format!("ternary branches differ: {} vs {}", t.ty, f.ty),
                    ));
                };
                if matches!(ty, SkslType::Mat(..)) {
                    if !self.allow_pending {
                        return Err(SkslError::at(e.span, "matrix ternary is not supported in this context"));
                    }
                    let tmp = self.fresh("tern");
                    self.pending.push(format!("var {tmp}: {};", ty.wgsl_name()));
                    self.pending.push(format!("if ({cs}) {{ {tmp} = {tc}; }} else {{ {tmp} = {fc}; }}"));
                    Ok(TypedExpr::new(tmp, ty))
                } else {
                    Ok(TypedExpr::new(format!("select({fc}, {tc}, {cs})"), ty))
                }
            }
            ExprKind::Member { base, field } => {
                let b = self.emit_expr(base)?;
                let (sw, ty) = normalize_swizzle(b.ty, field, e.span)?;
                Ok(TypedExpr::new(format!("({}).{sw}", b.code), ty))
            }
            ExprKind::Index { base, index } => {
                let b = self.emit_expr(base)?;
                let iv = self.emit_expr(index)?;
                let ic = coerce_to(&iv, SkslType::INT, index.span)?;
                let elem = match b.ty {
                    SkslType::Vec(_, s) => SkslType::Scalar(s),
                    SkslType::Mat(_, r) => SkslType::Vec(r, SkslScalar::Float),
                    _ => return Err(SkslError::at(e.span, format!("cannot index into {}", b.ty))),
                };
                Ok(TypedExpr::new(format!("({})[{ic}]", b.code), elem))
            }
            ExprKind::MethodCall { recv, method, args } => {
                let ExprKind::Ident(name) = &recv.kind else {
                    return Err(SkslError::at(e.span, format!("unsupported method call '.{method}()'")));
                };
                let Some(&idx) = self.child_idx.get(name) else {
                    return Err(SkslError::at(e.span, format!("'{name}' is not a 'uniform shader'")));
                };
                if method != "eval" || args.len() != 1 {
                    return Err(SkslError::at(e.span, format!("shader '{name}' only supports '.eval(float2)'")));
                }
                let a = self.emit_expr(&args[0])?;
                let ac = coerce_to(&a, SkslType::FLOAT2, args[0].span)?;
                Ok(TypedExpr::new(format!("sksl_eval_child_{idx}({ac})"), SkslType::FLOAT4))
            }
            ExprKind::Call { callee, args } => self.emit_call(callee, args, e.span),
        }
    }

    fn emit_call(&mut self, callee: &str, args: &[Expr], span: Span) -> Result<TypedExpr, SkslError> {
        if let Some(ty) = SkslType::from_name(callee) {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(self.emit_expr(a)?);
            }
            return emit_type_ctor(ty, &vals, &mut self.helpers, span);
        }
        let candidates: Vec<FnSig> = self
            .fns
            .iter()
            .filter(|f| f.name == callee && f.params.len() == args.len())
            .cloned()
            .collect();
        if !candidates.is_empty() {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(self.emit_expr(a)?);
            }
            let pick = candidates
                .iter()
                .find(|sig| sig.params.iter().zip(&vals).all(|((pt, _), v)| *pt == v.ty))
                .or_else(|| {
                    candidates.iter().find(|sig| {
                        sig.params.iter().zip(&vals).all(|((pt, q), v)| {
                            *pt == v.ty
                                || (!matches!(q, ParamQual::Out | ParamQual::InOut)
                                    && v.int_lit
                                    && *pt == SkslType::FLOAT)
                        })
                    })
                });
            let Some(sig) = pick else {
                return Err(SkslError::at(span, format!("no matching overload for '{callee}()'")));
            };
            let mut parts = Vec::with_capacity(args.len());
            for ((pt, q), (raw, v)) in sig.params.iter().zip(args.iter().zip(&vals)) {
                if matches!(q, ParamQual::Out | ParamQual::InOut) {
                    if let ExprKind::Ident(n) = &raw.kind {
                        if let Some(b) = self.lookup_var(n) {
                            if b.is_ptr {
                                parts.push(b.wgsl.clone());
                                continue;
                            }
                        }
                    }
                    let (lc, _) = self.emit_lvalue(raw)?;
                    parts.push(format!("&{lc}"));
                } else {
                    parts.push(coerce_to(v, *pt, raw.span)?);
                }
            }
            return Ok(TypedExpr::new(format!("{}({})", sig.wgsl_name, parts.join(", ")), sig.ret));
        }
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.emit_expr(a)?);
        }
        if let Some(res) = emit_builtin(callee, &vals, &mut self.helpers, span)? {
            return Ok(res);
        }
        Err(SkslError::at(span, format!("unknown function '{callee}'")))
    }
}

pub(super) fn is_multi_swizzle(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Member { field, .. } if field.len() > 1)
}

pub(super) fn inc_step(ty: SkslType, span: Span) -> Result<&'static str, SkslError> {
    match ty {
        SkslType::INT => Ok("1"),
        SkslType::FLOAT => Ok("1.0"),
        _ => Err(SkslError::at(span, format!("'++'/'--' requires scalar int or float, got {ty}"))),
    }
}

pub(super) fn normalize_swizzle(
    base: SkslType,
    field: &str,
    span: Span,
) -> Result<(String, SkslType), SkslError> {
    let SkslType::Vec(len, s) = base else {
        return Err(SkslError::at(span, format!("cannot access '.{field}' on {base}")));
    };
    let n = field.len();
    if n == 0 || n > 4 {
        return Err(SkslError::at(span, format!("invalid swizzle '.{field}'")));
    }
    let is_xyzw = field.bytes().all(|c| matches!(c, b'x' | b'y' | b'z' | b'w'));
    let is_rgba = field.bytes().all(|c| matches!(c, b'r' | b'g' | b'b' | b'a'));
    let is_stpq = field.bytes().all(|c| matches!(c, b's' | b't' | b'p' | b'q'));
    if !is_xyzw && !is_rgba && !is_stpq {
        return Err(SkslError::at(span, format!("invalid swizzle '.{field}'")));
    }
    let mut out = String::with_capacity(n);
    for c in field.bytes() {
        let (idx, mapped) = match c {
            b'x' | b'r' | b's' => (0u8, if is_stpq { 'x' } else { c as char }),
            b'y' | b'g' | b't' => (1u8, if is_stpq { 'y' } else { c as char }),
            b'z' | b'b' | b'p' => (2u8, if is_stpq { 'z' } else { c as char }),
            _ => (3u8, if is_stpq { 'w' } else { c as char }),
        };
        if idx >= len {
            return Err(SkslError::at(span, format!("swizzle '.{field}' out of range for {base}")));
        }
        out.push(mapped);
    }
    let ty = if n == 1 { SkslType::Scalar(s) } else { SkslType::Vec(n as u8, s) };
    Ok((out, ty))
}

pub(super) fn emit_binary(
    op: BinOp,
    l: &TypedExpr,
    r: &TypedExpr,
    span: Span,
) -> Result<TypedExpr, SkslError> {
    let (lc, lt) = if l.int_lit && r.ty.scalar() == Some(SkslScalar::Float) {
        (to_float_code(&l.code), SkslType::FLOAT)
    } else {
        (l.code.clone(), l.ty)
    };
    let (rc, rt) = if r.int_lit && l.ty.scalar() == Some(SkslScalar::Float) {
        (to_float_code(&r.code), SkslType::FLOAT)
    } else {
        (r.code.clone(), r.ty)
    };
    let err = || SkslError::at(span, format!("invalid operands for binary operator: {lt} and {rt}"));
    match op {
        BinOp::And | BinOp::Or | BinOp::Xor => {
            if lt != SkslType::BOOL || rt != SkslType::BOOL {
                return Err(err());
            }
            let sym = match op { BinOp::And => "&&", BinOp::Or => "||", _ => "!=" };
            Ok(TypedExpr::new(format!("(({lc}) {sym} ({rc}))"), SkslType::BOOL))
        }
        BinOp::Eq | BinOp::Ne => {
            if lt != rt || matches!(lt, SkslType::Void | SkslType::Mat(..)) {
                return Err(err());
            }
            let code = match (op, lt) {
                (BinOp::Eq, SkslType::Vec(..)) => format!("all(({lc}) == ({rc}))"),
                (BinOp::Ne, SkslType::Vec(..)) => format!("any(({lc}) != ({rc}))"),
                (BinOp::Eq, _) => format!("(({lc}) == ({rc}))"),
                _ => format!("(({lc}) != ({rc}))"),
            };
            Ok(TypedExpr::new(code, SkslType::BOOL))
        }
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            if lt != rt || !matches!(lt, SkslType::FLOAT | SkslType::INT) {
                return Err(err());
            }
            let sym = match op { BinOp::Lt => "<", BinOp::Le => "<=", BinOp::Gt => ">", _ => ">=" };
            Ok(TypedExpr::new(format!("(({lc}) {sym} ({rc}))"), SkslType::BOOL))
        }
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
            if lt != rt || lt.scalar() != Some(SkslScalar::Int) {
                return Err(err());
            }
            let sym = match op { BinOp::BitAnd => "&", BinOp::BitOr => "|", _ => "^" };
            Ok(TypedExpr::new(format!("(({lc}) {sym} ({rc}))"), lt))
        }
        BinOp::Shl | BinOp::Shr => {
            if lt.scalar() != Some(SkslScalar::Int) || rt.scalar() != Some(SkslScalar::Int) {
                return Err(err());
            }
            let sym = if op == BinOp::Shl { "<<" } else { ">>" };
            let rhs_u = match (lt, rt) {
                (SkslType::INT, SkslType::INT) => format!("u32({rc})"),
                (SkslType::Vec(n, _), SkslType::INT) => format!("vec{n}<u32>(u32({rc}))"),
                (SkslType::Vec(n, _), SkslType::Vec(m, _)) if n == m => format!("vec{n}<u32>({rc})"),
                _ => return Err(err()),
            };
            Ok(TypedExpr::new(format!("(({lc}) {sym} {rhs_u})"), lt))
        }
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
            let sym = match op {
                BinOp::Add => "+",
                BinOp::Sub => "-",
                BinOp::Mul => "*",
                BinOp::Div => "/",
                _ => "%",
            };
            if op == BinOp::Mul {
                let mat_res = match (lt, rt) {
                    (SkslType::Mat(c, r), SkslType::FLOAT) | (SkslType::FLOAT, SkslType::Mat(c, r)) => {
                        Some(SkslType::Mat(c, r))
                    }
                    (SkslType::Mat(c, r), SkslType::Vec(n, SkslScalar::Float)) if n == c => {
                        Some(SkslType::Vec(r, SkslScalar::Float))
                    }
                    (SkslType::Vec(n, SkslScalar::Float), SkslType::Mat(c, r)) if n == r => {
                        Some(SkslType::Vec(c, SkslScalar::Float))
                    }
                    (SkslType::Mat(k1, r), SkslType::Mat(c, k2)) if k1 == k2 => Some(SkslType::Mat(c, r)),
                    _ => None,
                };
                if let Some(ty) = mat_res {
                    return Ok(TypedExpr::new(format!("(({lc}) * ({rc}))"), ty));
                }
            }
            if op == BinOp::Div && matches!(lt, SkslType::Mat(..)) && rt == SkslType::FLOAT {
                return Ok(TypedExpr::new(format!("(({lc}) * (1.0 / ({rc})))"), lt));
            }
            if matches!(op, BinOp::Add | BinOp::Sub) && matches!(lt, SkslType::Mat(..)) && lt == rt {
                return Ok(TypedExpr::new(format!("(({lc}) {sym} ({rc}))"), lt));
            }
            let out_ty = match (lt, rt) {
                (SkslType::Scalar(a), SkslType::Scalar(b)) if a == b && a != SkslScalar::Bool => lt,
                (SkslType::Vec(n, a), SkslType::Vec(m, b)) if n == m && a == b && a != SkslScalar::Bool => lt,
                (SkslType::Vec(_, a), SkslType::Scalar(b)) if a == b && a != SkslScalar::Bool => lt,
                (SkslType::Scalar(a), SkslType::Vec(_, b)) if a == b && a != SkslScalar::Bool => rt,
                _ => return Err(err()),
            };
            Ok(TypedExpr {
                code: format!("(({lc}) {sym} ({rc}))"),
                ty: out_ty,
                int_lit: l.int_lit && r.int_lit && out_ty == SkslType::INT,
            })
        }
    }
}
