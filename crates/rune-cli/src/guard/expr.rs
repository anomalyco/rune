//! Type classification and pure `const` initializer parsing/literal-scrubbing for `guard`.

use super::lex::{
    Delim, LitKind, Token, is_exact_punct_pair, is_punct_pair, is_single_punct,
    is_standalone_punct,
};

const CONST_GENERIC_SCALARS: &[&str] = &[
    "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
    "bool", "char",
];

fn has_top_level_punct(tokens: &[Token], ch: char) -> bool {
    tokens.iter().enumerate().any(|(i, _)| is_single_punct(tokens, i, ch))
}

pub(crate) fn split_top_level_commas(tokens: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, _) in tokens.iter().enumerate() {
        if is_single_punct(tokens, i, ',') {
            out.push(&tokens[start..i]);
            start = i + 1;
        }
    }
    if start < tokens.len() {
        out.push(&tokens[start..]);
    }
    out
}

fn unwrap_paren(mut ty: &[Token]) -> &[Token] {
    while let [Token::Group(Delim::Paren, inner)] = ty {
        if inner.is_empty() || has_top_level_punct(inner, ',') {
            break;
        }
        ty = inner;
    }
    ty
}

fn primitive_ident(ty: &[Token]) -> Option<&str> {
    let mut ty = unwrap_paren(ty);
    if is_exact_punct_pair(ty, 0, ':', ':') {
        ty = &ty[2..];
    }
    match ty {
        [Token::Ident(only)] => Some(only.as_str()),
        [
            Token::Ident(root),
            Token::Punct(':', true),
            Token::Punct(':', false),
            Token::Ident(prim),
            Token::Punct(':', true),
            Token::Punct(':', false),
            Token::Ident(only),
        ] if (root == "core" || root == "std") && prim == "primitive" => Some(only.as_str()),
        _ => None,
    }
}

/// Types that can serve as Rust const-generic parameters, array lengths, or enum discriminants.
pub(crate) fn is_const_generic_scalar(ty: &[Token]) -> bool {
    primitive_ident(ty).is_some_and(|id| CONST_GENERIC_SCALARS.contains(&id))
}

fn is_primitive_type(ty: &[Token]) -> bool {
    primitive_ident(ty)
        .is_some_and(|id| id == "f32" || id == "f64" || CONST_GENERIC_SCALARS.contains(&id))
}

fn split_ref_type(ty: &[Token]) -> Option<(Option<&str>, bool, &[Token])> {
    if !matches!(ty.first(), Some(Token::Punct('&', _))) || is_punct_pair(ty, 0, '&', '=') {
        return None;
    }
    let mut i = 1;
    let lt = match ty.get(i) {
        Some(Token::Lifetime(name)) => {
            i += 1;
            Some(name.as_str())
        }
        _ => None,
    };
    let is_mut = ty.get(i).is_some_and(|t| t.is_ident("mut"));
    if is_mut {
        i += 1;
    }
    Some((lt, is_mut, &ty[i..]))
}

/// Primitive, `&str`, fixed arrays, slices, or tuples built strictly from them.
pub(crate) fn is_value_type(ty: &[Token]) -> bool {
    let ty = unwrap_paren(ty);
    if is_primitive_type(ty) {
        return true;
    }
    if let Some((lt, is_mut, elem)) = split_ref_type(ty) {
        if is_mut || lt.is_some_and(|name| name != "static") {
            return false;
        }
        let elem = unwrap_paren(elem);
        if primitive_ident(elem) == Some("str") {
            return true;
        }
        if let [Token::Group(Delim::Bracket, inner)] = elem {
            return match inner.iter().position(|t| t.is_punct(';')) {
                Some(semi) => is_value_type(&inner[..semi]),
                None => is_value_type(inner),
            };
        }
        return false;
    }
    if let [Token::Group(Delim::Bracket, inner)] = ty {
        return inner
            .iter()
            .position(|t| t.is_punct(';'))
            .is_some_and(|semi| is_value_type(&inner[..semi]));
    }
    if let [Token::Group(Delim::Paren, inner)] = ty {
        return split_top_level_commas(inner)
            .into_iter()
            .all(is_value_type);
    }
    false
}

pub(crate) fn is_forbidden_const_type(ty: &[Token]) -> bool {
    let ty = unwrap_paren(ty);
    let Some(first) = ty.first() else {
        return true;
    };
    if matches!(
        first,
        Token::Ident(kw) if matches!(kw.as_str(), "fn" | "unsafe" | "extern" | "dyn" | "impl")
    ) {
        return true;
    }
    if first.is_ident("for") && ty.get(1).is_some_and(|t| t.is_punct('<')) {
        return true;
    }
    if first.is_punct('*') {
        return true;
    }
    if ty.len() == 1 && (first.is_ident("_") || first.is_punct('!')) {
        return true;
    }
    if ty.len() >= 2
        && matches!(ty.last(), Some(Token::Group(_, _)))
        && is_standalone_punct(ty, ty.len() - 2, '!')
    {
        return true;
    }
    if has_top_level_punct(ty, '+') {
        return true;
    }
    if let Some((_, is_mut, elem)) = split_ref_type(ty) {
        return is_mut || is_forbidden_const_type(elem);
    }
    if let [Token::Group(Delim::Bracket, inner)] = ty {
        return match inner.iter().position(|t| t.is_punct(';')) {
            Some(semi) => is_forbidden_const_type(&inner[..semi]),
            None => is_forbidden_const_type(inner),
        };
    }
    if let [Token::Group(Delim::Paren, inner)] = ty {
        return split_top_level_commas(inner)
            .into_iter()
            .any(is_forbidden_const_type);
    }
    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnaryOp {
    Neg,
    Not,
    Ref,
}

enum ConstExpr<'a> {
    Lit(LitKind),
    Unary(UnaryOp, Box<ConstExpr<'a>>),
    Binary(&'a [Token], Box<ConstExpr<'a>>, Box<ConstExpr<'a>>),
    Cast(Box<ConstExpr<'a>>, &'a [Token]),
    Paren(Box<ConstExpr<'a>>),
    Tuple(Vec<ConstExpr<'a>>),
    Array(Vec<ConstExpr<'a>>),
    Repeat(Box<ConstExpr<'a>>, &'a [Token]),
    Path(&'a [Token]),
    Concat,
    Struct {
        path: &'a [Token],
        fields: Vec<(&'a str, Option<ConstExpr<'a>>)>,
        rest: Option<Box<ConstExpr<'a>>>,
    },
    Call(&'a [Token], Vec<ConstExpr<'a>>),
    MethodCall {
        receiver: Box<ConstExpr<'a>>,
        name: &'a str,
        turbofish: &'a [Token],
        args: Vec<ConstExpr<'a>>,
    },
}

fn normalized_lit_token(kind: &LitKind) -> Token {
    let raw = match kind {
        LitKind::Int(suf) => format!("0{suf}"),
        LitKind::Float(suf) => format!("0.0{suf}"),
        LitKind::Str => "\"\"".to_owned(),
        LitKind::ByteStr => "b\"\"".to_owned(),
        LitKind::CStr => "c\"\"".to_owned(),
        LitKind::Byte => "b'\\0'".to_owned(),
        LitKind::Char => "'_'".to_owned(),
        LitKind::Bool => "false".to_owned(),
    };
    Token::Lit {
        kind: kind.clone(),
        raw,
    }
}

fn emit_scrubbed(expr: &ConstExpr<'_>, out: &mut Vec<Token>) {
    match expr {
        ConstExpr::Lit(kind) => out.push(normalized_lit_token(kind)),
        ConstExpr::Unary(UnaryOp::Neg, inner)
            if matches!(inner.as_ref(), ConstExpr::Lit(LitKind::Int(_) | LitKind::Float(_))) =>
        {
            if let ConstExpr::Lit(kind) = inner.as_ref() {
                out.push(normalized_lit_token(kind));
            }
        }
        ConstExpr::Unary(op, inner) => {
            let ch = match op {
                UnaryOp::Neg => '-',
                UnaryOp::Not => '!',
                UnaryOp::Ref => '&',
            };
            out.push(Token::Punct(ch, false));
            emit_scrubbed(inner, out);
        }
        ConstExpr::Binary(op, left, right) => {
            emit_scrubbed(left, out);
            out.extend_from_slice(op);
            emit_scrubbed(right, out);
        }
        ConstExpr::Cast(inner, ty) => {
            emit_scrubbed(inner, out);
            out.push(Token::Ident("as".to_owned()));
            out.extend_from_slice(ty);
        }
        ConstExpr::Paren(inner) => {
            let mut buf = Vec::new();
            emit_scrubbed(inner, &mut buf);
            out.push(Token::Group(Delim::Paren, buf));
        }
        ConstExpr::Tuple(elems) => {
            let mut buf = Vec::new();
            for (idx, e) in elems.iter().enumerate() {
                if idx > 0 {
                    buf.push(Token::Punct(',', false));
                }
                emit_scrubbed(e, &mut buf);
            }
            if elems.len() == 1 {
                buf.push(Token::Punct(',', false));
            }
            out.push(Token::Group(Delim::Paren, buf));
        }
        ConstExpr::Array(elems) => {
            let mut buf = Vec::new();
            for (idx, e) in elems.iter().enumerate() {
                if idx > 0 {
                    buf.push(Token::Punct(',', false));
                }
                emit_scrubbed(e, &mut buf);
            }
            out.push(Token::Group(Delim::Bracket, buf));
        }
        ConstExpr::Repeat(elem, len_toks) => {
            // Keep the repeat length exact because it determines the array type/layout.
            let mut buf = Vec::new();
            emit_scrubbed(elem, &mut buf);
            buf.push(Token::Punct(';', false));
            buf.extend_from_slice(len_toks);
            out.push(Token::Group(Delim::Bracket, buf));
        }
        ConstExpr::Path(path) => out.extend_from_slice(path),
        ConstExpr::Concat => {
            out.push(Token::Ident("concat".to_owned()));
            out.push(Token::Punct('!', false));
            out.push(Token::Group(
                Delim::Paren,
                vec![Token::Lit {
                    kind: LitKind::Str,
                    raw: "\"\"".to_owned(),
                }],
            ));
        }
        ConstExpr::Struct { path, fields, rest } => {
            out.extend_from_slice(path);
            let mut buf = Vec::new();
            for (idx, (name, val)) in fields.iter().enumerate() {
                if idx > 0 {
                    buf.push(Token::Punct(',', false));
                }
                buf.push(Token::Ident((*name).to_owned()));
                if let Some(expr) = val {
                    buf.push(Token::Punct(':', false));
                    emit_scrubbed(expr, &mut buf);
                }
            }
            if let Some(rest_expr) = rest {
                if !fields.is_empty() {
                    buf.push(Token::Punct(',', false));
                }
                buf.push(Token::Punct('.', true));
                buf.push(Token::Punct('.', false));
                emit_scrubbed(rest_expr, &mut buf);
            }
            out.push(Token::Group(Delim::Brace, buf));
        }
        ConstExpr::Call(callee, args) => {
            out.extend_from_slice(callee);
            let mut buf = Vec::new();
            for (idx, arg) in args.iter().enumerate() {
                if idx > 0 {
                    buf.push(Token::Punct(',', false));
                }
                emit_scrubbed(arg, &mut buf);
            }
            out.push(Token::Group(Delim::Paren, buf));
        }
        ConstExpr::MethodCall {
            receiver,
            name,
            turbofish,
            args,
        } => {
            emit_scrubbed(receiver, out);
            out.push(Token::Punct('.', false));
            out.push(Token::Ident((*name).to_owned()));
            out.extend_from_slice(turbofish);
            let mut buf = Vec::new();
            for (idx, arg) in args.iter().enumerate() {
                if idx > 0 {
                    buf.push(Token::Punct(',', false));
                }
                emit_scrubbed(arg, &mut buf);
            }
            out.push(Token::Group(Delim::Paren, buf));
        }
    }
}

pub(crate) fn is_pure_const_expr(tokens: &[Token], allow_constructors: bool) -> bool {
    parse_full(tokens, allow_constructors).is_some()
}

pub(crate) fn scrub_constructor_expr(tokens: &[Token]) -> Option<Vec<Token>> {
    let expr = parse_full(tokens, true)?;
    let mut out = Vec::with_capacity(tokens.len());
    emit_scrubbed(&expr, &mut out);
    Some(out)
}

fn parse_full(tokens: &[Token], allow_constructors: bool) -> Option<ConstExpr<'_>> {
    let mut p = ExprParser {
        tokens,
        pos: 0,
        allow_constructors,
    };
    let expr = p.parse_bp(1)?;
    (p.pos == tokens.len()).then_some(expr)
}

struct ExprParser<'a> {
    tokens: &'a [Token],
    pos: usize,
    allow_constructors: bool,
}

impl<'a> ExprParser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn peek_binop(&self) -> Option<(u8, usize)> {
        let t = self.tokens;
        let i = self.pos;
        if is_exact_punct_pair(t, i, '|', '|') {
            return Some((1, 2));
        }
        if is_exact_punct_pair(t, i, '&', '&') {
            return Some((2, 2));
        }
        if is_exact_punct_pair(t, i, '=', '=')
            || is_exact_punct_pair(t, i, '!', '=')
            || is_exact_punct_pair(t, i, '<', '=')
            || is_exact_punct_pair(t, i, '>', '=')
        {
            return Some((3, 2));
        }
        if is_standalone_punct(t, i, '<') || is_standalone_punct(t, i, '>') {
            return Some((3, 1));
        }
        if is_standalone_punct(t, i, '|') {
            return Some((4, 1));
        }
        if is_standalone_punct(t, i, '^') {
            return Some((5, 1));
        }
        if is_standalone_punct(t, i, '&') {
            return Some((6, 1));
        }
        if is_exact_punct_pair(t, i, '<', '<') || is_exact_punct_pair(t, i, '>', '>') {
            return Some((7, 2));
        }
        if is_standalone_punct(t, i, '+') || is_standalone_punct(t, i, '-') {
            return Some((8, 1));
        }
        if is_standalone_punct(t, i, '*')
            || is_standalone_punct(t, i, '/')
            || is_standalone_punct(t, i, '%')
        {
            return Some((9, 1));
        }
        None
    }

    fn parse_bp(&mut self, min_bp: u8) -> Option<ConstExpr<'a>> {
        let mut lhs = self.parse_unary()?;
        loop {
            if min_bp <= 10 && self.peek().is_some_and(|t| t.is_ident("as")) {
                self.pos += 1;
                let ty_start = self.pos;
                while self.pos < self.tokens.len()
                    && !self.tokens[self.pos].is_ident("as")
                    && self.peek_binop().is_none()
                    && !self.tokens[self.pos].is_punct(',')
                    && !self.tokens[self.pos].is_punct(';')
                {
                    self.pos += 1;
                }
                let ty = &self.tokens[ty_start..self.pos];
                if !is_primitive_type(ty) {
                    return None;
                }
                lhs = ConstExpr::Cast(Box::new(lhs), ty);
                continue;
            }
            let Some((prec, len)) = self.peek_binop() else {
                break;
            };
            if prec < min_bp {
                break;
            }
            let op = &self.tokens[self.pos..self.pos + len];
            self.pos += len;
            let rhs = self.parse_bp(prec + 1)?;
            lhs = ConstExpr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<ConstExpr<'a>> {
        if let Some(Token::Punct(ch, joint)) = self.peek() {
            match (*ch, *joint) {
                ('-', false) => {
                    self.pos += 1;
                    return Some(ConstExpr::Unary(UnaryOp::Neg, Box::new(self.parse_unary()?)));
                }
                ('!', false) => {
                    self.pos += 1;
                    return Some(ConstExpr::Unary(UnaryOp::Not, Box::new(self.parse_unary()?)));
                }
                ('&', false | true) if !is_punct_pair(self.tokens, self.pos, '&', '=') => {
                    self.pos += 1;
                    if self.peek().is_some_and(|t| t.is_ident("mut") || t.is_ident("raw")) {
                        return None;
                    }
                    return Some(ConstExpr::Unary(UnaryOp::Ref, Box::new(self.parse_unary()?)));
                }
                _ => {}
            }
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Option<ConstExpr<'a>> {
        let mut expr = self.parse_primary()?;
        while self.allow_constructors && is_standalone_punct(self.tokens, self.pos, '.') {
            self.pos += 1;
            let Token::Ident(name) = self.peek()? else {
                return None;
            };
            self.pos += 1;
            let tf_start = self.pos;
            if is_punct_pair(self.tokens, self.pos, ':', ':')
                && self.tokens.get(self.pos + 2).is_some_and(|t| t.is_punct('<'))
            {
                self.pos = skip_angles(self.tokens, self.pos + 2)?;
            }
            let turbofish = &self.tokens[tf_start..self.pos];
            let Token::Group(Delim::Paren, arg_toks) = self.peek()? else {
                return None;
            };
            self.pos += 1;
            let args = parse_expr_list(arg_toks, true)?;
            expr = ConstExpr::MethodCall {
                receiver: Box::new(expr),
                name: name.as_str(),
                turbofish,
                args,
            };
        }
        Some(expr)
    }

    fn parse_primary(&mut self) -> Option<ConstExpr<'a>> {
        let allow = self.allow_constructors;
        match self.peek()? {
            Token::Lit { kind, .. } => {
                self.pos += 1;
                Some(ConstExpr::Lit(kind.clone()))
            }
            Token::Group(Delim::Paren, inner) => {
                self.pos += 1;
                if inner.is_empty() {
                    return Some(ConstExpr::Tuple(Vec::new()));
                }
                if has_top_level_punct(inner, ',') {
                    Some(ConstExpr::Tuple(parse_expr_list(inner, allow)?))
                } else {
                    Some(ConstExpr::Paren(Box::new(parse_full(inner, allow)?)))
                }
            }
            Token::Group(Delim::Bracket, inner) => {
                self.pos += 1;
                if let Some(semi) = inner.iter().position(|t| t.is_punct(';')) {
                    let elem = parse_full(&inner[..semi], allow)?;
                    let len_toks = &inner[semi + 1..];
                    parse_full(len_toks, false)?;
                    Some(ConstExpr::Repeat(Box::new(elem), len_toks))
                } else {
                    Some(ConstExpr::Array(parse_expr_list(inner, allow)?))
                }
            }
            Token::Ident(name) if name == "concat" => {
                if is_standalone_punct(self.tokens, self.pos + 1, '!')
                    && let Some(Token::Group(_, inner)) = self.tokens.get(self.pos + 2)
                {
                    let all_lits = split_top_level_commas(inner)
                        .into_iter()
                        .all(|part| matches!(part, [Token::Lit { .. }]));
                    if !all_lits {
                        return None;
                    }
                    self.pos += 3;
                    return Some(ConstExpr::Concat);
                }
                self.parse_path_or_ctor()
            }
            Token::Ident(_) => self.parse_path_or_ctor(),
            Token::Punct(':', true) if is_exact_punct_pair(self.tokens, self.pos, ':', ':') => {
                self.parse_path_or_ctor()
            }
            _ => None,
        }
    }

    fn parse_path_or_ctor(&mut self) -> Option<ConstExpr<'a>> {
        let start = self.pos;
        if is_exact_punct_pair(self.tokens, self.pos, ':', ':') {
            self.pos += 2;
        }
        let mut had_args = false;
        let Token::Ident(first) = self.peek()? else {
            return None;
        };
        if matches!(
            first.as_str(),
            "if" | "match" | "loop" | "while" | "for" | "return" | "break" | "continue"
                | "async" | "unsafe" | "const" | "let" | "move" | "ref" | "mut"
        ) {
            return None;
        }
        self.pos += 1;
        loop {
            if !is_exact_punct_pair(self.tokens, self.pos, ':', ':') {
                break;
            }
            if self.tokens.get(self.pos + 2).is_some_and(|t| t.is_punct('<')) {
                self.pos = skip_angles(self.tokens, self.pos + 2)?;
                had_args = true;
                continue;
            }
            let Token::Ident(_) = self.tokens.get(self.pos + 2)? else {
                return None;
            };
            self.pos += 3;
        }
        let path = &self.tokens[start..self.pos];
        if self.allow_constructors {
            if let Some(Token::Group(Delim::Paren, arg_toks)) = self.peek() {
                self.pos += 1;
                return Some(ConstExpr::Call(path, parse_expr_list(arg_toks, true)?));
            }
            if let Some(Token::Group(Delim::Brace, body)) = self.peek() {
                self.pos += 1;
                return parse_struct_fields(path, body);
            }
        }
        if had_args {
            return None;
        }
        Some(ConstExpr::Path(path))
    }
}

fn parse_expr_list(tokens: &[Token], allow_constructors: bool) -> Option<Vec<ConstExpr<'_>>> {
    let mut out = Vec::new();
    for part in split_top_level_commas(tokens) {
        if part.is_empty() {
            return None;
        }
        out.push(parse_full(part, allow_constructors)?);
    }
    Some(out)
}

fn parse_struct_fields<'a>(path: &'a [Token], body: &'a [Token]) -> Option<ConstExpr<'a>> {
    let mut fields = Vec::new();
    let mut rest = None;
    let parts = split_top_level_commas(body);
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            return None;
        }
        if is_exact_punct_pair(part, 0, '.', '.') {
            if idx + 1 != parts.len() {
                return None;
            }
            rest = Some(Box::new(parse_full(&part[2..], true)?));
            continue;
        }
        let Token::Ident(name) = part.first()? else {
            return None;
        };
        if part.len() == 1 {
            fields.push((name.as_str(), None));
        } else if is_standalone_punct(part, 1, ':') {
            fields.push((name.as_str(), Some(parse_full(&part[2..], true)?)));
        } else {
            return None;
        }
    }
    Some(ConstExpr::Struct { path, fields, rest })
}

/// Updates an angle-bracket nesting counter while skipping comparison/arrow pairs (`<=`, `>=`,
/// `->`, `=>`).
pub(crate) fn step_angle_depth(tokens: &[Token], i: usize, depth: &mut usize) {
    if tokens[i].is_punct('<') {
        let prev_cmp = i > 0 && matches!(tokens[i - 1], Token::Punct('=' | '!', true));
        let next_eq = is_punct_pair(tokens, i, '<', '=');
        if !prev_cmp && !next_eq {
            *depth += 1;
        }
    } else if tokens[i].is_punct('>') {
        let prev_arrow = i > 0 && matches!(tokens[i - 1], Token::Punct('-' | '=', true));
        let next_eq = is_punct_pair(tokens, i, '>', '=');
        if !prev_arrow && !next_eq {
            *depth = depth.saturating_sub(1);
        }
    }
}

pub(crate) fn skip_angles(tokens: &[Token], start: usize) -> Option<usize> {
    if !tokens.get(start).is_some_and(|t| t.is_punct('<')) {
        return None;
    }
    let mut i = start;
    let mut depth = 0usize;
    while i < tokens.len() {
        let was_open = depth > 0;
        step_angle_depth(tokens, i, &mut depth);
        if was_open && depth == 0 {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}