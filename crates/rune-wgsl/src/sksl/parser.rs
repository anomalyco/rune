//! Bounded recursive-descent parser for SkSL/AGSL.

#![forbid(unsafe_code)]

use super::ast::*;
use super::lexer::{TokKind, Token, normalize_float_lit, parse_int_lit};
use super::{MAX_AST_NODES, MAX_FUNCTIONS, MAX_NESTING_DEPTH, MAX_PARAMS, SkslError, SkslType};
use crate::lexer::Span;

struct Parser<'a> {
    src: &'a str,
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
    nodes: usize,
    fn_count: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, tokens: &'a [Token]) -> Self {
        Self { src, tokens, pos: 0, depth: 0, nodes: 0, fn_count: 0 }
    }

    #[inline]
    fn cur(&self) -> Token {
        self.tokens
            .get(self.pos)
            .copied()
            .unwrap_or(Token { kind: TokKind::Eof, span: Span::default() })
    }

    #[inline]
    fn peek_kind(&self, off: usize) -> TokKind {
        self.tokens.get(self.pos + off).map_or(TokKind::Eof, |t| t.kind)
    }

    #[inline]
    fn text(&self, tok: Token) -> &'a str {
        &self.src[tok.span.start..tok.span.end]
    }

    #[inline]
    fn is_kw(&self, kw: &str) -> bool {
        let t = self.cur();
        t.kind == TokKind::Ident && self.text(t) == kw
    }

    #[inline]
    fn bump(&mut self) -> Token {
        let t = self.cur();
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        t
    }

    fn eat(&mut self, kind: TokKind) -> bool {
        if self.cur().kind == kind {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: TokKind, what: &str) -> Result<Token, SkslError> {
        let t = self.cur();
        if t.kind == kind {
            self.bump();
            Ok(t)
        } else {
            Err(SkslError::at(t.span, format!("expected {what}, found '{}'", self.text(t))))
        }
    }

    fn expect_ident(&mut self, what: &str) -> Result<(String, Span), SkslError> {
        let t = self.expect(TokKind::Ident, what)?;
        Ok((self.text(t).to_owned(), t.span))
    }

    fn enter(&mut self, span: Span) -> Result<(), SkslError> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(SkslError::at(
                span,
                format!("nesting depth exceeds limit of {MAX_NESTING_DEPTH}"),
            ));
        }
        self.depth += 1;
        Ok(())
    }

    #[inline]
    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn count_node(&mut self, span: Span) -> Result<(), SkslError> {
        if self.nodes >= MAX_AST_NODES {
            return Err(SkslError::at(
                span,
                format!("AST exceeds limit of {MAX_AST_NODES} nodes"),
            ));
        }
        self.nodes += 1;
        Ok(())
    }

    fn skip_precision(&mut self) {
        while self.is_kw("lowp") || self.is_kw("mediump") || self.is_kw("highp") {
            self.bump();
        }
    }

    fn parse_type(&mut self) -> Result<(SkslType, Span), SkslError> {
        self.skip_precision();
        let t = self.expect(TokKind::Ident, "type name")?;
        let name = self.text(t);
        let Some(ty) = SkslType::from_name(name) else {
            return Err(SkslError::at(t.span, format!("unknown or unsupported type '{name}'")));
        };
        Ok((ty, t.span))
    }

    fn starts_type(&self) -> bool {
        let mut i = 0;
        while let Some(t) = self.tokens.get(self.pos + i) {
            if t.kind != TokKind::Ident {
                return false;
            }
            let s = self.text(*t);
            if matches!(s, "lowp" | "mediump" | "highp") {
                i += 1;
                continue;
            }
            return SkslType::from_name(s).is_some();
        }
        false
    }

    fn parse_program(&mut self) -> Result<Program, SkslError> {
        let mut decls = Vec::new();
        while self.cur().kind != TokKind::Eof {
            if self.eat(TokKind::Semi) {
                continue;
            }
            self.parse_top_decl(&mut decls)?;
        }
        Ok(Program { decls })
    }

    fn parse_layout(&mut self) -> Result<bool, SkslError> {
        self.bump(); // `layout`
        self.expect(TokKind::LParen, "'(' after layout")?;
        let mut is_color = false;
        loop {
            let (qual, span) = self.expect_ident("layout qualifier")?;
            if qual == "color" {
                is_color = true;
            } else {
                return Err(SkslError::at(span, format!("unsupported layout qualifier '{qual}'")));
            }
            if !self.eat(TokKind::Comma) {
                break;
            }
        }
        self.expect(TokKind::RParen, "')' after layout qualifier")?;
        Ok(is_color)
    }

    fn parse_top_decl(&mut self, out: &mut Vec<Decl>) -> Result<(), SkslError> {
        if self.is_kw("precision") {
            self.bump();
            self.skip_precision();
            let _ = self.expect(TokKind::Ident, "type in precision statement")?;
            self.expect(TokKind::Semi, "';'")?;
            return Ok(());
        }

        let mut is_color = false;
        if self.is_kw("layout") {
            is_color = self.parse_layout()?;
        }
        if self.is_kw("in") && self.peek_is_kw(1, "uniform") {
            self.bump();
        }
        if self.is_kw("uniform") {
            self.bump();
            if self.is_kw("shader") {
                if is_color {
                    return Err(SkslError::at(
                        self.cur().span,
                        "layout(color) cannot be applied to 'uniform shader'",
                    ));
                }
                self.bump();
                loop {
                    let (name, span) = self.expect_ident("shader uniform name")?;
                    self.count_node(span)?;
                    out.push(Decl::ChildShader { name, span });
                    if !self.eat(TokKind::Comma) {
                        break;
                    }
                }
                self.expect(TokKind::Semi, "';'")?;
                return Ok(());
            }
            let (ty, ty_span) = self.parse_type()?;
            if ty == SkslType::Void {
                return Err(SkslError::at(ty_span, "uniform cannot have type 'void'"));
            }
            if is_color && !ty.is_color_uniform_type() {
                return Err(SkslError::at(
                    ty_span,
                    format!("layout(color) requires float3/half3/float4/half4, got {ty}"),
                ));
            }
            loop {
                let (name, span) = self.expect_ident("uniform name")?;
                if self.cur().kind == TokKind::LBracket {
                    return Err(SkslError::at(
                        self.cur().span,
                        "array uniforms are not supported yet",
                    ));
                }
                self.count_node(span)?;
                out.push(Decl::Uniform { name, ty, is_color, span });
                if !self.eat(TokKind::Comma) {
                    break;
                }
            }
            self.expect(TokKind::Semi, "';'")?;
            return Ok(());
        }
        if is_color {
            return Err(SkslError::at(
                self.cur().span,
                "layout(color) is only valid on uniform declarations",
            ));
        }

        while self.is_kw("inline") || self.is_kw("noinline") {
            self.bump();
        }
        let is_const = if self.is_kw("const") {
            self.bump();
            true
        } else {
            false
        };
        let (ty, ty_span) = self.parse_type()?;
        let (name, name_span) = self.expect_ident("declaration name")?;

        if !is_const && self.cur().kind == TokKind::LParen {
            return self.parse_fn_rest(ty, name, name_span, out);
        }
        if ty == SkslType::Void {
            return Err(SkslError::at(ty_span, "variable cannot have type 'void'"));
        }
        let mut cur_name = name;
        let mut cur_span = name_span;
        loop {
            if self.cur().kind == TokKind::LBracket {
                return Err(SkslError::at(self.cur().span, "array variables are not supported yet"));
            }
            let init = if self.eat(TokKind::Eq) {
                Some(self.parse_assign()?)
            } else {
                None
            };
            if is_const && init.is_none() {
                return Err(SkslError::at(cur_span, "const declaration requires an initializer"));
            }
            self.count_node(cur_span)?;
            out.push(Decl::GlobalVar { is_const, ty, name: cur_name, init, span: cur_span });
            if !self.eat(TokKind::Comma) {
                break;
            }
            let next = self.expect_ident("variable name")?;
            cur_name = next.0;
            cur_span = next.1;
        }
        self.expect(TokKind::Semi, "';'")?;
        Ok(())
    }

    fn peek_is_kw(&self, off: usize, kw: &str) -> bool {
        self.tokens
            .get(self.pos + off)
            .is_some_and(|t| t.kind == TokKind::Ident && self.text(*t) == kw)
    }

    fn parse_fn_rest(
        &mut self,
        ret: SkslType,
        name: String,
        span: Span,
        out: &mut Vec<Decl>,
    ) -> Result<(), SkslError> {
        self.expect(TokKind::LParen, "'('")?;
        let mut params = Vec::new();
        if self.cur().kind != TokKind::RParen {
            // Accept C-style `fn(void)`.
            if self.is_kw("void") && self.peek_kind(1) == TokKind::RParen {
                self.bump();
            } else {
                loop {
                    if params.len() >= MAX_PARAMS {
                        return Err(SkslError::at(
                            self.cur().span,
                            format!("function '{name}' exceeds {MAX_PARAMS}-parameter limit"),
                        ));
                    }
                    let mut qual = ParamQual::In;
                    if self.is_kw("const") {
                        self.bump();
                        qual = ParamQual::Const;
                        if self.is_kw("in") {
                            self.bump();
                        }
                    } else if self.is_kw("inout") {
                        self.bump();
                        qual = ParamQual::InOut;
                    } else if self.is_kw("out") {
                        self.bump();
                        qual = ParamQual::Out;
                    } else if self.is_kw("in") {
                        self.bump();
                        qual = ParamQual::In;
                    }
                    let (pty, pty_span) = self.parse_type()?;
                    if pty == SkslType::Void {
                        return Err(SkslError::at(pty_span, "parameter cannot have type 'void'"));
                    }
                    let (pname, pspan) = if self.cur().kind == TokKind::Ident {
                        self.expect_ident("parameter name")?
                    } else {
                        (format!("arg{}", params.len()), pty_span)
                    };
                    params.push(Param { name: pname, ty: pty, qual, span: pspan });
                    if !self.eat(TokKind::Comma) {
                        break;
                    }
                }
            }
        }
        self.expect(TokKind::RParen, "')'")?;
        // Forward declaration prototype: WGSL supports calling functions defined later.
        if self.eat(TokKind::Semi) {
            return Ok(());
        }
        if self.fn_count >= MAX_FUNCTIONS {
            return Err(SkslError::at(
                span,
                format!("shader exceeds {MAX_FUNCTIONS}-function limit"),
            ));
        }
        self.fn_count += 1;
        let body = self.parse_block()?;
        self.count_node(span)?;
        out.push(Decl::Function(FnDecl { name, ret, params, body, span }));
        Ok(())
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, SkslError> {
        let open = self.expect(TokKind::LBrace, "'{'")?;
        self.enter(open.span)?;
        let mut stmts = Vec::new();
        while !matches!(self.cur().kind, TokKind::RBrace | TokKind::Eof) {
            stmts.push(self.parse_stmt()?);
        }
        self.leave();
        self.expect(TokKind::RBrace, "'}'")?;
        Ok(stmts)
    }

    fn parse_var_items(&mut self, is_const: bool) -> Result<Vec<VarItem>, SkslError> {
        let mut items = Vec::new();
        loop {
            let (name, span) = self.expect_ident("variable name")?;
            if self.cur().kind == TokKind::LBracket {
                return Err(SkslError::at(self.cur().span, "array variables are not supported yet"));
            }
            let init = if self.eat(TokKind::Eq) {
                Some(self.parse_assign()?)
            } else {
                None
            };
            if is_const && init.is_none() {
                return Err(SkslError::at(span, "const declaration requires an initializer"));
            }
            self.count_node(span)?;
            items.push(VarItem { name, init, span });
            if !self.eat(TokKind::Comma) {
                break;
            }
        }
        Ok(items)
    }

    fn starts_local_var_decl(&self) -> bool {
        if self.is_kw("const") {
            return true;
        }
        if !self.starts_type() {
            return false;
        }
        let mut i = 0;
        while self.peek_is_kw(i, "lowp") || self.peek_is_kw(i, "mediump") || self.peek_is_kw(i, "highp") {
            i += 1;
        }
        // Distinguish `float2(1.0);` (type ctor expr) from `float2 p = ...;` (var decl).
        self.peek_kind(i + 1) == TokKind::Ident
    }

    fn parse_stmt(&mut self) -> Result<Stmt, SkslError> {
        let t = self.cur();
        self.count_node(t.span)?;
        if self.eat(TokKind::Semi) {
            return Ok(Stmt::Empty);
        }
        if t.kind == TokKind::LBrace {
            return Ok(Stmt::Block(self.parse_block()?));
        }
        if self.is_kw("if") {
            self.bump();
            self.enter(t.span)?;
            self.expect(TokKind::LParen, "'(' after if")?;
            let cond = self.parse_assign()?;
            self.expect(TokKind::RParen, "')' after if condition")?;
            let then_branch = Box::new(self.parse_stmt()?);
            let else_branch = if self.is_kw("else") {
                self.bump();
                Some(Box::new(self.parse_stmt()?))
            } else {
                None
            };
            self.leave();
            return Ok(Stmt::If { cond, then_branch, else_branch, span: t.span });
        }
        if self.is_kw("for") {
            self.bump();
            self.enter(t.span)?;
            self.expect(TokKind::LParen, "'(' after for")?;
            let init = if self.eat(TokKind::Semi) {
                ForInit::None
            } else if self.starts_local_var_decl() {
                let is_const = if self.is_kw("const") { self.bump(); true } else { false };
                let (ty, ty_span) = self.parse_type()?;
                if ty == SkslType::Void {
                    return Err(SkslError::at(ty_span, "variable cannot have type 'void'"));
                }
                let items = self.parse_var_items(is_const)?;
                self.expect(TokKind::Semi, "';' in for header")?;
                ForInit::VarDecl { is_const, ty, items }
            } else {
                let e = self.parse_assign()?;
                self.expect(TokKind::Semi, "';' in for header")?;
                ForInit::Expr(e)
            };
            let cond = if self.cur().kind == TokKind::Semi {
                None
            } else {
                Some(self.parse_assign()?)
            };
            self.expect(TokKind::Semi, "';' in for header")?;
            let update = if self.cur().kind == TokKind::RParen {
                None
            } else {
                Some(self.parse_assign()?)
            };
            self.expect(TokKind::RParen, "')' after for header")?;
            let body = Box::new(self.parse_stmt()?);
            self.leave();
            return Ok(Stmt::For { init, cond, update, body, span: t.span });
        }
        if self.is_kw("while") {
            self.bump();
            self.enter(t.span)?;
            self.expect(TokKind::LParen, "'(' after while")?;
            let cond = self.parse_assign()?;
            self.expect(TokKind::RParen, "')' after while condition")?;
            let body = Box::new(self.parse_stmt()?);
            self.leave();
            return Ok(Stmt::While { cond, body, span: t.span });
        }
        if self.is_kw("do") {
            self.bump();
            self.enter(t.span)?;
            let body = Box::new(self.parse_stmt()?);
            if !self.is_kw("while") {
                return Err(SkslError::at(self.cur().span, "expected 'while' after do body"));
            }
            self.bump();
            self.expect(TokKind::LParen, "'(' after while")?;
            let cond = self.parse_assign()?;
            self.expect(TokKind::RParen, "')' after while condition")?;
            self.expect(TokKind::Semi, "';' after do-while")?;
            self.leave();
            return Ok(Stmt::DoWhile { body, cond, span: t.span });
        }
        if self.is_kw("return") {
            self.bump();
            let value = if self.cur().kind == TokKind::Semi {
                None
            } else {
                Some(self.parse_assign()?)
            };
            self.expect(TokKind::Semi, "';' after return")?;
            return Ok(Stmt::Return { value, span: t.span });
        }
        if self.is_kw("break") {
            self.bump();
            self.expect(TokKind::Semi, "';' after break")?;
            return Ok(Stmt::Break(t.span));
        }
        if self.is_kw("continue") {
            self.bump();
            self.expect(TokKind::Semi, "';' after continue")?;
            return Ok(Stmt::Continue(t.span));
        }
        if self.is_kw("discard") {
            self.bump();
            self.expect(TokKind::Semi, "';' after discard")?;
            return Ok(Stmt::Discard(t.span));
        }
        if self.starts_local_var_decl() {
            let is_const = if self.is_kw("const") { self.bump(); true } else { false };
            let (ty, ty_span) = self.parse_type()?;
            if ty == SkslType::Void {
                return Err(SkslError::at(ty_span, "variable cannot have type 'void'"));
            }
            let items = self.parse_var_items(is_const)?;
            self.expect(TokKind::Semi, "';' after variable declaration")?;
            return Ok(Stmt::VarDecl { is_const, ty, items });
        }
        let expr = self.parse_assign()?;
        self.expect(TokKind::Semi, "';' after expression")?;
        Ok(Stmt::Expr(expr))
    }

    fn parse_assign(&mut self) -> Result<Expr, SkslError> {
        let span = self.cur().span;
        self.enter(span)?;
        let lhs = self.parse_ternary()?;
        let op = match self.cur().kind {
            TokKind::Eq => Some(AssignOp::Set),
            TokKind::PlusEq => Some(AssignOp::Add),
            TokKind::MinusEq => Some(AssignOp::Sub),
            TokKind::StarEq => Some(AssignOp::Mul),
            TokKind::SlashEq => Some(AssignOp::Div),
            TokKind::PercentEq => Some(AssignOp::Mod),
            TokKind::AmpEq => Some(AssignOp::BitAnd),
            TokKind::PipeEq => Some(AssignOp::BitOr),
            TokKind::CaretEq => Some(AssignOp::BitXor),
            TokKind::ShlEq => Some(AssignOp::Shl),
            TokKind::ShrEq => Some(AssignOp::Shr),
            _ => None,
        };
        let res = if let Some(op) = op {
            let op_span = self.bump().span;
            let rhs = self.parse_assign()?;
            self.count_node(op_span)?;
            Expr { kind: ExprKind::Assign { op, lhs: Box::new(lhs), rhs: Box::new(rhs) }, span: op_span }
        } else {
            lhs
        };
        self.leave();
        Ok(res)
    }

    fn parse_ternary(&mut self) -> Result<Expr, SkslError> {
        let cond = self.parse_binary(1)?;
        if self.cur().kind == TokKind::Question {
            let q = self.bump().span;
            self.enter(q)?;
            let then_expr = self.parse_assign()?;
            self.expect(TokKind::Colon, "':' in ternary expression")?;
            let else_expr = self.parse_assign()?;
            self.leave();
            self.count_node(q)?;
            return Ok(Expr {
                kind: ExprKind::Ternary {
                    cond: Box::new(cond),
                    then_expr: Box::new(then_expr),
                    else_expr: Box::new(else_expr),
                },
                span: q,
            });
        }
        Ok(cond)
    }

    fn bin_prec(kind: TokKind) -> Option<(u8, BinOp)> {
        Some(match kind {
            TokKind::PipePipe => (1, BinOp::Or),
            TokKind::CaretCaret => (2, BinOp::Xor),
            TokKind::AmpAmp => (3, BinOp::And),
            TokKind::Pipe => (4, BinOp::BitOr),
            TokKind::Caret => (5, BinOp::BitXor),
            TokKind::Amp => (6, BinOp::BitAnd),
            TokKind::EqEq => (7, BinOp::Eq),
            TokKind::BangEq => (7, BinOp::Ne),
            TokKind::Lt => (8, BinOp::Lt),
            TokKind::LtEq => (8, BinOp::Le),
            TokKind::Gt => (8, BinOp::Gt),
            TokKind::GtEq => (8, BinOp::Ge),
            TokKind::Shl => (9, BinOp::Shl),
            TokKind::Shr => (9, BinOp::Shr),
            TokKind::Plus => (10, BinOp::Add),
            TokKind::Minus => (10, BinOp::Sub),
            TokKind::Star => (11, BinOp::Mul),
            TokKind::Slash => (11, BinOp::Div),
            TokKind::Percent => (11, BinOp::Mod),
            _ => return None,
        })
    }

    fn parse_binary(&mut self, min_prec: u8) -> Result<Expr, SkslError> {
        let mut left = self.parse_unary()?;
        while let Some((prec, op)) = Self::bin_prec(self.cur().kind) {
            if prec < min_prec {
                break;
            }
            let op_span = self.bump().span;
            let right = self.parse_binary(prec + 1)?;
            self.count_node(op_span)?;
            left = Expr {
                kind: ExprKind::Binary { op, left: Box::new(left), right: Box::new(right) },
                span: op_span,
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, SkslError> {
        let op = match self.cur().kind {
            TokKind::Plus => Some(UnOp::Pos),
            TokKind::Minus => Some(UnOp::Neg),
            TokKind::Bang => Some(UnOp::Not),
            TokKind::Tilde => Some(UnOp::BitNot),
            TokKind::PlusPlus => Some(UnOp::PreInc),
            TokKind::MinusMinus => Some(UnOp::PreDec),
            _ => None,
        };
        if let Some(op) = op {
            let span = self.bump().span;
            self.enter(span)?;
            let expr = self.parse_unary()?;
            self.leave();
            self.count_node(span)?;
            return Ok(Expr { kind: ExprKind::Unary { op, expr: Box::new(expr) }, span });
        }
        self.parse_postfix()
    }

    fn parse_args(&mut self) -> Result<Vec<Expr>, SkslError> {
        self.expect(TokKind::LParen, "'('")?;
        let mut args = Vec::new();
        if self.cur().kind != TokKind::RParen {
            loop {
                args.push(self.parse_assign()?);
                if !self.eat(TokKind::Comma) {
                    break;
                }
            }
        }
        self.expect(TokKind::RParen, "')'")?;
        Ok(args)
    }

    fn parse_postfix(&mut self) -> Result<Expr, SkslError> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.cur().kind {
                TokKind::Dot => {
                    let dot = self.bump().span;
                    let (field, _) = self.expect_ident("field or swizzle name")?;
                    self.count_node(dot)?;
                    if self.cur().kind == TokKind::LParen {
                        self.enter(dot)?;
                        let args = self.parse_args()?;
                        self.leave();
                        expr = Expr {
                            kind: ExprKind::MethodCall { recv: Box::new(expr), method: field, args },
                            span: dot,
                        };
                    } else {
                        expr = Expr {
                            kind: ExprKind::Member { base: Box::new(expr), field },
                            span: dot,
                        };
                    }
                }
                TokKind::LBracket => {
                    let br = self.bump().span;
                    self.enter(br)?;
                    let index = self.parse_assign()?;
                    self.expect(TokKind::RBracket, "']'")?;
                    self.leave();
                    self.count_node(br)?;
                    expr = Expr {
                        kind: ExprKind::Index { base: Box::new(expr), index: Box::new(index) },
                        span: br,
                    };
                }
                TokKind::PlusPlus => {
                    let span = self.bump().span;
                    self.count_node(span)?;
                    expr = Expr { kind: ExprKind::Postfix { op: PostOp::Inc, expr: Box::new(expr) }, span };
                }
                TokKind::MinusMinus => {
                    let span = self.bump().span;
                    self.count_node(span)?;
                    expr = Expr { kind: ExprKind::Postfix { op: PostOp::Dec, expr: Box::new(expr) }, span };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, SkslError> {
        let t = self.cur();
        self.count_node(t.span)?;
        match t.kind {
            TokKind::LParen => {
                self.bump();
                self.enter(t.span)?;
                let inner = self.parse_assign()?;
                self.expect(TokKind::RParen, "')'")?;
                self.leave();
                Ok(inner)
            }
            TokKind::Int => {
                self.bump();
                Ok(Expr { kind: ExprKind::Int(parse_int_lit(self.text(t), t.span)?), span: t.span })
            }
            TokKind::Float => {
                self.bump();
                let norm = normalize_float_lit(self.text(t), t.span)?;
                Ok(Expr { kind: ExprKind::Float(norm), span: t.span })
            }
            TokKind::Ident => {
                self.bump();
                let name = self.text(t);
                if name == "true" {
                    return Ok(Expr { kind: ExprKind::Bool(true), span: t.span });
                }
                if name == "false" {
                    return Ok(Expr { kind: ExprKind::Bool(false), span: t.span });
                }
                if self.cur().kind == TokKind::LParen {
                    self.enter(t.span)?;
                    let args = self.parse_args()?;
                    self.leave();
                    return Ok(Expr {
                        kind: ExprKind::Call { callee: name.to_owned(), args },
                        span: t.span,
                    });
                }
                Ok(Expr { kind: ExprKind::Ident(name.to_owned()), span: t.span })
            }
            _ => Err(SkslError::at(t.span, format!("expected expression, found '{}'", self.text(t)))),
        }
    }
}

pub(super) fn parse(source: &str, tokens: &[Token]) -> Result<Program, SkslError> {
    Parser::new(source, tokens).parse_program()
}
