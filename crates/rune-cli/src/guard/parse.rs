//! Item-level parsing for `guard`.

use std::collections::HashSet;

use super::GuardError;
use super::expr::{skip_angles, step_angle_depth};
use super::lex::{Delim, Token, collect_idents, is_exact_punct_pair, is_standalone_punct};

pub(crate) struct Attr<'a> {
    is_doc: bool,
    is_inert: bool,
    pub(crate) raw: &'a [Token],
}

fn is_inert_name(name: &str) -> bool {
    matches!(name, "doc" | "inline" | "cold" | "allow")
}

fn parse_attr_at(tokens: &[Token], i: usize, inner: bool) -> Result<Option<(Attr<'_>, usize)>, GuardError> {
    if !tokens.get(i).is_some_and(|t| t.is_punct('#')) {
        return Ok(None);
    }
    let bracket_idx = if inner {
        if !tokens.get(i + 1).is_some_and(|t| t.is_punct('!')) {
            return Ok(None);
        }
        i + 2
    } else {
        i + 1
    };
    let Some(Token::Group(Delim::Bracket, contents)) = tokens.get(bracket_idx) else {
        return Err(GuardError::new("expected `[...]` in attribute"));
    };
    let single_ident = match contents.first() {
        Some(Token::Ident(name))
            if !is_exact_punct_pair(contents, 1, ':', ':') =>
        {
            Some(name.as_str())
        }
        _ => None,
    };
    let is_doc = single_ident == Some("doc");
    let is_inert = single_ident.is_some_and(is_inert_name);
    let end = bracket_idx + 1;
    Ok(Some((
        Attr {
            is_doc,
            is_inert,
            raw: &tokens[i..end],
        },
        end,
    )))
}

fn parse_attrs(tokens: &[Token], mut i: usize, inner: bool) -> Result<(Vec<Attr<'_>>, usize), GuardError> {
    let mut out = Vec::new();
    while let Some((attr, next)) = parse_attr_at(tokens, i, inner)? {
        out.push(attr);
        i = next;
    }
    Ok((out, i))
}

pub(crate) fn inert(attrs: &[Attr<'_>]) -> bool {
    attrs.iter().all(|a| a.is_inert)
}

pub(crate) fn collect_non_doc_attr_idents(attrs: &[Attr<'_>], out: &mut HashSet<String>) {
    for attr in attrs {
        if !attr.is_doc {
            collect_idents(attr.raw, out);
        }
    }
}

pub(crate) struct ConstItem<'a> {
    pub(crate) attrs: Vec<Attr<'a>>,
    pub(crate) is_visible: bool,
    pub(crate) ident: &'a str,
    pub(crate) has_generics: bool,
    pub(crate) generics: &'a [Token],
    pub(crate) ty: &'a [Token],
    pub(crate) prefix: &'a [Token],
    pub(crate) expr: &'a [Token],
    pub(crate) raw: &'a [Token],
}

pub(crate) struct FnItem<'a> {
    pub(crate) attrs: Vec<Attr<'a>>,
    pub(crate) is_const: bool,
    pub(crate) ident: &'a str,
    pub(crate) sig_tokens: &'a [Token],
    pub(crate) header: &'a [Token],
    pub(crate) body: &'a [Token],
    pub(crate) raw: &'a [Token],
}

pub(crate) struct ImplItem<'a> {
    pub(crate) attrs: Vec<Attr<'a>>,
    pub(crate) has_trait: bool,
    pub(crate) header_generics_and_ty: &'a [Token],
    pub(crate) header: &'a [Token],
    pub(crate) inner_attrs: Vec<Attr<'a>>,
    pub(crate) members: Vec<Item<'a>>,
    pub(crate) raw: &'a [Token],
}

pub(crate) enum Item<'a> {
    Mod {
        attrs: Vec<Attr<'a>>,
        header: &'a [Token],
        body: Option<(Vec<Attr<'a>>, Vec<Item<'a>>)>,
        raw: &'a [Token],
    },
    Use {
        attrs: Vec<Attr<'a>>,
        tree: &'a [Token],
        raw: &'a [Token],
    },
    Fn(FnItem<'a>),
    Impl(ImplItem<'a>),
    Const(ConstItem<'a>),
    Other(&'a [Token]),
}

fn parse_vis(tokens: &[Token], i: usize) -> (bool, usize) {
    if tokens.get(i).is_some_and(|t| t.is_ident("pub")) {
        if matches!(tokens.get(i + 1), Some(Token::Group(Delim::Paren, _))) {
            (true, i + 2)
        } else {
            (true, i + 1)
        }
    } else {
        (false, i)
    }
}

pub(crate) fn parse_items_block(tokens: &[Token]) -> Result<(Vec<Attr<'_>>, Vec<Item<'_>>), GuardError> {
    let (inner_attrs, mut i) = parse_attrs(tokens, 0, true)?;
    let mut items = Vec::new();
    while i < tokens.len() {
        let (item, next) = parse_item(tokens, i)?;
        items.push(item);
        i = next;
    }
    Ok((inner_attrs, items))
}

fn find_semi(tokens: &[Token], start: usize) -> Result<usize, GuardError> {
    for i in start..tokens.len() {
        if tokens[i].is_punct(';') {
            return Ok(i);
        }
    }
    Err(GuardError::new("expected `;`"))
}

fn find_top_level_delim(
    tokens: &[Token],
    start: usize,
    allow_semi: bool,
) -> Result<usize, GuardError> {
    let mut angle_depth = 0usize;
    for i in start..tokens.len() {
        if angle_depth == 0
            && ((allow_semi && tokens[i].is_punct(';'))
                || matches!(tokens[i], Token::Group(Delim::Brace, _)))
        {
            return Ok(i);
        }
        step_angle_depth(tokens, i, &mut angle_depth);
    }
    if angle_depth != 0 {
        Err(GuardError::new("unclosed `<` in item header"))
    } else if allow_semi {
        Err(GuardError::new("expected `;` or `{ ... }`"))
    } else {
        Err(GuardError::new("expected `{ ... }`"))
    }
}

fn find_semi_or_brace(tokens: &[Token], start: usize) -> Result<usize, GuardError> {
    find_top_level_delim(tokens, start, true)
}

fn is_strict_keyword(name: &str) -> bool {
    matches!(
        name,
        "as" | "break"
            | "const"
            | "continue"
            | "crate"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "async"
            | "await"
            | "dyn"
    )
}

pub(crate) fn parse_item(tokens: &[Token], start: usize) -> Result<(Item<'_>, usize), GuardError> {
    if tokens[start].is_punct(';') {
        return Ok((Item::Other(&tokens[start..start + 1]), start + 1));
    }
    let (attrs, mut i) = parse_attrs(tokens, start, false)?;
    let (is_visible, next) = parse_vis(tokens, i);
    i = next;
    let after_vis = i;

    if i >= tokens.len() {
        return Err(GuardError::new("expected item after attribute or visibility"));
    }

    // `use ...;`
    if tokens[i].is_ident("use") {
        let semi = find_semi(tokens, i + 1)?;
        if semi == i + 1 {
            return Err(GuardError::new("expected import path after `use`"));
        }
        return Ok((
            Item::Use {
                attrs,
                tree: &tokens[i + 1..semi],
                raw: &tokens[start..=semi],
            },
            semi + 1,
        ));
    }

    // `[unsafe] mod name (; | { ... })`
    let mod_idx = if tokens[i].is_ident("unsafe") && tokens.get(i + 1).is_some_and(|t| t.is_ident("mod")) {
        Some(i + 1)
    } else if tokens[i].is_ident("mod") {
        Some(i)
    } else {
        None
    };
    if let Some(m) = mod_idx {
        if !matches!(tokens.get(m + 1), Some(Token::Ident(_))) {
            return Err(GuardError::new("expected module name"));
        }
        return match tokens.get(m + 2) {
            Some(Token::Punct(';', _)) => Ok((
                Item::Mod {
                    attrs,
                    header: &tokens[start..=m + 2],
                    body: None,
                    raw: &tokens[start..=m + 2],
                },
                m + 3,
            )),
            Some(Token::Group(Delim::Brace, inner)) => {
                let parsed = parse_items_block(inner)?;
                Ok((
                    Item::Mod {
                        attrs,
                        header: &tokens[start..m + 2],
                        body: Some(parsed),
                        raw: &tokens[start..=m + 2],
                    },
                    m + 3,
                ))
            }
            _ => Err(GuardError::new("expected `;` or `{ ... }` after module name")),
        };
    }

    // `const <ident>: <ty> = <expr>;` (not `const fn` / `const unsafe fn` / `const async fn`)
    let kw_is_const_item = tokens[i].is_ident("const")
        && tokens
            .get(i + 1)
            .is_some_and(|t| !matches!(t, Token::Ident(k) if matches!(k.as_str(), "fn" | "unsafe" | "async" | "extern")));
    if kw_is_const_item {
        let semi = find_semi(tokens, i + 1)?;
        if let Some(c) = parse_const_item(tokens, start, i, attrs, is_visible, semi)? {
            return Ok((Item::Const(c), semi + 1));
        }
        return Ok((Item::Other(&tokens[start..=semi]), semi + 1));
    }

    // `[default] [unsafe] impl ... { ... }`
    let mut impl_scan = i;
    if tokens.get(impl_scan).is_some_and(|t| t.is_ident("default")) {
        impl_scan += 1;
    }
    if tokens.get(impl_scan).is_some_and(|t| t.is_ident("unsafe")) {
        impl_scan += 1;
    }
    if tokens.get(impl_scan).is_some_and(|t| t.is_ident("impl")) {
        return parse_impl_item(tokens, start, impl_scan, attrs);
    }

    // `[default] [const] [async] [unsafe] [extern ["abi"]] fn <ident> ...`
    if let Some((is_const, fn_idx)) = match_fn_prefix(tokens, i) {
        let Some(Token::Ident(name)) = tokens.get(fn_idx + 1) else {
            return Err(GuardError::new("expected function name"));
        };
        if is_strict_keyword(name) {
            return Err(GuardError::new("expected identifier as function name"));
        }
        let mut sig_i = fn_idx + 2;
        if tokens.get(sig_i).is_some_and(|t| t.is_punct('<')) {
            sig_i = skip_angles(tokens, sig_i)
                .ok_or_else(|| GuardError::new("unclosed generics on function"))?;
        }
        if !matches!(tokens.get(sig_i), Some(Token::Group(Delim::Paren, _))) {
            return Err(GuardError::new("expected function parameter list `(...)`"));
        }
        sig_i += 1;
        if is_exact_punct_pair(tokens, sig_i, '-', '>') {
            sig_i += 2;
            if sig_i >= tokens.len()
                || tokens[sig_i].is_ident("where")
                || tokens[sig_i].is_punct(';')
                || matches!(tokens[sig_i], Token::Group(Delim::Brace, _))
            {
                return Err(GuardError::new("expected return type after `->`"));
            }
        }
        let end = find_semi_or_brace(tokens, sig_i)?;
        if let Token::Group(Delim::Brace, body) = &tokens[end] {
            return Ok((
                Item::Fn(FnItem {
                    attrs,
                    is_const,
                    ident: name.as_str(),
                    sig_tokens: &tokens[after_vis..end],
                    header: &tokens[start..end],
                    body,
                    raw: &tokens[start..=end],
                }),
                end + 1,
            ));
        }
        return Ok((Item::Other(&tokens[start..=end]), end + 1));
    }

    // Any other item (`struct`, `enum`, `union`, `static`, `type`, `trait`, `extern`, `macro_rules!`, `foo!(...)`).
    let end = skip_other_item(tokens, i)?;
    Ok((Item::Other(&tokens[start..end]), end))
}

pub(crate) fn match_fn_prefix(tokens: &[Token], mut i: usize) -> Option<(bool, usize)> {
    let mut is_const = false;
    while let Some(Token::Ident(kw)) = tokens.get(i) {
        match kw.as_str() {
            "default" | "async" | "unsafe" => i += 1,
            "const" => {
                is_const = true;
                i += 1;
            }
            "extern" => {
                i += 1;
                if matches!(tokens.get(i), Some(Token::Lit { .. })) {
                    i += 1;
                }
            }
            "fn" => return Some((is_const, i)),
            _ => return None,
        }
    }
    None
}

fn parse_const_item<'a>(
    tokens: &'a [Token],
    start: usize,
    const_idx: usize,
    attrs: Vec<Attr<'a>>,
    is_visible: bool,
    semi: usize,
) -> Result<Option<ConstItem<'a>>, GuardError> {
    let Some(Token::Ident(ident)) = tokens.get(const_idx + 1) else {
        return Err(GuardError::new("expected constant name"));
    };
    let mut i = const_idx + 2;
    let gen_start = i;
    if tokens.get(i).is_some_and(|t| t.is_punct('<')) {
        i = skip_angles(tokens, i).ok_or_else(|| GuardError::new("unclosed generics on const"))?;
    }
    let generics = &tokens[gen_start..i];
    if !is_standalone_punct(tokens, i, ':') {
        return Err(GuardError::new("expected `:` after constant name"));
    }
    i += 1;
    let ty_start = i;
    let mut angle_depth = 0usize;
    let mut eq_idx = None;
    for k in ty_start..semi {
        if angle_depth == 0 && is_standalone_punct(tokens, k, '=') {
            eq_idx = Some(k);
            break;
        }
        step_angle_depth(tokens, k, &mut angle_depth);
    }
    let Some(eq) = eq_idx else {
        return Ok(None);
    };
    let ty = &tokens[ty_start..eq];
    let expr = &tokens[eq + 1..semi];
    if ty.is_empty() || expr.is_empty() {
        return Err(GuardError::new("invalid constant declaration"));
    }
    let has_generics = !generics.is_empty() && generics.len() > 2
        || ty.iter().any(|t| t.is_ident("where"));
    Ok(Some(ConstItem {
        attrs,
        is_visible,
        ident: ident.as_str(),
        has_generics,
        generics,
        ty,
        prefix: &tokens[start..=eq],
        expr,
        raw: &tokens[start..=semi],
    }))
}

fn parse_impl_item<'a>(
    tokens: &'a [Token],
    start: usize,
    impl_idx: usize,
    attrs: Vec<Attr<'a>>,
) -> Result<(Item<'a>, usize), GuardError> {
    let brace_idx = find_top_level_delim(tokens, impl_idx + 1, false)?;
    let mut scan = impl_idx + 1;
    if tokens.get(scan).is_some_and(|t| t.is_punct('<')) {
        scan = skip_angles(tokens, scan).ok_or_else(|| GuardError::new("unclosed impl generics"))?;
    }
    let mut has_trait = false;
    while scan < brace_idx {
        if tokens[scan].is_ident("where") {
            break;
        }
        if tokens[scan].is_punct('<')
            && let Some(after) = skip_angles(tokens, scan)
            && after <= brace_idx
        {
            scan = after;
            continue;
        }
        if tokens[scan].is_ident("for")
            && !tokens.get(scan + 1).is_some_and(|t| t.is_punct('<'))
        {
            has_trait = true;
            break;
        }
        scan += 1;
    }
    let Token::Group(Delim::Brace, inner) = &tokens[brace_idx] else {
        unreachable!();
    };
    let (inner_attrs, members) = if !has_trait && inert(&attrs) {
        parse_items_block(inner)?
    } else {
        (Vec::new(), Vec::new())
    };
    Ok((
        Item::Impl(ImplItem {
            attrs,
            has_trait,
            header_generics_and_ty: &tokens[impl_idx + 1..brace_idx],
            header: &tokens[start..brace_idx],
            inner_attrs,
            members,
            raw: &tokens[start..=brace_idx],
        }),
        brace_idx + 1,
    ))
}

fn skip_other_item(tokens: &[Token], i: usize) -> Result<usize, GuardError> {
    if tokens[i].is_ident("macro_rules") && is_standalone_punct(tokens, i + 1, '!') {
        let group_idx = i + 3;
        return match tokens.get(group_idx) {
            Some(Token::Group(Delim::Brace, _)) => Ok(group_idx + 1),
            Some(Token::Group(Delim::Paren | Delim::Bracket, _)) => Ok(find_semi(tokens, group_idx + 1)? + 1),
            _ => Err(GuardError::new("malformed macro_rules! item")),
        };
    }
    let mut kw_idx = i;
    while tokens
        .get(kw_idx)
        .is_some_and(|t| t.is_ident("default") || t.is_ident("unsafe") || t.is_ident("auto"))
    {
        kw_idx += 1;
    }
    if let Some(Token::Ident(kw)) = tokens.get(kw_idx) {
        match kw.as_str() {
            "static" => {
                let mut name_i = kw_idx + 1;
                if tokens.get(name_i).is_some_and(|t| t.is_ident("mut")) {
                    name_i += 1;
                }
                if !matches!(tokens.get(name_i), Some(Token::Ident(n)) if !is_strict_keyword(n)) {
                    return Err(GuardError::new("expected static item name"));
                }
                if !is_standalone_punct(tokens, name_i + 1, ':') {
                    return Err(GuardError::new("expected `:` after static item name"));
                }
                return Ok(find_semi(tokens, name_i + 2)? + 1);
            }
            "type" => {
                if !matches!(tokens.get(kw_idx + 1), Some(Token::Ident(n)) if !is_strict_keyword(n)) {
                    return Err(GuardError::new("expected type alias name"));
                }
                return Ok(find_semi(tokens, kw_idx + 2)? + 1);
            }
            "const" => return Ok(find_semi(tokens, kw_idx + 1)? + 1),
            "struct" | "enum" | "union" | "trait" => {
                if !matches!(tokens.get(kw_idx + 1), Some(Token::Ident(n)) if !is_strict_keyword(n)) {
                    return Err(GuardError::new("expected item name"));
                }
                return Ok(find_semi_or_brace(tokens, kw_idx + 2)? + 1);
            }
            "extern" => {
                if tokens.get(kw_idx + 1).is_some_and(|n| n.is_ident("crate")) {
                    return Ok(find_semi(tokens, kw_idx + 2)? + 1);
                }
                return Ok(find_semi_or_brace(tokens, kw_idx + 1)? + 1);
            }
            _ => {}
        }
    }
    // Check item-level macro invocation `path! group`.
    let mut scan = i;
    if is_exact_punct_pair(tokens, scan, ':', ':') {
        scan += 2;
    }
    if matches!(tokens.get(scan), Some(Token::Ident(_))) {
        scan += 1;
        while is_exact_punct_pair(tokens, scan, ':', ':')
            && matches!(tokens.get(scan + 2), Some(Token::Ident(_)))
        {
            scan += 3;
        }
        if is_standalone_punct(tokens, scan, '!') {
            return match tokens.get(scan + 1) {
                Some(Token::Group(Delim::Brace, _)) => Ok(scan + 2),
                Some(Token::Group(Delim::Paren | Delim::Bracket, _)) => {
                    Ok(find_semi(tokens, scan + 2)? + 1)
                }
                _ => Err(GuardError::new("expected macro delimiter")),
            };
        }
    }
    Err(GuardError::new("unexpected token while parsing item"))
}
