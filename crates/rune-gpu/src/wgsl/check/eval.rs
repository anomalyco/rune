//! WGSL compile-time constant expression evaluator.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use super::{CheckCtx, ConstValue, Scalar, Type};
use crate::wgsl::WgslError;
use crate::wgsl::ast::*;
use crate::wgsl::lexer::Span;

impl CheckCtx {
    pub(super) fn infer_const_type(&self, expr: &Expr) -> Type {
        match expr {
            Expr::Lit(Literal::Bool(_)) => Type::Scalar(Scalar::Bool),
            Expr::Lit(Literal::Int(_, Some('u'))) => Type::Scalar(Scalar::U32),
            Expr::Lit(Literal::Int(_, _)) => Type::Scalar(Scalar::I32),
            Expr::Lit(Literal::Float(_, Some('h'))) => Type::Scalar(Scalar::F16),
            Expr::Lit(Literal::Float(_, _)) => Type::Scalar(Scalar::F32),
            Expr::Call { callee, template_args, .. } => {
                if let Ok(t) = self.resolve_type(
                    &if template_args.is_empty() {
                        TypeExpr::Named(callee.clone())
                    } else {
                        TypeExpr::Template {
                            name: callee.clone(),
                            args: template_args.clone(),
                        }
                    },
                    Span::default(),
                ) {
                    return t;
                }
                Type::Scalar(Scalar::F32)
            }
            _ => Type::Scalar(Scalar::F32),
        }
    }

    pub(super) fn eval_const(
        &self,
        expr: &Expr,
        hint: Option<&TypeExpr>,
    ) -> Result<ConstValue, WgslError> {
        eval_const_in(&self.consts, expr, hint)
    }
}

pub(super) fn eval_const_in(
    consts: &BTreeMap<String, ConstValue>,
    expr: &Expr,
    hint: Option<&TypeExpr>,
) -> Result<ConstValue, WgslError> {
    let val = match expr {
        Expr::Lit(Literal::Bool(b)) => ConstValue::Bool(*b),
        Expr::Lit(Literal::Int(v, Some('u'))) => ConstValue::U32(*v as u32),
        Expr::Lit(Literal::Int(v, Some('i'))) => ConstValue::I32(*v as i32),
        Expr::Lit(Literal::Int(v, _)) => ConstValue::AbstractInt(*v),
        Expr::Lit(Literal::Float(v, Some('f' | 'h'))) => ConstValue::F32(*v as f32),
        Expr::Lit(Literal::Float(v, _)) => ConstValue::AbstractFloat(*v),
        Expr::Ident(name) => *consts.get(name).ok_or_else(|| {
            WgslError::msg(format!("non-constant identifier '{name}' in const expression"))
        })?,
        Expr::Unary { op, expr } => {
            let v = eval_const_in(consts, expr, None)?;
            match (op, v) {
                (UnOp::Neg, ConstValue::F32(x)) => ConstValue::F32(-x),
                (UnOp::Neg, ConstValue::AbstractFloat(x)) => ConstValue::AbstractFloat(-x),
                (UnOp::Neg, ConstValue::I32(x)) => ConstValue::I32(x.wrapping_neg()),
                (UnOp::Neg, ConstValue::AbstractInt(x)) => ConstValue::AbstractInt(x.wrapping_neg()),
                (UnOp::Not, ConstValue::Bool(b)) => ConstValue::Bool(!b),
                (UnOp::BitNot, ConstValue::U32(x)) => ConstValue::U32(!x),
                (UnOp::BitNot, ConstValue::I32(x)) => ConstValue::I32(!x),
                (UnOp::BitNot, ConstValue::AbstractInt(x)) => ConstValue::AbstractInt(!x),
                _ => return Err(WgslError::msg("unsupported unary const op")),
            }
        }
        Expr::Binary { op, left, right } => {
            let l = eval_const_in(consts, left, None)?;
            let r = eval_const_in(consts, right, None)?;
            eval_bin_const(*op, l, r)?
        }
        Expr::Call { callee, args, .. } if args.len() == 1 => {
            let v = eval_const_in(consts, &args[0], None)?;
            match callee.as_str() {
                "u32" => ConstValue::U32(v.as_u32().unwrap_or(0)),
                "i32" => ConstValue::I32(v.as_i32().unwrap_or(0)),
                "f32" | "f16" => ConstValue::F32(v.as_f32().unwrap_or(0.0)),
                "bool" => ConstValue::Bool(v.as_bool().unwrap_or(false)),
                _ => return Err(WgslError::msg(format!("non-scalar const call '{callee}'"))),
            }
        }
        _ => return Err(WgslError::msg("non-scalar const initializer")),
    };
    Ok(match hint {
        Some(TypeExpr::Named(n)) if n == "u32" => {
            val.as_u32().map_or(val, ConstValue::U32)
        }
        Some(TypeExpr::Named(n)) if n == "i32" => {
            val.as_i32().map_or(val, ConstValue::I32)
        }
        Some(TypeExpr::Named(n)) if n == "f32" => {
            val.as_f32().map_or(val, ConstValue::F32)
        }
        _ => val,
    })
}

fn eval_bin_const(op: BinOp, l: ConstValue, r: ConstValue) -> Result<ConstValue, WgslError> {
    if matches!(l, ConstValue::F32(_) | ConstValue::AbstractFloat(_))
        || matches!(r, ConstValue::F32(_) | ConstValue::AbstractFloat(_))
    {
        let a = l.as_f32().unwrap_or(0.0) as f64;
        let b = r.as_f32().unwrap_or(0.0) as f64;
        let out = match op {
            BinOp::Add => a + b,
            BinOp::Sub => a - b,
            BinOp::Mul => a * b,
            BinOp::Div => a / b,
            _ => return Err(WgslError::msg("unsupported float const binary op")),
        };
        return Ok(if matches!(l, ConstValue::F32(_)) || matches!(r, ConstValue::F32(_)) {
            ConstValue::F32(out as f32)
        } else {
            ConstValue::AbstractFloat(out)
        });
    }
    let a = match l {
        ConstValue::U32(x) => i64::from(x),
        ConstValue::I32(x) => i64::from(x),
        ConstValue::AbstractInt(x) => x,
        _ => return Err(WgslError::msg("unsupported const operand")),
    };
    let b = match r {
        ConstValue::U32(x) => i64::from(x),
        ConstValue::I32(x) => i64::from(x),
        ConstValue::AbstractInt(x) => x,
        _ => return Err(WgslError::msg("unsupported const operand")),
    };
    let out = match op {
        BinOp::Add => a.wrapping_add(b),
        BinOp::Sub => a.wrapping_sub(b),
        BinOp::Mul => a.wrapping_mul(b),
        BinOp::Div if b != 0 => a.wrapping_div(b),
        BinOp::Mod if b != 0 => a.wrapping_rem(b),
        BinOp::Shl => a.wrapping_shl(b as u32),
        BinOp::Shr => a.wrapping_shr(b as u32),
        BinOp::BitAnd => a & b,
        BinOp::BitOr => a | b,
        BinOp::BitXor => a ^ b,
        _ => return Err(WgslError::msg("unsupported integer const binary op")),
    };
    if matches!(l, ConstValue::U32(_)) || matches!(r, ConstValue::U32(_)) {
        Ok(ConstValue::U32(out as u32))
    } else if matches!(l, ConstValue::I32(_)) || matches!(r, ConstValue::I32(_)) {
        Ok(ConstValue::I32(out as i32))
    } else {
        Ok(ConstValue::AbstractInt(out))
    }
}