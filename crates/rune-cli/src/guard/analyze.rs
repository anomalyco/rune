//! Pinning analysis, body contract extraction, and scrubbing for `guard`.

use std::collections::HashSet;

use super::GuardError;
use super::expr::{
    is_const_generic_scalar, is_forbidden_const_type, is_pure_const_expr, is_value_type,
    scrub_constructor_expr, step_angle_depth,
};
use super::lex::{
    Delim, Token, canonical_ident, collect_idents, is_exact_punct_pair, is_standalone_punct, lex,
    render_tokens, write_tokens,
};
use super::parse::{
    Attr, ConstItem, FnItem, ImplItem, Item, collect_non_doc_attr_idents, inert, match_fn_prefix,
    parse_item, parse_items_block,
};

const SAFE_MACROS: &[&str] = &[
    "format",
    "format_args",
    "vec",
    "matches",
    "println",
    "eprintln",
    "assert",
    "assert_eq",
    "debug_assert",
    "panic",
    "unreachable",
    "todo",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConstScrubMode {
    None,
    WholeValue,
    LiteralLeaves,
}

fn const_scrub_mode(
    c: &ConstItem<'_>,
    has_external_mod: bool,
    has_crate_context: bool,
) -> ConstScrubMode {
    if c.ident == "_" || !inert(&c.attrs) || c.has_generics || is_forbidden_const_type(c.ty) {
        return ConstScrubMode::None;
    }
    let may_escape = c.is_visible || has_external_mod;
    if is_const_generic_scalar(c.ty) && may_escape && !has_crate_context {
        return ConstScrubMode::None;
    }
    if is_value_type(c.ty) && is_pure_const_expr(c.expr, false) {
        ConstScrubMode::WholeValue
    } else if !is_const_generic_scalar(c.ty) && is_pure_const_expr(c.expr, true) {
        ConstScrubMode::LiteralLeaves
    } else {
        ConstScrubMode::None
    }
}

fn collect_use_rename_idents(tokens: &[Token], out: &mut HashSet<String>) {
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            Token::Ident(name) if tokens.get(idx + 1).is_some_and(|t| t.is_ident("as")) => {
                out.insert(canonical_ident(name).to_owned());
            }
            Token::Group(Delim::Brace, inner) => collect_use_rename_idents(inner, out),
            _ => {}
        }
    }
}

enum BodyEntry<'a> {
    Const(ConstItem<'a>),
    Opaque(&'a [Token]),
}

fn starts_body_item(tokens: &[Token], start: usize) -> bool {
    let mut i = start;
    while tokens.get(i).is_some_and(|t| t.is_punct('#')) {
        if matches!(tokens.get(i + 1), Some(Token::Group(Delim::Bracket, _))) {
            i += 2;
        } else {
            return false;
        }
    }
    if tokens.get(i).is_some_and(|t| t.is_ident("pub")) {
        return true;
    }
    let Some(Token::Ident(kw)) = tokens.get(i) else {
        return false;
    };
    match kw.as_str() {
        "struct" | "enum" | "union" | "trait" | "impl" | "mod" | "use" | "type" | "static" => true,
        "macro_rules" => is_standalone_punct(tokens, i + 1, '!'),
        "fn" => matches!(tokens.get(i + 1), Some(Token::Ident(_))),
        "const" => {
            matches!(tokens.get(i + 1), Some(Token::Ident(n)) if !matches!(n.as_str(), "move"))
                && !matches!(tokens.get(i + 1), Some(Token::Group(Delim::Brace, _)))
                && (matches!(tokens.get(i + 1), Some(Token::Ident(n)) if n == "fn" || n == "unsafe" || n == "async" || n == "extern")
                    || tokens.get(i + 2).is_some_and(|t| is_standalone_punct(tokens, i + 2, ':') || t.is_punct('<')))
        }
        "async" => match_fn_prefix(tokens, i)
            .is_some_and(|(_, fn_i)| matches!(tokens.get(fn_i + 1), Some(Token::Ident(_)))),
        "unsafe" => {
            tokens
                .get(i + 1)
                .is_some_and(|t| t.is_ident("trait") || t.is_ident("impl") || t.is_ident("mod") || t.is_ident("extern"))
                || match_fn_prefix(tokens, i)
                    .is_some_and(|(_, fn_i)| matches!(tokens.get(fn_i + 1), Some(Token::Ident(_))))
        }
        "extern" => {
            let after = if matches!(tokens.get(i + 1), Some(Token::Lit { .. })) {
                i + 2
            } else {
                i + 1
            };
            tokens.get(after).is_some_and(|t| {
                t.is_ident("crate")
                    || matches!(t, Token::Group(Delim::Brace, _))
                    || (t.is_ident("fn") && matches!(tokens.get(after + 1), Some(Token::Ident(_))))
            })
        }
        _ => false,
    }
}

fn validate_let_stmt(tokens: &[Token], let_idx: usize) -> Result<(), GuardError> {
    let mut i = let_idx + 1;
    let mut angle_depth = 0usize;
    let mut pat_tokens = 0usize;
    let mut saw_binding = false;
    while i < tokens.len() {
        if angle_depth == 0
            && (tokens[i].is_punct(';')
                || is_standalone_punct(tokens, i, ':')
                || is_standalone_punct(tokens, i, '='))
        {
            break;
        }
        if !matches!(&tokens[i], Token::Ident(k) if k == "mut" || k == "ref") {
            saw_binding = true;
        }
        pat_tokens += 1;
        step_angle_depth(tokens, i, &mut angle_depth);
        i += 1;
    }
    if pat_tokens == 0 || !saw_binding {
        return Err(GuardError::new("expected pattern after `let`"));
    }
    if i < tokens.len() && is_standalone_punct(tokens, i, ':') {
        i += 1;
        let ty_start = i;
        angle_depth = 0;
        while i < tokens.len() {
            if angle_depth == 0
                && (tokens[i].is_punct(';') || is_standalone_punct(tokens, i, '='))
            {
                break;
            }
            step_angle_depth(tokens, i, &mut angle_depth);
            i += 1;
        }
        if i == ty_start {
            return Err(GuardError::new("expected type after `:` in `let` statement"));
        }
    }
    if i < tokens.len() && is_standalone_punct(tokens, i, '=') {
        i += 1;
        let init_start = i;
        while i < tokens.len() && !tokens[i].is_punct(';') {
            i += 1;
        }
        let init = &tokens[init_start..i];
        if init.is_empty() || init[0].is_ident("else") {
            return Err(GuardError::new("expected expression after `=` in `let` statement"));
        }
    }
    if i >= tokens.len() || !tokens[i].is_punct(';') {
        return Err(GuardError::new("expected `;` at end of `let` statement"));
    }
    Ok(())
}

fn split_macro_commas(tokens: &[Token]) -> Vec<&[Token]> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut angle_depth = 0usize;
    for i in 0..tokens.len() {
        if angle_depth == 0 && tokens[i].is_punct(',') {
            parts.push(&tokens[start..i]);
            start = i + 1;
            continue;
        }
        step_angle_depth(tokens, i, &mut angle_depth);
    }
    if start < tokens.len() {
        parts.push(&tokens[start..]);
    }
    parts
}

fn looks_like_expr(tokens: &[Token]) -> bool {
    let Some(first) = tokens.first() else {
        return false;
    };
    let last = tokens.last().expect("non-empty");
    if matches!(
        first,
        Token::Punct('+' | '/' | '%' | '^' | '=' | '<' | '>' | ',' | ';' | '?' | '@', _)
    ) || is_standalone_punct(tokens, 0, '.')
        || is_exact_punct_pair(tokens, 0, '&', '&')
        || is_exact_punct_pair(tokens, 0, '|', '|')
        || is_exact_punct_pair(tokens, 0, '-', '>')
        || is_exact_punct_pair(tokens, 0, '=', '>')
        || (is_standalone_punct(tokens, 0, ':'))
    {
        return false;
    }
    let last_idx = tokens.len() - 1;
    if matches!(
        last,
        Token::Punct('=' | '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^' | '!' | '<' | '>' | ':' | '@' | ';', _)
    ) || is_standalone_punct(tokens, last_idx, '.')
        || matches!(
            last,
            Token::Ident(k) if matches!(k.as_str(), "as" | "if" | "else" | "match" | "in" | "for" | "while" | "let")
        )
    {
        return false;
    }
    let mut angle_depth = 0usize;
    for i in 0..tokens.len() {
        let tok = &tokens[i];
        if angle_depth == 0
            && (tok.is_punct(';') || tok.is_punct('@') || is_exact_punct_pair(tokens, i, '=', '>'))
        {
            return false;
        }
        if tok.is_ident("ref") {
            return false;
        }
        if tok.is_ident("mut") {
            let ok_prev = i > 0
                && matches!(tokens[i - 1], Token::Punct('&' | '*', _))
                || (i >= 2
                    && tokens[i - 1].is_ident("raw")
                    && matches!(tokens[i - 2], Token::Punct('&', _)));
            if !ok_prev {
                return false;
            }
        }
        if angle_depth == 0 && tok.is_ident("if") && i > 0 {
            let can_precede_if = matches!(&tokens[i - 1], Token::Punct(_, _))
                || matches!(
                    &tokens[i - 1],
                    Token::Ident(k) if matches!(k.as_str(), "else" | "return" | "break" | "yield" | "in" | "move")
                );
            if !can_precede_if {
                return false;
            }
        }
        match tok {
            Token::Group(Delim::Paren | Delim::Bracket, inner) => {
                if has_pattern_only_binding(inner) {
                    return false;
                }
            }
            Token::Group(Delim::Brace, inner) => {
                // Reject struct rest patterns `{ a, .. }` and `{ .. }` with no expression after `..`.
                if inner.len() >= 2
                    && is_exact_punct_pair(inner, inner.len() - 2, '.', '.')
                {
                    return false;
                }
            }
            _ => {}
        }
        step_angle_depth(tokens, i, &mut angle_depth);
    }
    true
}

fn has_pattern_only_binding(tokens: &[Token]) -> bool {
    for (i, tok) in tokens.iter().enumerate() {
        match tok {
            Token::Punct('@', _) => return true,
            Token::Ident(k) if k == "ref" => return true,
            Token::Ident(k) if k == "mut" => {
                let ok_prev = i > 0 && matches!(tokens[i - 1], Token::Punct('&' | '*', _));
                if !ok_prev {
                    return true;
                }
            }
            Token::Group(Delim::Paren | Delim::Bracket, inner) => {
                if has_pattern_only_binding(inner) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn safe_macro_args_valid(name: &str, inner: &[Token]) -> bool {
    if inner.is_empty() {
        return true;
    }
    if name == "vec" {
        let semis: Vec<usize> = (0..inner.len()).filter(|&i| inner[i].is_punct(';')).collect();
        if let Some(&semi) = semis.first() {
            return semis.len() == 1
                && looks_like_expr(&inner[..semi])
                && looks_like_expr(&inner[semi + 1..]);
        }
    }
    split_macro_commas(inner)
        .into_iter()
        .all(looks_like_expr)
}

fn starts_ctrl_flow(tokens: &[Token], i: usize) -> bool {
    match &tokens[i] {
        Token::Ident(kw) => matches!(
            kw.as_str(),
            "if" | "match" | "loop" | "while" | "for" | "unsafe" | "async" | "const"
        ),
        Token::Group(Delim::Brace, _) => true,
        Token::Lifetime(_) => is_standalone_punct(tokens, i + 1, ':'),
        _ => false,
    }
}

fn scan_body_tokens<'a>(
    tokens: &'a [Token],
    in_brace: bool,
    entries: &mut Vec<BodyEntry<'a>>,
) -> Result<(), GuardError> {
    let mut i = 0;
    let mut at_stmt_start = in_brace;
    // Distinguishes true statement boundaries (where a leading `=` is a syntax error) from brace
    // tails that may continue a destructuring or dereferenced assignment LHS.
    let mut hard_stmt_start = in_brace;
    let mut stmt_is_ctrl_flow = false;
    while i < tokens.len() {
        // Preserve statement-start tracking across inner attributes (`#![...]`).
        if in_brace
            && at_stmt_start
            && tokens[i].is_punct('#')
            && tokens.get(i + 1).is_some_and(|t| t.is_punct('!'))
            && matches!(tokens.get(i + 2), Some(Token::Group(Delim::Bracket, _)))
        {
            i += 3;
            continue;
        }

        if in_brace && at_stmt_start && starts_body_item(tokens, i) {
            let (item, next) = parse_item(tokens, i)?;
            match item {
                Item::Const(mut c) => {
                    c.is_visible = false;
                    entries.push(BodyEntry::Const(c));
                }
                Item::Mod { raw, .. }
                | Item::Use { raw, .. }
                | Item::Fn(FnItem { raw, .. })
                | Item::Impl(ImplItem { raw, .. })
                | Item::Other(raw) => entries.push(BodyEntry::Opaque(raw)),
            }
            i = next;
            at_stmt_start = true;
            hard_stmt_start = true;
            stmt_is_ctrl_flow = false;
            continue;
        }

        // Preserve statement-start tracking across outer attributes attached to non-item
        // statements (e.g. `#[allow(unused)] let x = 1;`).
        if in_brace
            && at_stmt_start
            && tokens[i].is_punct('#')
            && matches!(tokens.get(i + 1), Some(Token::Group(Delim::Bracket, _)))
        {
            i += 2;
            continue;
        }

        if in_brace && at_stmt_start {
            if tokens[i].is_ident("let") {
                validate_let_stmt(tokens, i)?;
            } else if hard_stmt_start && is_standalone_punct(tokens, i, '=') {
                return Err(GuardError::new("unexpected `=` at start of statement"));
            }
            stmt_is_ctrl_flow =
                starts_ctrl_flow(tokens, i) || (tokens[i].is_ident("else") && hard_stmt_start);
        }

        // Macro invocation `path! group`.
        let mac_start = i;
        let mut scan = i;
        let has_leading_colon = is_exact_punct_pair(tokens, scan, ':', ':');
        if has_leading_colon {
            scan += 2;
        }
        if let Some(Token::Ident(first)) = tokens.get(scan) {
            let mut segments = 1usize;
            scan += 1;
            while is_exact_punct_pair(tokens, scan, ':', ':')
                && matches!(tokens.get(scan + 2), Some(Token::Ident(_)))
            {
                segments += 1;
                scan += 3;
            }
            if is_standalone_punct(tokens, scan, '!')
                && let Some(Token::Group(delim, inner)) = tokens.get(scan + 1)
            {
                let is_safe = !has_leading_colon
                    && segments == 1
                    && SAFE_MACROS.contains(&first.as_str());
                let mut macro_entries = Vec::new();
                if is_safe
                    && safe_macro_args_valid(first, inner)
                    && scan_body_tokens(inner, false, &mut macro_entries).is_ok()
                {
                    entries.extend(macro_entries);
                } else {
                    entries.push(BodyEntry::Opaque(&tokens[mac_start..=scan + 1]));
                }
                i = scan + 2;
                at_stmt_start = in_brace && *delim == Delim::Brace;
                hard_stmt_start = at_stmt_start && stmt_is_ctrl_flow;
                if at_stmt_start {
                    stmt_is_ctrl_flow = false;
                }
                continue;
            }
        }

        match &tokens[i] {
            Token::Group(Delim::Brace, inner) => {
                scan_body_tokens(inner, true, entries)?;
                at_stmt_start = in_brace;
                hard_stmt_start = in_brace && stmt_is_ctrl_flow;
                stmt_is_ctrl_flow = false;
            }
            Token::Group(Delim::Paren | Delim::Bracket, inner) => {
                scan_body_tokens(inner, false, entries)?;
                at_stmt_start = false;
                hard_stmt_start = false;
            }
            Token::Punct(';', _) => {
                at_stmt_start = in_brace;
                hard_stmt_start = in_brace;
                stmt_is_ctrl_flow = false;
            }
            _ => {
                at_stmt_start = false;
                hard_stmt_start = false;
            }
        }
        i += 1;
    }
    Ok(())
}

fn propagate_pinned(pinned: &mut HashSet<String>, consts: &[(String, bool, HashSet<String>)]) {
    let mut changed = true;
    while changed {
        changed = false;
        for (name, eligible, init_idents) in consts {
            if !eligible || pinned.contains(name) {
                for id in init_idents {
                    if pinned.insert(id.clone()) {
                        changed = true;
                    }
                }
            }
        }
    }
}

struct FileAnalysis {
    pinned: HashSet<String>,
    consts: Vec<(String, bool, HashSet<String>)>,
    has_external_mod: bool,
}

fn analyze_body(body: &[Token]) -> Result<(HashSet<String>, Vec<BodyEntry<'_>>), GuardError> {
    let mut entries = Vec::new();
    scan_body_tokens(body, true, &mut entries)?;
    let mut pinned = HashSet::new();
    let mut local_consts = Vec::new();
    for entry in &entries {
        match entry {
            BodyEntry::Const(c) => {
                collect_non_doc_attr_idents(&c.attrs, &mut pinned);
                collect_idents(c.generics, &mut pinned);
                collect_idents(c.ty, &mut pinned);
                let mut init_idents = HashSet::new();
                collect_idents(c.expr, &mut init_idents);
                let mode = const_scrub_mode(c, false, true);
                local_consts.push((
                    canonical_ident(c.ident).to_owned(),
                    mode != ConstScrubMode::None,
                    init_idents,
                ));
            }
            BodyEntry::Opaque(raw) => collect_idents(raw, &mut pinned),
        }
    }
    propagate_pinned(&mut pinned, &local_consts);
    Ok((pinned, entries))
}

fn analyze_fn(
    f: &FnItem<'_>,
    is_free_main: bool,
    pinned: &mut HashSet<String>,
) -> Result<(), GuardError> {
    collect_non_doc_attr_idents(&f.attrs, pinned);
    collect_idents(f.sig_tokens, pinned);
    let (body_pinned, _) = analyze_body(f.body)?;
    if is_free_main || f.is_const || !inert(&f.attrs) {
        collect_idents(f.body, pinned);
    } else {
        pinned.extend(body_pinned);
    }
    Ok(())
}

fn analyze_const(
    c: &ConstItem<'_>,
    has_external_mod: bool,
    has_crate_context: bool,
    out: &mut FileAnalysis,
) {
    collect_non_doc_attr_idents(&c.attrs, &mut out.pinned);
    collect_idents(c.generics, &mut out.pinned);
    collect_idents(c.ty, &mut out.pinned);
    let mut init_idents = HashSet::new();
    collect_idents(c.expr, &mut init_idents);
    let mode = const_scrub_mode(c, has_external_mod, has_crate_context);
    out.consts.push((
        canonical_ident(c.ident).to_owned(),
        mode != ConstScrubMode::None,
        init_idents,
    ));
}

fn analyze_items(
    items: &[Item<'_>],
    has_external_mod: bool,
    has_crate_context: bool,
    out: &mut FileAnalysis,
) -> Result<(), GuardError> {
    for item in items {
        match item {
            Item::Mod { attrs, body, .. } => {
                collect_non_doc_attr_idents(attrs, &mut out.pinned);
                if let Some((inner_attrs, sub)) = body {
                    collect_non_doc_attr_idents(inner_attrs, &mut out.pinned);
                    analyze_items(sub, has_external_mod, has_crate_context, out)?;
                }
            }
            Item::Use { attrs, tree, .. } => {
                collect_non_doc_attr_idents(attrs, &mut out.pinned);
                collect_use_rename_idents(tree, &mut out.pinned);
            }
            Item::Fn(f) => analyze_fn(f, canonical_ident(f.ident) == "main", &mut out.pinned)?,
            Item::Impl(imp) => {
                collect_non_doc_attr_idents(&imp.attrs, &mut out.pinned);
                collect_idents(imp.header_generics_and_ty, &mut out.pinned);
                if imp.has_trait || !inert(&imp.attrs) {
                    collect_idents(imp.raw, &mut out.pinned);
                } else {
                    collect_non_doc_attr_idents(&imp.inner_attrs, &mut out.pinned);
                    for member in &imp.members {
                        match member {
                            Item::Fn(f) => analyze_fn(f, false, &mut out.pinned)?,
                            Item::Const(c) => {
                                analyze_const(c, has_external_mod, has_crate_context, out);
                            }
                            other => collect_idents(item_raw(other), &mut out.pinned),
                        }
                    }
                }
            }
            Item::Const(c) => analyze_const(c, has_external_mod, has_crate_context, out),
            Item::Other(raw) => collect_idents(raw, &mut out.pinned),
        }
    }
    Ok(())
}

fn item_raw<'a>(item: &Item<'a>) -> &'a [Token] {
    match item {
        Item::Mod { raw, .. }
        | Item::Use { raw, .. }
        | Item::Fn(FnItem { raw, .. })
        | Item::Impl(ImplItem { raw, .. })
        | Item::Const(ConstItem { raw, .. })
        | Item::Other(raw) => raw,
    }
}

fn file_has_external_mod(items: &[Item<'_>]) -> bool {
    items.iter().any(|item| match item {
        Item::Mod { body, .. } => body.as_ref().is_none_or(|(_, sub)| file_has_external_mod(sub)),
        _ => false,
    })
}

fn analyze_file(
    inner_attrs: &[Attr<'_>],
    items: &[Item<'_>],
    has_crate_context: bool,
) -> Result<FileAnalysis, GuardError> {
    let has_external_mod = file_has_external_mod(items);
    let mut out = FileAnalysis {
        pinned: HashSet::new(),
        consts: Vec::new(),
        has_external_mod,
    };
    collect_non_doc_attr_idents(inner_attrs, &mut out.pinned);
    analyze_items(items, has_external_mod, has_crate_context, &mut out)?;
    Ok(out)
}

pub(crate) fn collect_crate_pinned<'a>(
    other_sources: impl IntoIterator<Item = &'a str>,
) -> Option<HashSet<String>> {
    let mut pinned = HashSet::new();
    let mut consts = Vec::new();
    for src in other_sources {
        let tokens = lex(src).ok()?;
        let (inner_attrs, items) = parse_items_block(&tokens).ok()?;
        let analysis = analyze_file(&inner_attrs, &items, true).ok()?;
        pinned.extend(analysis.pinned);
        consts.extend(analysis.consts);
    }
    propagate_pinned(&mut pinned, &consts);
    Some(pinned)
}

struct ScrubCtx {
    pinned: HashSet<String>,
    contracts: Vec<String>,
    has_external_mod: bool,
    has_crate_context: bool,
}

impl ScrubCtx {
    fn emit_const(&self, c: &ConstItem<'_>, out: &mut String) {
        if self.pinned.contains(canonical_ident(c.ident)) {
            write_spaced(c.raw, out);
            return;
        }
        match const_scrub_mode(c, self.has_external_mod, self.has_crate_context) {
            ConstScrubMode::None => write_spaced(c.raw, out),
            ConstScrubMode::WholeValue => {
                write_spaced(c.prefix, out);
                out.push_str(" () ;");
            }
            ConstScrubMode::LiteralLeaves => {
                if let Some(scrubbed) = scrub_constructor_expr(c.expr) {
                    write_spaced(c.prefix, out);
                    write_spaced(&scrubbed, out);
                    out.push_str(" ;");
                } else {
                    write_spaced(c.raw, out);
                }
            }
        }
    }

    fn emit_fn(
        &mut self,
        f: &FnItem<'_>,
        is_free_main: bool,
        out: &mut String,
    ) -> Result<(), GuardError> {
        if is_free_main || f.is_const || !inert(&f.attrs) {
            write_spaced(f.raw, out);
            return Ok(());
        }
        let (block_pinned, entries) = analyze_body(f.body)?;
        for entry in entries {
            match entry {
                BodyEntry::Const(c) => {
                    let mode = const_scrub_mode(&c, false, true);
                    if mode == ConstScrubMode::None
                        || block_pinned.contains(canonical_ident(c.ident))
                    {
                        self.contracts.push(render_tokens(c.raw));
                    }
                }
                BodyEntry::Opaque(raw) => self.contracts.push(render_tokens(raw)),
            }
        }
        write_spaced(f.header, out);
        out.push_str(" {}");
        Ok(())
    }

    fn emit_items(
        &mut self,
        items: &[Item<'_>],
        in_impl: bool,
        out: &mut String,
    ) -> Result<(), GuardError> {
        for item in items {
            match item {
                Item::Mod {
                    attrs,
                    header,
                    body: Some((inner_attrs, sub)),
                    ..
                } if inert(attrs) => {
                    write_spaced(header, out);
                    out.push_str(" { ");
                    for a in inner_attrs {
                        write_spaced(a.raw, out);
                    }
                    self.emit_items(sub, false, out)?;
                    out.push_str(" }");
                }
                Item::Fn(f) => {
                    self.emit_fn(f, !in_impl && canonical_ident(f.ident) == "main", out)?;
                }
                Item::Const(c) => self.emit_const(c, out),
                Item::Impl(imp) if !imp.has_trait && inert(&imp.attrs) => {
                    write_spaced(imp.header, out);
                    out.push_str(" { ");
                    for a in &imp.inner_attrs {
                        write_spaced(a.raw, out);
                    }
                    self.emit_items(&imp.members, true, out)?;
                    out.push_str(" }");
                }
                other => write_spaced(item_raw(other), out),
            }
        }
        Ok(())
    }
}

fn write_spaced(tokens: &[Token], out: &mut String) {
    if tokens.is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
    write_tokens(tokens, out);
}

pub(crate) fn contract_with_pinned(
    src: &str,
    crate_pinned: Option<&HashSet<String>>,
) -> Result<String, GuardError> {
    let tokens = lex(src)?;
    let (inner_attrs, items) = parse_items_block(&tokens)?;
    let has_crate_context = crate_pinned.is_some();
    let mut analysis = analyze_file(&inner_attrs, &items, has_crate_context)?;
    if let Some(extra) = crate_pinned {
        analysis.pinned.extend(extra.iter().cloned());
    }
    propagate_pinned(&mut analysis.pinned, &analysis.consts);
    let mut ctx = ScrubCtx {
        pinned: analysis.pinned,
        contracts: Vec::new(),
        has_external_mod: analysis.has_external_mod,
        has_crate_context,
    };
    let mut rendered = String::new();
    for attr in &inner_attrs {
        write_spaced(attr.raw, &mut rendered);
    }
    ctx.emit_items(&items, false, &mut rendered)?;
    Ok(format!("{rendered}\n{:?}", ctx.contracts))
}