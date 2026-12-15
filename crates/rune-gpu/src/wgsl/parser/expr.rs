//! Iterative precedence-climbing WGSL expression & literal parser (`MAX_PARSE_DEPTH`-guarded).

#![forbid(unsafe_code)]

use super::Parser;
use crate::wgsl::WgslError;
use crate::wgsl::ast::*;
use crate::wgsl::lexer::{Span, TokenKind};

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
        let mut lhs = self.parse_unary()?;
        while let Some((op, prec)) = bin_op_prec(self.cur().kind, self.pending_gt) {
            if prec < min_prec {
                break;
            }
            self.bump();
            let rhs = self.parse_prec(prec + 1)?;
            lhs = Expr::Binary { op, left: Box::new(lhs), right: Box::new(rhs) };
        }
        Ok(lhs)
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
        if self.cur().kind != TokenKind::Lt {
            return false;
        }
        let mut depth = 0i32;
        let mut idx = self.pos;
        while idx < self.tokens.len() {
            match self.tokens[idx].kind {
                TokenKind::Lt => depth += 1,
                TokenKind::Gt => {
                    depth -= 1;
                    if depth == 0 {
                        return self.tokens.get(idx + 1).is_some_and(|t| t.kind == TokenKind::LParen);
                    }
                }
                TokenKind::Shr => {
                    depth -= 2;
                    if depth == 0 {
                        return self.tokens.get(idx + 1).is_some_and(|t| t.kind == TokenKind::LParen);
                    }
                    if depth < 0 {
                        return false;
                    }
                }
                TokenKind::Semi | TokenKind::LBrace | TokenKind::RBrace | TokenKind::Eof => {
                    return false;
                }
                _ => {}
            }
            idx += 1;
        }
        false
    }

    fn parse_postfix(&mut self) -> Result<Expr, WgslError> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.eat(TokenKind::Dot) {
                let (field, _) = self.expect_ident()?;
                expr = Expr::Member { base: Box::new(expr), field };
            } else if self.eat(TokenKind::LBracket) {
                self.enter_depth()?;
                let idx_res = (|| {
                    let index = self.parse_expr()?;
                    self.expect(TokenKind::RBracket, "']'")?;
                    Ok(index)
                })();
                self.exit_depth();
                expr = Expr::Index { base: Box::new(expr), index: Box::new(idx_res?) };
            } else {
                break;
            }
        }
        Ok(expr)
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
                let template_args = if self.looks_like_template_call() {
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
    let val = if let Some(hex) = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
            .map(|v| v as i64)
            .map_err(|e| WgslError::at(span, format!("invalid hex literal {text:?}: {e}")))?
    } else {
        digits
            .parse::<u64>()
            .map(|v| v as i64)
            .map_err(|e| WgslError::at(span, format!("invalid int literal {text:?}: {e}")))?
    };
    Ok(Literal::Int(val, suffix))
}

fn parse_float_lit(text: &str, span: Span) -> Result<Literal, WgslError> {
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
    Ok(Literal::Float(val, suffix))
}