//! Attribute and `async fn` signature parsing and validation for `#[rune::split]`.

use crate::tokens::{Delim, MacroError, SpanId, Tok, parse_str_lit};

const ATTR_SYNTAX_ERR: &str = "expected `#[rune::split]`, `#[rune::split(\"logical_chunk\")]`, or `#[rune::split(\"logical_chunk\", symbol = \"name\")]`";

struct SplitAttrArgs {
    logical_name: Option<(String, SpanId)>,
    symbol: Option<(String, SpanId)>,
}

pub(crate) struct ParsedFn<'a> {
    pub(crate) attrs: &'a [Tok],
    pub(crate) vis: &'a [Tok],
    const_span: Option<SpanId>,
    async_span: Option<SpanId>,
    unsafe_span: Option<SpanId>,
    extern_span: Option<SpanId>,
    fn_span: SpanId,
    pub(crate) ident: &'a str,
    pub(crate) ident_span: SpanId,
    generics_span: Option<SpanId>,
    pub(crate) params: &'a [Tok],
    pub(crate) params_span: SpanId,
    pub(crate) ret_ty: Option<&'a [Tok]>,
    where_span: Option<SpanId>,
    pub(crate) block: &'a Tok,
}

fn expect_str_lit(tok: &Tok) -> Option<(String, SpanId)> {
    match tok {
        Tok::Lit(raw, span) => parse_str_lit(raw).map(|v| (v, *span)),
        Tok::Str(value, span) => Some((value.clone(), *span)),
        _ => None,
    }
}

pub(crate) fn is_single_punct(toks: &[Tok], idx: usize, ch: char) -> bool {
    let Some(Tok::Punct(c, joint, _)) = toks.get(idx) else {
        return false;
    };
    if *c != ch {
        return false;
    }
    let prev = if idx > 0 {
        match toks[idx - 1] {
            Tok::Punct(p, true, _) => Some(p),
            _ => None,
        }
    } else {
        None
    };
    let next = if *joint {
        match toks.get(idx + 1) {
            Some(Tok::Punct(n, _, _)) => Some(*n),
            _ => None,
        }
    } else {
        None
    };
    match ch {
        ':' => prev != Some(':') && next != Some(':'),
        '=' => {
            !matches!(
                prev,
                Some('=' | '!' | '<' | '>' | '+' | '-' | '*' | '/' | '%' | '^' | '&' | '|' | '.')
            ) && !matches!(next, Some('=' | '>'))
        }
        ',' => true,
        _ => prev != Some(ch) && next != Some(ch),
    }
}

fn parse_split_attr_args(attr: &[Tok]) -> Result<SplitAttrArgs, MacroError> {
    let mut logical_name = None;
    let mut symbol = None;
    let mut i = 0;

    if attr.is_empty() {
        return Ok(SplitAttrArgs {
            logical_name,
            symbol,
        });
    }

    if let Some(lit) = expect_str_lit(&attr[i]) {
        logical_name = Some(lit);
        i += 1;
        if i == attr.len() {
            return Ok(SplitAttrArgs {
                logical_name,
                symbol,
            });
        }
        if !attr[i].is_punct(',') {
            return Err(MacroError::new(attr[i].span(), "expected `,`"));
        }
        i += 1;
    }

    while i < attr.len() {
        let (key, key_span) = match &attr[i] {
            Tok::Ident(name, span) => (name.as_str(), *span),
            other => return Err(MacroError::new(other.span(), ATTR_SYNTAX_ERR)),
        };
        if key != "symbol" {
            return Err(MacroError::new(
                key_span,
                "unknown `#[rune::split]` option; only `symbol = \"...\"` is supported",
            ));
        }
        i += 1;
        if i >= attr.len() || !is_single_punct(attr, i, '=') {
            let span = attr.get(i).map_or(key_span, Tok::span);
            return Err(MacroError::new(span, "expected `=` after `symbol`"));
        }
        i += 1;
        let Some(val_tok) = attr.get(i) else {
            return Err(MacroError::new(key_span, "expected string literal"));
        };
        let Some((val, val_span)) = expect_str_lit(val_tok) else {
            return Err(MacroError::new(val_tok.span(), "expected string literal"));
        };
        if symbol.is_some() {
            return Err(MacroError::new(
                val_span,
                "duplicate `symbol` option in `#[rune::split]`",
            ));
        }
        symbol = Some((val, val_span));
        i += 1;
        if i < attr.len() {
            if !attr[i].is_punct(',') {
                return Err(MacroError::new(attr[i].span(), "expected `,`"));
            }
            i += 1;
        }
    }

    Ok(SplitAttrArgs {
        logical_name,
        symbol,
    })
}

fn validate_attr_str(value: String, span: SpanId, label: &str) -> Result<String, MacroError> {
    if value.is_empty() {
        return Err(MacroError::new(
            span,
            format!("#[rune::split] {label} cannot be empty"),
        ));
    }
    if value
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(MacroError::new(
            span,
            format!("#[rune::split] {label} cannot contain whitespace or control characters"),
        ));
    }
    Ok(value)
}

pub(crate) fn parse_split_attr(
    attr: &[Tok],
    fn_ident: &str,
) -> Result<(String, Option<String>), MacroError> {
    let parsed = parse_split_attr_args(attr)?;
    let logical_name = match parsed.logical_name {
        Some((val, span)) => validate_attr_str(val, span, "logical chunk name")?,
        None => fn_ident.to_owned(),
    };
    let symbol_override = match parsed.symbol {
        Some((val, span)) => Some(validate_attr_str(val, span, "symbol name")?),
        None => None,
    };
    Ok((logical_name, symbol_override))
}

pub(crate) fn skip_outer_attrs(tokens: &[Tok], mut i: usize) -> Result<usize, MacroError> {
    while let Some(Tok::Punct('#', _, hash_span)) = tokens.get(i) {
        match tokens.get(i + 1) {
            Some(Tok::Group(Delim::Bracket, _, _)) => i += 2,
            _ => {
                return Err(MacroError::new(
                    *hash_span,
                    "expected outer attribute `#[...]`",
                ));
            }
        }
    }
    Ok(i)
}

pub(crate) fn parse_item_fn(item: &[Tok]) -> Result<ParsedFn<'_>, MacroError> {
    let mut i = skip_outer_attrs(item, 0)?;
    let attrs = &item[..i];

    let vis_start = i;
    if item.get(i).is_some_and(|t| t.is_ident("pub")) {
        i += 1;
        if matches!(item.get(i), Some(Tok::Group(Delim::Paren, _, _))) {
            i += 1;
        }
    }
    let vis = &item[vis_start..i];

    let mut const_span = None;
    let mut async_span = None;
    let mut unsafe_span = None;
    let mut extern_span = None;
    while let Some(Tok::Ident(kw, span)) = item.get(i) {
        match kw.as_str() {
            "const" if const_span.is_none() => {
                const_span = Some(*span);
                i += 1;
            }
            "async" if async_span.is_none() => {
                async_span = Some(*span);
                i += 1;
            }
            "unsafe" if unsafe_span.is_none() => {
                unsafe_span = Some(*span);
                i += 1;
            }
            "extern" if extern_span.is_none() => {
                extern_span = Some(*span);
                i += 1;
                if item.get(i).is_some_and(|t| expect_str_lit(t).is_some()) {
                    i += 1;
                }
            }
            _ => break,
        }
    }

    let fn_span = match item.get(i) {
        Some(Tok::Ident(kw, span)) if kw == "fn" => *span,
        other => {
            return Err(MacroError::new(
                other.map_or(SpanId::default(), Tok::span),
                "#[rune::split] can only be applied to a function item",
            ));
        }
    };
    i += 1;

    let (ident, ident_span) = match item.get(i) {
        Some(Tok::Ident(name, span)) => (name.as_str(), *span),
        other => {
            return Err(MacroError::new(
                other.map_or(fn_span, Tok::span),
                "expected function name",
            ));
        }
    };
    i += 1;

    let mut generics_span = None;
    if let Some(Tok::Punct('<', _, lt_span)) = item.get(i) {
        let start = i;
        let mut depth = 0usize;
        while i < item.len() {
            if item[i].is_punct('<') {
                depth += 1;
            } else if item[i].is_punct('>') {
                let prev_arrow = i > 0
                    && matches!(item[i - 1], Tok::Punct('-', true, _) | Tok::Punct('=', true, _));
                if !prev_arrow {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
            }
            i += 1;
        }
        if depth != 0 {
            return Err(MacroError::new(*lt_span, "unclosed generic parameter list"));
        }
        if i > start + 2 {
            generics_span = Some(*lt_span);
        }
    }

    let (params, params_span) = match item.get(i) {
        Some(Tok::Group(Delim::Paren, inner, span)) => (inner.as_slice(), *span),
        other => {
            return Err(MacroError::new(
                other.map_or(ident_span, Tok::span),
                "expected function parameter list `(...)`",
            ));
        }
    };
    i += 1;

    let mut ret_ty = None;
    if matches!(item.get(i), Some(Tok::Punct('-', true, _)))
        && matches!(item.get(i + 1), Some(Tok::Punct('>', _, _)))
        && !matches!(item.get(i + 1), Some(Tok::Punct('>', true, _)) if matches!(item.get(i + 2), Some(Tok::Punct('>' | '=', _, _))))
    {
        i += 2;
        let ret_start = i;
        let mut angle_depth = 0usize;
        while i < item.len() {
            if angle_depth == 0
                && (item[i].is_ident("where") || matches!(item[i], Tok::Group(Delim::Brace, _, _)))
            {
                break;
            }
            step_angle_depth(item, i, &mut angle_depth);
            i += 1;
        }
        if angle_depth != 0 {
            return Err(MacroError::new(params_span, "unclosed `<` in return type"));
        }
        if i == ret_start {
            return Err(MacroError::new(params_span, "expected return type after `->`"));
        }
        ret_ty = Some(&item[ret_start..i]);
    }

    let mut where_span = None;
    if let Some(Tok::Ident(kw, span)) = item.get(i)
        && kw == "where"
    {
        where_span = Some(*span);
        i += 1;
        let mut angle_depth = 0usize;
        while i < item.len() {
            if angle_depth == 0 && matches!(item[i], Tok::Group(Delim::Brace, _, _)) {
                break;
            }
            step_angle_depth(item, i, &mut angle_depth);
            i += 1;
        }
        if angle_depth != 0 {
            return Err(MacroError::new(*span, "unclosed `<` in `where` clause"));
        }
    }

    let block = match item.get(i) {
        Some(tok @ Tok::Group(Delim::Brace, _, _)) => tok,
        other => {
            return Err(MacroError::new(
                other.map_or(params_span, Tok::span),
                "expected function body `{ ... }`",
            ));
        }
    };
    if let Some(extra) = item.get(i + 1) {
        return Err(MacroError::new(
            extra.span(),
            "unexpected tokens after function body",
        ));
    }

    Ok(ParsedFn {
        attrs,
        vis,
        const_span,
        async_span,
        unsafe_span,
        extern_span,
        fn_span,
        ident,
        ident_span,
        generics_span,
        params,
        params_span,
        ret_ty,
        where_span,
        block,
    })
}

fn step_angle_depth(tokens: &[Tok], i: usize, depth: &mut usize) {
    if let Tok::Punct(ch, joint, _) = tokens[i] {
        let prev_joint = if i > 0 {
            match tokens[i - 1] {
                Tok::Punct(p, true, _) => Some(p),
                _ => None,
            }
        } else {
            None
        };
        let next_joint = if joint {
            match tokens.get(i + 1) {
                Some(Tok::Punct(n, _, _)) => Some(*n),
                _ => None,
            }
        } else {
            None
        };
        if ch == '<' && !matches!(prev_joint, Some('=' | '!')) && next_joint != Some('=') {
            *depth += 1;
        } else if ch == '>' && !matches!(prev_joint, Some('-' | '=')) && next_joint != Some('=') {
            *depth = depth.saturating_sub(1);
        }
    }
}

pub(crate) fn split_top_level_commas(tokens: &[Tok]) -> Vec<&[Tok]> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut angle_depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        if angle_depth == 0 && tok.is_punct(',') {
            parts.push(&tokens[start..idx]);
            start = idx + 1;
            continue;
        }
        step_angle_depth(tokens, idx, &mut angle_depth);
    }
    if start < tokens.len() {
        parts.push(&tokens[start..]);
    }
    parts
}

fn is_variadic(tokens: &[Tok]) -> Option<SpanId> {
    if tokens.len() == 3
        && matches!(tokens[0], Tok::Punct('.', true, _))
        && matches!(tokens[1], Tok::Punct('.', true, _))
        && matches!(tokens[2], Tok::Punct('.', _, _))
    {
        Some(tokens[0].span())
    } else {
        None
    }
}

pub(crate) fn is_self_receiver(tokens: &[Tok]) -> bool {
    let mut i = 0;
    if tokens.get(i).is_some_and(|t| t.is_punct('&')) {
        i += 1;
        if matches!(tokens.get(i), Some(Tok::Punct('\'', true, _)))
            && matches!(tokens.get(i + 1), Some(Tok::Ident(_, _)))
        {
            i += 2;
        }
        if tokens.get(i).is_some_and(|t| t.is_ident("mut")) {
            i += 1;
        }
        return i + 1 == tokens.len() && tokens[i].is_ident("self");
    }
    if tokens.get(i).is_some_and(|t| t.is_ident("mut")) {
        i += 1;
    }
    tokens.get(i).is_some_and(|t| t.is_ident("self"))
        && (i + 1 == tokens.len() || is_single_punct(tokens, i + 1, ':'))
}

fn find_variadic_param(params: &[Tok]) -> Option<SpanId> {
    for raw in split_top_level_commas(params) {
        let start = skip_outer_attrs(raw, 0).ok()?;
        let rest = &raw[start..];
        if let Some(span) = is_variadic(rest) {
            return Some(span);
        }
        if let Some(colon) = (0..rest.len()).find(|&idx| is_single_punct(rest, idx, ':'))
            && let Some(span) = is_variadic(&rest[colon + 1..])
        {
            return Some(span);
        }
    }
    None
}

pub(crate) fn validate_signature(func: &ParsedFn<'_>) -> Result<(), MacroError> {
    if func.async_span.is_none() {
        return Err(MacroError::new(
            func.fn_span,
            "#[rune::split] requires an `async fn`",
        ));
    }
    if let Some(span) = func.const_span {
        return Err(MacroError::new(
            span,
            "#[rune::split] cannot be used on a `const fn`",
        ));
    }
    if let Some(span) = func.unsafe_span {
        return Err(MacroError::new(
            span,
            "#[rune::split] does not support `unsafe fn`; keep unsafe blocks inside the body",
        ));
    }
    if let Some(span) = func.extern_span {
        return Err(MacroError::new(
            span,
            "#[rune::split] cannot be used on `extern` functions",
        ));
    }
    if let Some(span) = find_variadic_param(func.params) {
        return Err(MacroError::new(
            span,
            "#[rune::split] does not support variadic functions",
        ));
    }
    if let Some(span) = func.generics_span.or(func.where_span) {
        return Err(MacroError::new(
            span,
            "#[rune::split] does not support generic functions; use concrete parameter and return types",
        ));
    }
    Ok(())
}

pub(crate) fn find_impl_trait(tokens: &[Tok]) -> Option<SpanId> {
    for tok in tokens {
        match tok {
            Tok::Ident(name, span) if name == "impl" => return Some(*span),
            Tok::Group(_, inner, _) => {
                if let Some(span) = find_impl_trait(inner) {
                    return Some(span);
                }
            }
            _ => {}
        }
    }
    None
}
