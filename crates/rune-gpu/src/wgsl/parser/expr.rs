//! Iterative precedence-climbing WGSL expression & literal parser (`MAX_PARSE_DEPTH`-guarded).

#![forbid(unsafe_code)]

use super::Parser;
use crate::wgsl::WgslError;
use crate::wgsl::ast::*;
use crate::wgsl::check::parse_mat_dims;
use crate::wgsl::lexer::{Span, TokenKind};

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
    pub(super) fn parse_expr(&mut self) -> Result<Expr, WgslError> {
        self.parse_prec(1)
    }

    pub(super) fn parse_additive(&mut self) -> Result<Expr, WgslError> {
        self.parse_prec(9)
    }

    fn parse_prec(&mut self, min_prec: u8) -> Result<Expr, WgslError> {
        let mut entered = 0u32;
        let res = (|| {
            let mut lhs = self.parse_unary()?;
            while let Some((op, prec)) = bin_op_prec(self.cur().kind, self.pending_gt) {
                if prec < min_prec {
                    break;
                }
                self.enter_depth()?;
                entered += 1;
                self.bump();
                let rhs = self.parse_prec(prec + 1)?;
                lhs = Expr::Binary { op, left: Box::new(lhs), right: Box::new(rhs) };
            }
            Ok(lhs)
        })();
        for _ in 0..entered {
            self.exit_depth();
        }
        res
    }
    fn parse_unary(&mut self) -> Result<Expr, WgslError> {
        let op = match self.cur().kind {
            TokenKind::Minus => Some(UnOp::Neg),
            TokenKind::Bang => Some(UnOp::Not),
            TokenKind::Tilde => Some(UnOp::BitNot),
            TokenKind::Amp => Some(UnOp::AddrOf),
            TokenKind::Star => Some(UnOp::Deref),
            _ => None,
        };
        if let Some(op) = op {
            self.enter_depth()?;
            self.bump();
            let res = self.parse_unary();
            self.exit_depth();
            return Ok(Expr::Unary { op, expr: Box::new(res?) });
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

    fn parse_postfix(&mut self) -> Result<Expr, WgslError> {
        let mut entered = 0u32;
        let res = (|| {
            let mut expr = self.parse_primary()?;
            loop {
                if self.eat(TokenKind::Dot) {
                    self.enter_depth()?;
                    entered += 1;
                    let (field, _) = self.expect_ident()?;
                    expr = Expr::Member { base: Box::new(expr), field };
                } else if self.eat(TokenKind::LBracket) {
                    self.enter_depth()?;
                    entered += 1;
                    let index = self.parse_expr()?;
                    self.expect(TokenKind::RBracket, "']'")?;
                    expr = Expr::Index { base: Box::new(expr), index: Box::new(index) };
                } else {
                    break;
                }
            }
            Ok(expr)
        })();
        for _ in 0..entered {
            self.exit_depth();
        }
        res
    }

    fn parse_primary(&mut self) -> Result<Expr, WgslError> {
        if self.eat(TokenKind::LParen) {
            self.enter_depth()?;
            let res = (|| {
                let inner = self.parse_expr()?;
                self.expect(TokenKind::RParen, "')'")?;
                Ok(inner)
            })();
            self.exit_depth();
            return res;
        }
        let tok = self.cur();
        match tok.kind {
            TokenKind::IntLit => {
                self.bump();
                Ok(Expr::Lit(parse_int_lit(tok.text, tok.span)?))
            }
            TokenKind::FloatLit => {
                self.bump();
                Ok(Expr::Lit(parse_float_lit(tok.text, tok.span)?))
            }
            TokenKind::Ident => {
                if tok.text == "true" {
                    self.bump();
                    return Ok(Expr::Lit(Literal::Bool(true)));
                }
                if tok.text == "false" {
                    self.bump();
                    return Ok(Expr::Lit(Literal::Bool(false)));
                }
                self.bump();
                let name = tok.text.to_owned();
                let template_args =
                    if is_templated_expr_ident(&name) && self.looks_like_template_call() {
                        self.bump(); // '<'
                        let args = self.parse_template_args(&name)?;
                        self.expect_gt()?;
                        args
                    } else {
                        Vec::new()
                    };
                if self.eat(TokenKind::LParen) {
                    self.enter_depth()?;
                    let res = (|| {
                        let mut args = Vec::new();
                        while !self.at(TokenKind::RParen) && !self.at(TokenKind::Eof) {
                            args.push(self.parse_expr()?);
                            if !self.eat(TokenKind::Comma) {
                                break;
                            }
                        }
                        self.expect(TokenKind::RParen, "')'")?;
                        Ok(Expr::Call { callee: name, template_args, args })
                    })();
                    self.exit_depth();
                    res
                } else {
                    Ok(Expr::Ident(name))
                }
            }
            _ => Err(WgslError::at(tok.span, format!("unexpected expression token {:?}", tok.text))),
        }
    }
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