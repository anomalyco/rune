//! Recursive-descent WGSL parser (zero external dependencies, `#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use super::WgslError;
use super::ast::*;
mod expr;
mod reserved;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use expr::parse_decimal_u64_fast;
use super::lexer::{RawToken, RawTokenGuard, Span, Token, TokenKind, tokenize_raw_pooled};

/// Parses WGSL `source` into an AST [`Module`].
/// Maximum syntactic nesting depth accepted by the recursive-descent parser.
pub const MAX_PARSE_DEPTH: u32 = 128;

pub fn parse_module(source: &str) -> Result<Module, WgslError> {
    let tokens = tokenize_raw_pooled(source)?;
    reserved::reject_reserved_words(source, &tokens)?;
    let mut p = Parser { source, tokens, pos: 0, pending_gt: 0, depth: 0, in_continuing: false };
    p.parse_file()
}

pub(super) struct Parser<'a> {
    pub(super) source: &'a str,
    pub(super) tokens: RawTokenGuard,
    pub(super) pos: usize,
    /// Tracks split `>>` when closing nested template parameter lists (`array<vec2<f32>>`).
    pub(super) pending_gt: u8,
    /// Current recursion depth for expressions, types, and nested blocks.
    pub(super) depth: u32,
    /// `true` only directly inside a loop `continuing` block (cleared in nested blocks/loops).
    pub(super) in_continuing: bool,
}

impl<'a> Parser<'a> {
    pub(super) fn enter_depth(&mut self) -> Result<(), WgslError> {
        if self.depth >= MAX_PARSE_DEPTH {
            return Err(WgslError::at(
                self.cur().span,
                format!("maximum WGSL nesting depth ({MAX_PARSE_DEPTH}) exceeded"),
            ));
        }
        self.depth += 1;
        Ok(())
    }

    pub(super) fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }
}

impl<'a> Parser<'a> {
    #[inline] fn tok_text(&self, tok: RawToken) -> &'a str { &self.source[tok.span.start..tok.span.end] }
    #[inline] pub(super) fn cur_raw(&self) -> RawToken { self.tokens[self.pos] }

    #[inline]
    pub(super) fn bump_raw(&mut self) -> RawToken {
        let tok = self.tokens[self.pos];
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    #[inline]
    pub(super) fn cur(&self) -> Token<'a> {
        let tok = self.cur_raw();
        Token { kind: tok.kind, text: self.tok_text(tok), span: tok.span }
    }

    #[inline]
    pub(super) fn peek(&self, offset: usize) -> Token<'a> {
        let tok = self.tokens[(self.pos + offset).min(self.tokens.len() - 1)];
        Token { kind: tok.kind, text: self.tok_text(tok), span: tok.span }
    }

    #[inline]
    pub(super) fn bump(&mut self) -> Token<'a> {
        let tok = self.bump_raw();
        Token { kind: tok.kind, text: self.tok_text(tok), span: tok.span }
    }

    #[inline]
    pub(super) fn at(&self, kind: TokenKind) -> bool {
        self.pending_gt == 0 && self.cur_raw().kind == kind
    }

    #[inline]
    pub(super) fn at_kw(&self, kw: &str) -> bool {
        let tok = self.cur_raw();
        self.pending_gt == 0 && tok.kind == TokenKind::Ident && tok.span.end - tok.span.start == kw.len() && self.tok_text(tok) == kw
    }

    #[inline]
    pub(super) fn eat(&mut self, kind: TokenKind) -> bool {
        if self.at(kind) {
            self.bump_raw();
            true
        } else {
            false
        }
    }

    #[inline]
    pub(super) fn eat_kw(&mut self, kw: &str) -> bool {
        if self.at_kw(kw) {
            self.bump_raw();
            true
        } else {
            false
        }
    }

    #[inline]
    pub(super) fn expect(&mut self, kind: TokenKind, what: &str) -> Result<RawToken, WgslError> {
        if self.at(kind) {
            Ok(self.bump_raw())
        } else {
            let tok = self.cur_raw();
            Err(WgslError::at(tok.span, format!("expected {what}, found {:?}", self.tok_text(tok))))
        }
    }

    #[inline]
    pub(super) fn expect_ident(&mut self) -> Result<(String, Span), WgslError> {
        if self.at(TokenKind::Ident) {
            let tok = self.bump_raw();
            Ok((self.tok_text(tok).to_owned(), tok.span))
        } else {
            let tok = self.cur_raw();
            Err(WgslError::at(tok.span, format!("expected identifier, found {:?}", self.tok_text(tok))))
        }
    }

    #[inline]
    pub(super) fn expect_gt(&mut self) -> Result<(), WgslError> {
        if self.pending_gt > 0 {
            self.pending_gt -= 1;
            return Ok(());
        }
        let tok = self.cur_raw();
        match tok.kind {
            TokenKind::Gt => {
                self.bump_raw();
                Ok(())
            }
            TokenKind::Shr => {
                self.bump_raw();
                self.pending_gt += 1;
                Ok(())
            }
            _ => Err(WgslError::at(tok.span, format!("expected '>', found {:?}", self.tok_text(tok)))),
        }
    }

    #[inline]
    pub(super) fn at_gt(&self) -> bool {
        self.pending_gt > 0 || matches!(self.cur_raw().kind, TokenKind::Gt | TokenKind::Shr)
    }

    fn parse_file(&mut self) -> Result<Module, WgslError> {
        let mut module = Module::default();
        while !self.at(TokenKind::Eof) {
            if self.eat(TokenKind::Semi) {
                continue;
            }
            if self.eat_kw("enable") {
                loop {
                    let (ext, _) = self.expect_ident()?;
                    module.enables.push(ext);
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(TokenKind::Semi, "';'")?;
                continue;
            }
            if self.eat_kw("const_assert") {
                let _ = self.parse_expr()?;
                self.expect(TokenKind::Semi, "';'")?;
                continue;
            }
            if self.eat_kw("requires") {
                self.expect_ident()?;
                while self.eat(TokenKind::Comma) {
                    if self.at(TokenKind::Semi) {
                        break;
                    }
                    self.expect_ident()?;
                }
                self.expect(TokenKind::Semi, "';'")?;
                continue;
            }
            if self.eat_kw("diagnostic") {
                self.expect(TokenKind::LParen, "'('")?;
                self.expect_ident()?;
                self.expect(TokenKind::Comma, "','")?;
                self.expect_ident()?;
                if self.eat(TokenKind::Dot) {
                    self.expect_ident()?;
                }
                self.eat(TokenKind::Comma);
                self.expect(TokenKind::RParen, "')'")?;
                self.expect(TokenKind::Semi, "';'")?;
                continue;
            }
            let attrs = self.parse_attrs()?;
            if self.eat_kw("struct") {
                module.structs.push(self.parse_struct()?);
            } else if self.eat_kw("alias") {
                let (name, span) = self.expect_ident()?;
                self.expect(TokenKind::Eq, "'='")?;
                let ty = self.parse_type()?;
                self.expect(TokenKind::Semi, "';'")?;
                module.aliases.push(AliasDecl { name, ty, span });
            } else if self.eat_kw("const") {
                let (name, span) = self.expect_ident()?;
                let ty = if self.eat(TokenKind::Colon) { Some(self.parse_type()?) } else { None };
                self.expect(TokenKind::Eq, "'='")?;
                let init = self.parse_expr()?;
                self.expect(TokenKind::Semi, "';'")?;
                module.consts.push(ConstDecl { name, ty, init, span });
            } else if self.eat_kw("override") {
                let (name, span) = self.expect_ident()?;
                let ty = if self.eat(TokenKind::Colon) { Some(self.parse_type()?) } else { None };
                let init = if self.eat(TokenKind::Eq) { Some(self.parse_expr()?) } else { None };
                self.expect(TokenKind::Semi, "';'")?;
                module.overrides.push(OverrideDecl { attrs, name, ty, init, span });
            } else if self.eat_kw("var") {
                module.globals.push(self.parse_global_var(attrs)?);
            } else if self.eat_kw("fn") {
                module.functions.push(self.parse_fn(attrs)?);
            } else {
                return Err(WgslError::at(self.cur().span, format!("unexpected top-level token {:?}", self.cur().text)));
            }
        }
        Ok(module)
    }

    fn parse_attrs(&mut self) -> Result<Vec<Attribute>, WgslError> {
        let mut attrs = Vec::new();
        while self.eat(TokenKind::At) {
            let (name, span) = self.expect_ident()?;
            let mut args = Vec::new();
            if self.eat(TokenKind::LParen) {
                while !self.at(TokenKind::RParen) && !self.at(TokenKind::Eof) {
                    // Builtin/interpolate arguments can be plain idents or expressions.
                    if matches!(name.as_str(), "builtin" | "interpolate")
                        && self.at(TokenKind::Ident)
                    {
                        let (id, _) = self.expect_ident()?;
                        args.push(AttrArg::Ident(id));
                    } else {
                        args.push(AttrArg::Expr(self.parse_expr()?));
                    }
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(TokenKind::RParen, "')'")?;
            }
            attrs.push(Attribute { name, args, span });
        }
        Ok(attrs)
    }

    fn parse_struct(&mut self) -> Result<StructDecl, WgslError> {
        let (name, span) = self.expect_ident()?;
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut fields = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            let attrs = self.parse_attrs()?;
            let (fname, fspan) = self.expect_ident()?;
            self.expect(TokenKind::Colon, "':'")?;
            let ty = self.parse_type()?;
            fields.push(StructField { attrs, name: fname, ty, span: fspan });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RBrace, "'}'")?;
        self.eat(TokenKind::Semi);
        Ok(StructDecl { name, fields, span })
    }

    fn parse_global_var(&mut self, attrs: Vec<Attribute>) -> Result<GlobalVarDecl, WgslError> {
        let mut space = AddressSpace::Handle;
        let mut access = None;
        if self.eat(TokenKind::Lt) {
            let (sp, sp_span) = self.expect_ident()?;
            space = match sp.as_str() {
                "uniform" => AddressSpace::Uniform,
                "storage" => AddressSpace::Storage,
                "private" => AddressSpace::Private,
                "workgroup" => AddressSpace::Workgroup,
                "immediate" | "push_constant" => AddressSpace::Immediate,
                "function" => AddressSpace::Function,
                _ => return Err(WgslError::at(sp_span, format!("unknown address space '{sp}'"))),
            };
            if self.eat(TokenKind::Comma) {
                let (ac, ac_span) = self.expect_ident()?;
                access = Some(match ac.as_str() {
                    "read" => AccessMode::Read,
                    "write" => AccessMode::Write,
                    "read_write" => AccessMode::ReadWrite,
                    _ => return Err(WgslError::at(ac_span, format!("unknown access mode '{ac}'"))),
                });
            }
            self.expect_gt()?;
        }
        let (name, span) = self.expect_ident()?;
        let ty = if self.eat(TokenKind::Colon) { Some(self.parse_type()?) } else { None };
        let init = if self.eat(TokenKind::Eq) { Some(self.parse_expr()?) } else { None };
        self.expect(TokenKind::Semi, "';'")?;
        Ok(GlobalVarDecl { attrs, space, access, name, ty, init, span })
    }

    fn parse_fn(&mut self, attrs: Vec<Attribute>) -> Result<FnDecl, WgslError> {
        let (name, span) = self.expect_ident()?;
        self.expect(TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        while !self.at(TokenKind::RParen) && !self.at(TokenKind::Eof) {
            let pattrs = self.parse_attrs()?;
            let (pname, pspan) = self.expect_ident()?;
            self.expect(TokenKind::Colon, "':'")?;
            let ty = self.parse_type()?;
            params.push(FnParam { attrs: pattrs, name: pname, ty, span: pspan });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RParen, "')'")?;
        let mut return_attrs = Vec::new();
        let mut return_ty = None;
        if self.eat(TokenKind::Arrow) {
            return_attrs = self.parse_attrs()?;
            return_ty = Some(self.parse_type()?);
        }
        let body = self.parse_block()?;
        Ok(FnDecl { attrs, name, params, return_attrs, return_ty, body, span })
    }

    fn parse_type(&mut self) -> Result<TypeExpr, WgslError> {
        Ok(self.parse_type_h()?.0)
    }

    fn parse_type_h(&mut self) -> Result<(TypeExpr, u32), WgslError> {
        self.enter_depth()?;
        let res = (|| {
            let (name, _) = self.expect_ident()?;
            if self.eat(TokenKind::Lt) {
                let (args, args_h) = self.parse_template_args_h(&name)?;
                self.expect_gt()?;
                Ok((TypeExpr::Template { name, args }, args_h.saturating_add(1)))
            } else {
                Ok((TypeExpr::Named(name), 1))
            }
        })();
        self.exit_depth();
        let (ty, height) = res?;
        self.check_expr_height(height)?;
        Ok((ty, height))
    }

    pub(super) fn parse_template_args_h(
        &mut self,
        name: &str,
    ) -> Result<(Vec<TemplateArg>, u32), WgslError> {
        let mut args = Vec::new();
        let mut max_h = 0u32;
        let mut idx = 0usize;
        while !self.at_gt() && !self.at(TokenKind::Eof) {
            let is_expr_arg = (matches!(name, "array" | "binding_array") && idx == 1)
                || matches!(self.cur_raw().kind, TokenKind::IntLit | TokenKind::FloatLit);
            if is_expr_arg {
                // Parse an expression stopping before `>` / `>>` / `,`.
                let (expr, expr_h) = self.parse_additive_h()?;
                max_h = max_h.max(expr_h);
                args.push(TemplateArg::Expr(expr));
            } else {
                let (ty, ty_h) = self.parse_type_h()?;
                max_h = max_h.max(ty_h);
                args.push(TemplateArg::Type(ty));
            }
            idx += 1;
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        Ok((args, max_h))
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, WgslError> {
        self.enter_depth()?;
        // Clear `in_continuing` for nested compound statements (`if`, `for`, `while`, `switch`,
        // and bare `{ ... }` blocks) so `break if` is only accepted directly in `continuing`.
        let prev_continuing = self.in_continuing;
        self.in_continuing = false;
        let res = (|| {
            self.expect(TokenKind::LBrace, "'{'")?;
            let mut stmts = Vec::new();
            while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
                if self.eat(TokenKind::Semi) {
                    continue;
                }
                stmts.push(self.parse_stmt()?);
            }
            self.expect(TokenKind::RBrace, "'}'")?;
            Ok(stmts)
        })();
        self.in_continuing = prev_continuing;
        self.exit_depth();
        res
    }

    fn parse_continuing_block(&mut self) -> Result<Vec<Stmt>, WgslError> {
        self.enter_depth()?;
        let prev_continuing = self.in_continuing;
        self.in_continuing = true;
        let res = (|| {
            self.expect(TokenKind::LBrace, "'{'")?;
            let mut stmts = Vec::new();
            while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
                if self.eat(TokenKind::Semi) {
                    continue;
                }
                let is_break_if = self.at_kw("break")
                    && self.peek(1).kind == TokenKind::Ident
                    && self.peek(1).text == "if";
                stmts.push(self.parse_stmt()?);
                if is_break_if {
                    if !self.at(TokenKind::RBrace) {
                        return Err(WgslError::at(
                            self.cur().span,
                            "`break if` is only valid as the final statement of a `continuing` block",
                        ));
                    }
                    break;
                }
            }
            self.expect(TokenKind::RBrace, "'}'")?;
            Ok(stmts)
        })();
        self.in_continuing = prev_continuing;
        self.exit_depth();
        res
    }

    fn parse_stmt(&mut self) -> Result<Stmt, WgslError> {
        self.enter_depth()?;
        let res = self.parse_stmt_inner();
        self.exit_depth();
        res
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, WgslError> {
        if self.at(TokenKind::LBrace) {
            return Ok(Stmt::Block(self.parse_block()?));
        }
        if self.at_kw("return") {
            let span = self.bump().span;
            let value = if self.at(TokenKind::Semi) { None } else { Some(self.parse_expr()?) };
            self.expect(TokenKind::Semi, "';'")?;
            return Ok(Stmt::Return { value, span });
        }
        if self.at_kw("if") {
            return self.parse_if();
        }
        if self.at_kw("for") {
            return self.parse_for();
        }
        if self.at_kw("while") {
            let span = self.bump().span;
            let cond = self.parse_expr()?;
            let body = self.parse_block()?;
            return Ok(Stmt::While { cond, body, span });
        }
        if self.at_kw("loop") {
            return self.parse_loop();
        }
        if self.at_kw("switch") {
            return self.parse_switch();
        }
        if self.at_kw("break") {
            let span = self.bump().span;
            if self.eat_kw("if") {
                if !self.in_continuing {
                    return Err(WgslError::at(
                        span,
                        "`break if` is only valid as the final statement of a `continuing` block",
                    ));
                }
                let cond = self.parse_expr()?;
                self.expect(TokenKind::Semi, "';'")?;
                return Ok(Stmt::If { cond, then_body: vec![Stmt::Break(span)], else_body: None, span });
            }
            self.expect(TokenKind::Semi, "';'")?;
            return Ok(Stmt::Break(span));
        }
        if self.at_kw("continue") {
            let span = self.bump().span;
            self.expect(TokenKind::Semi, "';'")?;
            return Ok(Stmt::Continue(span));
        }
        if self.at_kw("discard") {
            let span = self.bump().span;
            self.expect(TokenKind::Semi, "';'")?;
            return Ok(Stmt::Discard(span));
        }
        if self.eat_kw("const_assert") {
            let _ = self.parse_expr()?;
            self.expect(TokenKind::Semi, "';'")?;
            return Ok(Stmt::Block(Vec::new()));
        }
        let stmt = self.parse_simple_stmt()?;
        self.expect(TokenKind::Semi, "';'")?;
        Ok(stmt)
    }

    fn parse_if(&mut self) -> Result<Stmt, WgslError> {
        self.enter_depth()?;
        let res = (|| {
            let span = self.bump().span;
            let cond = self.parse_expr()?;
            let then_body = self.parse_block()?;
            let else_body = if self.eat_kw("else") {
                if self.at_kw("if") {
                    Some(vec![self.parse_if()?])
                } else {
                    Some(self.parse_block()?)
                }
            } else {
                None
            };
            Ok(Stmt::If { cond, then_body, else_body, span })
        })();
        self.exit_depth();
        res
    }

    fn parse_for(&mut self) -> Result<Stmt, WgslError> {
        let span = self.bump().span;
        let has_paren = self.eat(TokenKind::LParen);
        let init = if self.at(TokenKind::Semi) {
            None
        } else {
            Some(Box::new(self.parse_simple_stmt()?))
        };
        self.expect(TokenKind::Semi, "';'")?;
        let cond = if self.at(TokenKind::Semi) { None } else { Some(self.parse_expr()?) };
        self.expect(TokenKind::Semi, "';'")?;
        let update = if (has_paren && self.at(TokenKind::RParen))
            || (!has_paren && self.at(TokenKind::LBrace))
        {
            None
        } else {
            Some(Box::new(self.parse_simple_stmt()?))
        };
        if has_paren {
            self.expect(TokenKind::RParen, "')'")?;
        }
        let body = self.parse_block()?;
        Ok(Stmt::For { init, cond, update, body, span })
    }

    fn parse_loop(&mut self) -> Result<Stmt, WgslError> {
        let span = self.bump().span;
        let prev_continuing = self.in_continuing;
        self.in_continuing = false;
        let res = (|| {
            self.expect(TokenKind::LBrace, "'{'")?;
            let mut body = Vec::new();
            let mut continuing = None;
            while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
                if self.eat_kw("continuing") {
                    continuing = Some(self.parse_continuing_block()?);
                    break;
                }
                if self.eat(TokenKind::Semi) {
                    continue;
                }
                body.push(self.parse_stmt()?);
            }
            self.expect(TokenKind::RBrace, "'}'")?;
            Ok(Stmt::Loop { body, continuing, span })
        })();
        self.in_continuing = prev_continuing;
        res
    }

    fn parse_switch(&mut self) -> Result<Stmt, WgslError> {
        let span = self.bump().span;
        let selector = self.parse_expr()?;
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut cases = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            let mut selectors = Vec::new();
            let mut is_default = false;
            if self.eat_kw("case") {
                loop {
                    if self.at_kw("default") {
                        let dspan = self.bump().span;
                        if is_default {
                            return Err(WgslError::at(
                                dspan,
                                "switch statement has duplicate `default` clause",
                            ));
                        }
                        is_default = true;
                    } else {
                        selectors.push(self.parse_expr()?);
                    }
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                    if self.at(TokenKind::Colon) || self.at(TokenKind::LBrace) {
                        break;
                    }
                }
                self.eat(TokenKind::Colon);
            } else if self.eat_kw("default") {
                is_default = true;
                self.eat(TokenKind::Colon);
            } else {
                return Err(WgslError::at(self.cur().span, format!("expected 'case' or 'default', found {:?}", self.cur().text)));
            }
            let body = self.parse_block()?;
            cases.push(SwitchCase { selectors, is_default, body });
        }
        self.expect(TokenKind::RBrace, "'}'")?;
        Ok(Stmt::Switch { selector, cases, span })
    }

    fn parse_simple_stmt(&mut self) -> Result<Stmt, WgslError> {
        if self.eat_kw("let") {
            let (name, span) = self.expect_ident()?;
            let ty = if self.eat(TokenKind::Colon) { Some(self.parse_type()?) } else { None };
            self.expect(TokenKind::Eq, "'='")?;
            let init = self.parse_expr()?;
            return Ok(Stmt::Let { name, ty, init, span });
        }
        if self.eat_kw("const") {
            let (name, span) = self.expect_ident()?;
            let ty = if self.eat(TokenKind::Colon) { Some(self.parse_type()?) } else { None };
            self.expect(TokenKind::Eq, "'='")?;
            let init = self.parse_expr()?;
            return Ok(Stmt::Const { name, ty, init, span });
        }
        if self.eat_kw("var") {
            if self.eat(TokenKind::Lt) {
                let (sp, sp_span) = self.expect_ident()?;
                if sp != "function" {
                    return Err(WgslError::at(
                        sp_span,
                        format!(
                            "local `var` may only use the `function` address space, found `{sp}`"
                        ),
                    ));
                }
                if self.at(TokenKind::Comma) {
                    return Err(WgslError::at(
                        self.cur().span,
                        "local `var<function>` does not allow an access-mode qualifier",
                    ));
                }
                self.expect_gt()?;
            }
            let (name, span) = self.expect_ident()?;
            let ty = if self.eat(TokenKind::Colon) { Some(self.parse_type()?) } else { None };
            let init = if self.eat(TokenKind::Eq) { Some(self.parse_expr()?) } else { None };
            return Ok(Stmt::Var { name, ty, init, span });
        }
        if self.at_kw("_") && self.peek(1).kind == TokenKind::Eq {
            let span = self.bump().span;
            self.bump();
            let rhs = self.parse_expr()?;
            return Ok(Stmt::PhonyAssign { rhs, span });
        }

        let span = self.cur_raw().span;
        let lhs = self.parse_expr()?;
        if self.eat(TokenKind::PlusPlus) {
            return Ok(Stmt::IncrDecr { lhs, incr: true, span });
        }
        if self.eat(TokenKind::MinusMinus) {
            return Ok(Stmt::IncrDecr { lhs, incr: false, span });
        }
        let op = match self.cur_raw().kind {
            TokenKind::Eq => Some(AssignOp::Assign),
            TokenKind::PlusEq => Some(AssignOp::Add),
            TokenKind::MinusEq => Some(AssignOp::Sub),
            TokenKind::StarEq => Some(AssignOp::Mul),
            TokenKind::SlashEq => Some(AssignOp::Div),
            TokenKind::PercentEq => Some(AssignOp::Mod),
            TokenKind::AmpEq => Some(AssignOp::BitAnd),
            TokenKind::PipeEq => Some(AssignOp::BitOr),
            TokenKind::CaretEq => Some(AssignOp::BitXor),
            TokenKind::ShlEq => Some(AssignOp::Shl),
            TokenKind::ShrEq => Some(AssignOp::Shr),
            _ => None,
        };
        if let Some(op) = op {
            self.bump_raw();
            let rhs = self.parse_expr()?;
            return Ok(Stmt::Assign { lhs, op, rhs, span });
        }
        Ok(Stmt::Expr(lhs))
    }

}
