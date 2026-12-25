//! Type classification and pure `const` initializer parsing/literal-scrubbing for `guard`.

use super::lex::{
    Delim, LitKind, Token, is_exact_punct_pair, is_punct_pair, is_single_punct,
    is_standalone_punct,
};

const CONST_GENERIC_SCALARS: &[&str] = &[
    "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
    "bool", "char",
];

/// Maximum AST height and nesting depth accepted by `guard::expr`. Expressions past this cap
/// fall back conservatively to non-scrubbed contracts instead of risking stack overflow.
pub(crate) const MAX_PARSE_DEPTH: u32 = 128;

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
    is_value_type_depth(ty, 0)
}

fn is_value_type_depth(ty: &[Token], depth: u32) -> bool {
    if depth >= MAX_PARSE_DEPTH {
        return false;
    }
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
                Some(semi) => is_value_type_depth(&inner[..semi], depth + 1),
                None => is_value_type_depth(inner, depth + 1),
            };
        }
        return false;
    }
    if let [Token::Group(Delim::Bracket, inner)] = ty {
        return inner
            .iter()
            .position(|t| t.is_punct(';'))
            .is_some_and(|semi| is_value_type_depth(&inner[..semi], depth + 1));
    }
    if let [Token::Group(Delim::Paren, inner)] = ty {
        return split_top_level_commas(inner)
            .into_iter()
            .all(|part| is_value_type_depth(part, depth + 1));
    }
    false
}

pub(crate) fn is_forbidden_const_type(ty: &[Token]) -> bool {
    is_forbidden_const_type_depth(ty, 0)
}

fn is_forbidden_const_type_depth(mut ty: &[Token], mut depth: u32) -> bool {
    let mut check_plus = true;
    loop {
        if depth >= MAX_PARSE_DEPTH {
            return true;
        }
        let unwrapped = unwrap_paren(ty);
        if !std::ptr::eq(unwrapped.as_ptr(), ty.as_ptr()) {
            check_plus = true;
            ty = unwrapped;
        }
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
        if check_plus && has_top_level_punct(ty, '+') {
            return true;
        }
        if let Some((_, is_mut, elem)) = split_ref_type(ty) {
            if is_mut {
                return true;
            }
            ty = elem;
            check_plus = false;
            depth += 1;
            continue;
        }
        if let [Token::Group(Delim::Bracket, inner)] = ty {
            return match inner.iter().position(|t| t.is_punct(';')) {
                Some(semi) => is_forbidden_const_type_depth(&inner[..semi], depth + 1),
                None => is_forbidden_const_type_depth(inner, depth + 1),
            };
        }
        if let [Token::Group(Delim::Paren, inner)] = ty {
            return split_top_level_commas(inner)
                .into_iter()
                .any(|part| is_forbidden_const_type_depth(part, depth + 1));
        }
        return false;
    }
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
    parse_full_depth(tokens, allow_constructors, 0).map(|(expr, _)| expr)
}

fn parse_full_depth(
    tokens: &[Token],
    allow_constructors: bool,
    depth: u32,
) -> Option<(ConstExpr<'_>, u32)> {
    if depth >= MAX_PARSE_DEPTH {
        return None;
    }
    let mut p = ExprParser {
        tokens,
        pos: 0,
        allow_constructors,
        depth,
    };
    let (expr, height) = p.parse_bp(1)?;
    (p.pos == tokens.len()).then_some((expr, height))
}

struct ExprParser<'a> {
    tokens: &'a [Token],
    pos: usize,
    allow_constructors: bool,
    depth: u32,
}

impl<'a> ExprParser<'a> {
    fn check_height(&self, height: u32) -> Option<()> {
        (self.depth.saturating_add(height) <= MAX_PARSE_DEPTH).then_some(())
    }

    fn wrap_height(&self, expr: ConstExpr<'a>, child_h: u32) -> Option<(ConstExpr<'a>, u32)> {
        let height = child_h.saturating_add(1);
        self.check_height(height)?;
        Some((expr, height))
    }

    fn child_depth(&self) -> u32 {
        self.depth.saturating_add(1)
    }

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

    fn parse_bp(&mut self, min_bp: u8) -> Option<(ConstExpr<'a>, u32)> {
        let (mut lhs, mut lhs_h) = self.parse_unary()?;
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
                lhs_h = lhs_h.saturating_add(1);
                self.check_height(lhs_h)?;
                lhs = ConstExpr::Cast(Box::new(lhs), ty);
                continue;
            }
            let Some((prec, len)) = self.peek_binop() else {
                break;
            };
            if prec < min_bp {
                break;
            }
            self.check_height(lhs_h.saturating_add(1))?;
            let op = &self.tokens[self.pos..self.pos + len];
            self.pos += len;
            let saved_depth = self.depth;
            self.depth = saved_depth.saturating_add(1);
            let rhs_res = self.parse_bp(prec + 1);
            self.depth = saved_depth;
            let (rhs, rhs_h) = rhs_res?;
            lhs_h = lhs_h.max(rhs_h).saturating_add(1);
            self.check_height(lhs_h)?;
            lhs = ConstExpr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Some((lhs, lhs_h))
    }

    fn parse_unary(&mut self) -> Option<(ConstExpr<'a>, u32)> {
        let mut ops = Vec::new();
        while let Some(Token::Punct(ch, joint)) = self.peek() {
            let op = match (*ch, *joint) {
                ('-', false) => UnaryOp::Neg,
                ('!', false) => UnaryOp::Not,
                ('&', false | true) if !is_punct_pair(self.tokens, self.pos, '&', '=') => {
                    let next = self.tokens.get(self.pos + 1);
                    if next.is_some_and(|t| t.is_ident("mut") || t.is_ident("raw")) {
                        return None;
                    }
                    UnaryOp::Ref
                }
                _ => break,
            };
            if self.depth.saturating_add(ops.len() as u32) >= MAX_PARSE_DEPTH {
                return None;
            }
            self.pos += 1;
            ops.push(op);
        }
        let saved_depth = self.depth;
        self.depth = saved_depth.saturating_add(ops.len() as u32);
        let res = self.parse_postfix();
        self.depth = saved_depth;
        let (mut expr, mut height) = res?;
        for op in ops.into_iter().rev() {
            height = height.saturating_add(1);
            self.check_height(height)?;
            expr = ConstExpr::Unary(op, Box::new(expr));
        }
        Some((expr, height))
    }

    fn parse_postfix(&mut self) -> Option<(ConstExpr<'a>, u32)> {
        let (mut expr, mut height) = self.parse_primary()?;
        while self.allow_constructors && is_standalone_punct(self.tokens, self.pos, '.') {
            self.check_height(height.saturating_add(1))?;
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
            let (args, args_h) = parse_expr_list_depth(arg_toks, true, self.child_depth())?;
            height = height.max(args_h).saturating_add(1);
            self.check_height(height)?;
            expr = ConstExpr::MethodCall {
                receiver: Box::new(expr),
                name: name.as_str(),
                turbofish,
                args,
            };
        }
        Some((expr, height))
    }

    fn parse_primary(&mut self) -> Option<(ConstExpr<'a>, u32)> {
        let allow = self.allow_constructors;
        match self.peek()? {
            Token::Lit { kind, .. } => {
                self.pos += 1;
                self.wrap_height(ConstExpr::Lit(kind.clone()), 0)
            }
            Token::Group(Delim::Paren, inner) => {
                self.pos += 1;
                if inner.is_empty() {
                    return self.wrap_height(ConstExpr::Tuple(Vec::new()), 0);
                }
                if has_top_level_punct(inner, ',') {
                    let (elems, max_h) = parse_expr_list_depth(inner, allow, self.child_depth())?;
                    self.wrap_height(ConstExpr::Tuple(elems), max_h)
                } else {
                    let (inner_expr, inner_h) =
                        parse_full_depth(inner, allow, self.child_depth())?;
                    self.wrap_height(ConstExpr::Paren(Box::new(inner_expr)), inner_h)
                }
            }
            Token::Group(Delim::Bracket, inner) => {
                self.pos += 1;
                if let Some(semi) = inner.iter().position(|t| t.is_punct(';')) {
                    let child_depth = self.child_depth();
                    let (elem, elem_h) = parse_full_depth(&inner[..semi], allow, child_depth)?;
                    let len_toks = &inner[semi + 1..];
                    parse_full_depth(len_toks, false, child_depth)?;
                    self.wrap_height(ConstExpr::Repeat(Box::new(elem), len_toks), elem_h)
                } else {
                    let (elems, max_h) = parse_expr_list_depth(inner, allow, self.child_depth())?;
                    self.wrap_height(ConstExpr::Array(elems), max_h)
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
                    return self.wrap_height(ConstExpr::Concat, 0);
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

    fn parse_path_or_ctor(&mut self) -> Option<(ConstExpr<'a>, u32)> {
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
                let (args, max_h) = parse_expr_list_depth(arg_toks, true, self.child_depth())?;
                return self.wrap_height(ConstExpr::Call(path, args), max_h);
            }
            if let Some(Token::Group(Delim::Brace, body)) = self.peek() {
                self.pos += 1;
                let (expr, max_h) = parse_struct_fields_depth(path, body, self.child_depth())?;
                return self.wrap_height(expr, max_h);
            }
        }
        if had_args {
            return None;
        }
        self.wrap_height(ConstExpr::Path(path), 0)
    }
}

fn parse_expr_list_depth(
    tokens: &[Token],
    allow_constructors: bool,
    depth: u32,
) -> Option<(Vec<ConstExpr<'_>>, u32)> {
    let mut out = Vec::new();
    let mut max_h = 0u32;
    for part in split_top_level_commas(tokens) {
        if part.is_empty() {
            return None;
        }
        let (expr, h) = parse_full_depth(part, allow_constructors, depth)?;
        max_h = max_h.max(h);
        out.push(expr);
    }
    Some((out, max_h))
}

fn parse_struct_fields_depth<'a>(
    path: &'a [Token],
    body: &'a [Token],
    child_depth: u32,
) -> Option<(ConstExpr<'a>, u32)> {
    let mut fields = Vec::new();
    let mut rest = None;
    let mut max_h = 0u32;
    let parts = split_top_level_commas(body);
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            return None;
        }
        if is_exact_punct_pair(part, 0, '.', '.') {
            if idx + 1 != parts.len() {
                return None;
            }
            let (expr, h) = parse_full_depth(&part[2..], true, child_depth)?;
            max_h = max_h.max(h);
            rest = Some(Box::new(expr));
            continue;
        }
        let Token::Ident(name) = part.first()? else {
            return None;
        };
        if part.len() == 1 {
            fields.push((name.as_str(), None));
        } else if is_standalone_punct(part, 1, ':') {
            let (expr, h) = parse_full_depth(&part[2..], true, child_depth)?;
            max_h = max_h.max(h);
            fields.push((name.as_str(), Some(expr)));
        } else {
            return None;
        }
    }
    Some((ConstExpr::Struct { path, fields, rest }, max_h))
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