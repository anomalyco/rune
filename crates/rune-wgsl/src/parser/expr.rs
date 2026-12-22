//! Iterative precedence-climbing WGSL expression & literal parser (`MAX_PARSE_DEPTH`-guarded).

#![forbid(unsafe_code)]

use super::{MAX_PARSE_DEPTH, Parser};
use crate::WgslError;
use crate::ast::*;
use crate::check::parse_mat_dims;
use crate::lexer::{Span, TokenKind};

fn is_templated_expr_ident(name: &str) -> bool {
    matches!(name, "vec2" | "vec3" | "vec4" | "array" | "bitcast")
        || parse_mat_dims(name).is_some()
}

fn bin_op_prec(kind: TokenKind, pending_gt: u8) -> Option<(BinOp, u8)> {
    Some(match kind {
        TokenKind::PipePipe => (BinOp::LogOr, 1),
        TokenKind::AmpAmp => (BinOp::LogAnd, 2),
        TokenKind::Pipe => (BinOp::BitOr, 3),
        TokenKind::Caret => (BinOp::BitXor, 4),
        TokenKind::Amp => (BinOp::BitAnd, 5),
        TokenKind::EqEq => (BinOp::Eq, 6),
        TokenKind::BangEq => (BinOp::Ne, 6),
        TokenKind::Lt => (BinOp::Lt, 7),
        TokenKind::LtEq => (BinOp::Le, 7),
        TokenKind::Gt if pending_gt == 0 => (BinOp::Gt, 7),
        TokenKind::GtEq => (BinOp::Ge, 7),
        TokenKind::Shl => (BinOp::Shl, 8),
        TokenKind::Shr if pending_gt == 0 => (BinOp::Shr, 8),
        TokenKind::Plus => (BinOp::Add, 9),
        TokenKind::Minus => (BinOp::Sub, 9),
        TokenKind::Star => (BinOp::Mul, 10),
        TokenKind::Slash => (BinOp::Div, 10),
        TokenKind::Percent => (BinOp::Mod, 10),
        _ => return None,
    })
}

impl<'a> Parser<'a> {
    pub(super) fn check_expr_height(&self, height: u32) -> Result<(), WgslError> {
        if self.depth.saturating_add(height) > MAX_PARSE_DEPTH {
            return Err(WgslError::at(
                self.cur().span,
                format!("maximum WGSL nesting depth ({MAX_PARSE_DEPTH}) exceeded"),
            ));
        }
        Ok(())
    }

    pub(super) fn parse_expr(&mut self) -> Result<Expr, WgslError> {
        Ok(self.parse_prec(1)?.0)
    }

    pub(super) fn parse_additive_h(&mut self) -> Result<(Expr, u32), WgslError> {
        self.parse_prec(9)
    }

    fn parse_prec(&mut self, min_prec: u8) -> Result<(Expr, u32), WgslError> {
        let (mut lhs, mut lhs_h) = self.parse_unary()?;
        while let Some((op, prec)) = bin_op_prec(self.cur_raw().kind, self.pending_gt) {
            if prec < min_prec {
                break;
            }
            self.check_expr_height(lhs_h.saturating_add(1))?;
            self.bump_raw();
            let (rhs, rhs_h) = self.parse_prec(prec + 1)?;
            lhs_h = lhs_h.max(rhs_h).saturating_add(1);
            self.check_expr_height(lhs_h)?;
            lhs = Expr::Binary { op, left: Box::new(lhs), right: Box::new(rhs) };
        }
        Ok((lhs, lhs_h))
    }

    fn parse_unary(&mut self) -> Result<(Expr, u32), WgslError> {
        let op = match self.cur_raw().kind {
            TokenKind::Minus => Some(UnOp::Neg),
            TokenKind::Bang => Some(UnOp::Not),
            TokenKind::Tilde => Some(UnOp::BitNot),
            TokenKind::Amp => Some(UnOp::AddrOf),
            TokenKind::Star => Some(UnOp::Deref),
            _ => None,
        };
        if let Some(op) = op {
            self.enter_depth()?;
            self.bump_raw();
            let res = self.parse_unary();
            self.exit_depth();
            let (expr, height) = res?;
            let height = height.saturating_add(1);
            self.check_expr_height(height)?;
            return Ok((Expr::Unary { op, expr: Box::new(expr) }, height));
        }
        self.parse_postfix()
    }

    fn looks_like_template_call(&self) -> bool {
        if !self.at(TokenKind::Lt) {
            return false;
        }
        let mut angle_depth = 0usize;
        let mut paren_depth = 0usize;
        let mut idx = self.pos;
        while idx < self.tokens.len() {
            match self.tokens[idx].kind {
                TokenKind::LParen | TokenKind::LBracket => paren_depth += 1,
                TokenKind::RParen | TokenKind::RBracket => {
                    if paren_depth == 0 {
                        return false;
                    }
                    paren_depth -= 1;
                }
                TokenKind::Lt if paren_depth == 0 => angle_depth += 1,
                TokenKind::Gt if paren_depth == 0 => {
                    angle_depth -= 1;
                    if angle_depth == 0 {
                        return self.tokens.get(idx + 1).is_some_and(|t| t.kind == TokenKind::LParen);
                    }
                }
                TokenKind::Shr if paren_depth == 0 => {
                    if angle_depth < 2 {
                        return false;
                    }
                    angle_depth -= 2;
                    if angle_depth == 0 {
                        return self.tokens.get(idx + 1).is_some_and(|t| t.kind == TokenKind::LParen);
                    }
                }
                TokenKind::Semi | TokenKind::LBrace | TokenKind::RBrace | TokenKind::Eof => {
                    return false;
                }
                TokenKind::AmpAmp
                | TokenKind::PipePipe
                | TokenKind::EqEq
                | TokenKind::BangEq
                | TokenKind::LtEq
                | TokenKind::GtEq
                | TokenKind::Eq
                | TokenKind::PlusEq
                | TokenKind::MinusEq
                | TokenKind::StarEq
                | TokenKind::SlashEq
                | TokenKind::PercentEq
                | TokenKind::AmpEq
                | TokenKind::PipeEq
                | TokenKind::CaretEq
                | TokenKind::ShlEq
                | TokenKind::ShrEq
                | TokenKind::Colon
                | TokenKind::Arrow
                    if paren_depth == 0 =>
                {
                    return false;
                }
                _ => {}
            }
            idx += 1;
        }
        false
    }

    fn parse_postfix(&mut self) -> Result<(Expr, u32), WgslError> {
        let (mut expr, mut height) = self.parse_primary()?;
        loop {
            if self.eat(TokenKind::Dot) {
                height = height.saturating_add(1);
                self.check_expr_height(height)?;
                let (field, _) = self.expect_ident()?;
                expr = Expr::Member { base: Box::new(expr), field };
            } else if self.eat(TokenKind::LBracket) {
                self.check_expr_height(height.saturating_add(1))?;
                self.enter_depth()?;
                let idx_res = (|| {
                    let index = self.parse_prec(1)?;
                    self.expect(TokenKind::RBracket, "']'")?;
                    Ok(index)
                })();
                self.exit_depth();
                let (index, idx_h) = idx_res?;
                height = height.max(idx_h).saturating_add(1);
                self.check_expr_height(height)?;
                expr = Expr::Index { base: Box::new(expr), index: Box::new(index) };
            } else {
                break;
            }
        }
        Ok((expr, height))
    }

    fn parse_primary(&mut self) -> Result<(Expr, u32), WgslError> {
        if self.eat(TokenKind::LParen) {
            self.enter_depth()?;
            let res = (|| {
                let inner = self.parse_prec(1)?;
                self.expect(TokenKind::RParen, "')'")?;
                Ok(inner)
            })();
            self.exit_depth();
            return res;
        }
        let tok = self.cur();
        match tok.kind {
            TokenKind::IntLit => {
                self.bump_raw();
                Ok((Expr::Lit(parse_int_lit(tok.text, tok.span)?), 1))
            }
            TokenKind::FloatLit => {
                self.bump_raw();
                Ok((Expr::Lit(parse_float_lit(tok.text, tok.span)?), 1))
            }
            TokenKind::Ident => {
                if tok.text == "true" {
                    self.bump_raw();
                    return Ok((Expr::Lit(Literal::Bool(true)), 1));
                }
                if tok.text == "false" {
                    self.bump_raw();
                    return Ok((Expr::Lit(Literal::Bool(false)), 1));
                }
                self.bump_raw();
                let name = tok.text.to_owned();
                let (template_args, tpl_h) =
                    if is_templated_expr_ident(&name) && self.looks_like_template_call() {
                        self.enter_depth()?;
                        let tpl_res = (|| {
                            self.bump_raw(); // '<'
                            let args = self.parse_template_args_h(&name)?;
                            self.expect_gt()?;
                            Ok(args)
                        })();
                        self.exit_depth();
                        tpl_res?
                    } else {
                        (Vec::new(), 0)
                    };
                if self.eat(TokenKind::LParen) {
                    self.enter_depth()?;
                    let res = (|| {
                        let mut args = Vec::new();
                        let mut max_arg_h = tpl_h;
                        while !self.at(TokenKind::RParen) && !self.at(TokenKind::Eof) {
                            let (arg, arg_h) = self.parse_prec(1)?;
                            max_arg_h = max_arg_h.max(arg_h);
                            args.push(arg);
                            if !self.eat(TokenKind::Comma) {
                                break;
                            }
                        }
                        self.expect(TokenKind::RParen, "')'")?;
                        Ok((Expr::Call { callee: name, template_args, args }, max_arg_h))
                    })();
                    self.exit_depth();
                    let (call, max_arg_h) = res?;
                    let height = max_arg_h.saturating_add(1);
                    self.check_expr_height(height)?;
                    Ok((call, height))
                } else {
                    Ok((Expr::Ident(name), 1))
                }
            }
            _ => Err(WgslError::at(tok.span, format!("unexpected expression token {:?}", tok.text))),
        }
    }
}

/// Parses a 1–19 byte ASCII decimal string without overflow (`10^19 - 1 < u64::MAX`).
#[inline]
pub(super) fn parse_decimal_u64_fast(digits: &str) -> Option<u64> {
    let bytes = digits.as_bytes();
    if bytes.is_empty() || bytes.len() > 19 {
        return None;
    }
    let mut acc = 0u64;
    for &b in bytes {
        let d = b.wrapping_sub(b'0');
        if d > 9 {
            return None;
        }
        acc = acc * 10 + u64::from(d);
    }
    Some(acc)
}

fn parse_int_lit(text: &str, span: Span) -> Result<Literal, WgslError> {
    let (digits, suffix) = if let Some(s) = text.strip_suffix('u') {
        (s, Some('u'))
    } else if let Some(s) = text.strip_suffix('i') {
        (s, Some('i'))
    } else {
        (text, None)
    };
    let raw = if let Some(hex) = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        if hex.is_empty() {
            return Err(WgslError::at(span, format!("invalid hex literal {text:?}: missing digits")));
        }
        u64::from_str_radix(hex, 16)
            .map_err(|e| WgslError::at(span, format!("invalid hex literal {text:?}: {e}")))?
    } else if let Some(val) = parse_decimal_u64_fast(digits) {
        val
    } else {
        digits
            .parse::<u64>()
            .map_err(|e| WgslError::at(span, format!("invalid int literal {text:?}: {e}")))?
    };
    let val = match suffix {
        Some('u') => u32::try_from(raw)
            .map(i64::from)
            .map_err(|_| WgslError::at(span, format!("u32 literal out of range: {text:?}")))?,
        Some('i') => i32::try_from(raw)
            .map(i64::from)
            .map_err(|_| WgslError::at(span, format!("i32 literal out of range: {text:?}")))?,
        None => i64::try_from(raw).map_err(|_| {
            WgslError::at(span, format!("abstract integer literal out of range: {text:?}"))
        })?,
        _ => unreachable!(),
    };
    Ok(Literal::Int(val, suffix))
}

fn parse_float_lit(text: &str, span: Span) -> Result<Literal, WgslError> {
    const F16_MAX: f64 = 65_504.0;
    let (digits, suffix) = if let Some(s) = text.strip_suffix('f') {
        (s, Some('f'))
    } else if let Some(s) = text.strip_suffix('h') {
        (s, Some('h'))
    } else {
        (text, None)
    };
    let val = digits
        .parse::<f64>()
        .map_err(|e| WgslError::at(span, format!("invalid float literal {text:?}: {e}")))?;
    if !val.is_finite() {
        return Err(WgslError::at(span, format!("float literal out of range: {text:?}")));
    }
    match suffix {
        Some('f') if !(val as f32).is_finite() => {
            return Err(WgslError::at(span, format!("f32 literal out of range: {text:?}")));
        }
        Some('h') if !(val as f32).is_finite() || val.abs() > F16_MAX => {
            return Err(WgslError::at(span, format!("f16 literal out of range: {text:?}")));
        }
        _ => {}
    }
    Ok(Literal::Float(val, suffix))
}
