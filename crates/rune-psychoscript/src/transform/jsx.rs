//! Line-number-preserving JSX lowering for `.tsx` and `.jsx` files.
//!
//! Lowers JSX elements (`<box gap={8}><text>Hi {name}</text></box>`) and fragments (`<>...</>`)
//! into `__rune_jsx(tag, props, ...children)` calls while keeping every attribute, child element,
//! and embedded JS/TS expression on its exact 1:1 original source line so stack traces and error
//! cards point directly to the author's `.tsx` / `.jsx` line.

use std::borrow::Cow;

use oxc_ast::ast::{
    Expression, JSXAttribute, JSXAttributeItem, JSXAttributeName, JSXAttributeValue, JSXChild,
    JSXElement, JSXElementName, JSXFragment, JSXMemberExpression, JSXMemberExpressionObject,
};
use oxc_ast_visit::Visit;
use oxc_span::{GetSpan, Span};
use oxc_syntax::operator::UnaryOperator;

use super::Collector;
use super::text::{apply_edits, is_ident_continue, is_ident_start, js_string_literal, str_lit};

impl Collector<'_> {
    /// Lowers a single JS/TS/JSX expression into a standalone source string while preserving its
    /// internal line breaks and running all TypeScript erasure and nested JSX lowering inside it.
    fn lower_expression(&mut self, expr: &Expression<'_>) -> String {
        let span = expr.span();
        let base = span.start as usize;
        let end = span.end as usize;
        let saved = std::mem::take(&mut self.edits);
        self.visit_expression(expr);
        let mut local = std::mem::replace(&mut self.edits, saved);
        let slice = &self.source[base..end];
        if local.is_empty() {
            return slice.to_owned();
        }
        for edit in &mut local {
            debug_assert!(
                edit.start >= base && edit.end <= end,
                "expression edit {}..{} outside {base}..{end}",
                edit.start,
                edit.end,
            );
            edit.start -= base;
            edit.end -= base;
        }
        apply_edits(slice, local)
    }
}

fn replace_jsx(collector: &mut Collector<'_>, span: Span, lowered: String) {
    collector.replace(span.start as usize, span.end as usize, lowered);
}

/// Lowers a JSX element into `__rune_jsx(...)` while preserving 1:1 line numbers across its span.
pub(super) fn visit_element<'a>(collector: &mut Collector<'_>, el: &JSXElement<'a>) {
    let mut e = Emitter::new(collector, el.span.start as usize);
    e.emit_element(el);
    e.sync_line(el.span.end as usize);
    let out = e.out;
    replace_jsx(collector, el.span, out);
}

/// Lowers a JSX fragment (`<>...</>`) into `__rune_jsx(__rune_frag, null, ...)` while preserving
/// 1:1 line numbers across its span.
pub(super) fn visit_fragment<'a>(collector: &mut Collector<'_>, frag: &JSXFragment<'a>) {
    let mut e = Emitter::new(collector, frag.span.start as usize);
    e.emit_fragment(frag);
    e.sync_line(frag.span.end as usize);
    let out = e.out;
    replace_jsx(collector, frag.span, out);
}

struct Emitter<'c, 's> {
    collector: &'c mut Collector<'s>,
    root_start: usize,
    scanned_pos: usize,
    scanned_newlines: usize,
    emitted_newlines: usize,
    out: String,
}

impl<'c, 's> Emitter<'c, 's> {
    fn new(collector: &'c mut Collector<'s>, root_start: usize) -> Self {
        let mut out = String::with_capacity(64);
        if root_start > 0 && is_ident_continue(collector.source.as_bytes()[root_start - 1]) {
            out.push(' ');
        }
        Emitter {
            collector,
            root_start,
            scanned_pos: root_start,
            scanned_newlines: 0,
            emitted_newlines: 0,
            out,
        }
    }

    /// Emits `'\n'` until the emitted newline count catches up to `source[root_start..pos]`.
    fn sync_line(&mut self, pos: usize) {
        let clamped = pos.clamp(self.root_start, self.collector.source.len());
        if clamped > self.scanned_pos {
            self.scanned_newlines += self.collector.source[self.scanned_pos..clamped]
                .bytes()
                .filter(|&b| b == b'\n')
                .count();
            self.scanned_pos = clamped;
        }
        while self.emitted_newlines < self.scanned_newlines {
            self.out.push('\n');
            self.emitted_newlines += 1;
        }
    }

    fn push_lowered_expr(&mut self, expr: &Expression<'_>) {
        let wrap_parens = matches!(expr, Expression::SequenceExpression(_));
        let span = expr.span();
        self.sync_line(span.start as usize);
        let lowered = self.collector.lower_expression(expr);
        let lowered_nl = lowered.bytes().filter(|&b| b == b'\n').count();
        let end = (span.end as usize).clamp(self.scanned_pos, self.collector.source.len());
        let orig_nl = self.collector.source[self.scanned_pos..end]
            .bytes()
            .filter(|&b| b == b'\n')
            .count();
        debug_assert_eq!(
            lowered_nl, orig_nl,
            "lowered JSX expression changed line count"
        );
        self.scanned_pos = end;
        self.scanned_newlines += orig_nl;
        self.emitted_newlines += lowered_nl;
        if wrap_parens {
            self.out.push('(');
            self.out.push_str(&lowered);
            self.out.push(')');
        } else {
            self.out.push_str(&lowered);
        }
    }

    fn emit_element(&mut self, el: &JSXElement<'_>) {
        if self.collector.error.is_some() {
            return;
        }
        self.sync_line(el.span.start as usize);
        let attrs = &el.opening_element.attributes;
        if is_hoistable_tag(&el.opening_element.name)
            && let Some(split) = split_static_attrs(attrs)
        {
            let tmpl = self.collector.intern_template(split.template);
            if split.dynamic.is_empty() {
                self.out.push_str("__rune_jsx(");
                emit_element_name(&el.opening_element.name, &mut self.out);
                self.out.push_str(", ");
                self.out.push_str(&tmpl);
            } else {
                self.out.push_str("__rune_jsx_s(");
                emit_element_name(&el.opening_element.name, &mut self.out);
                self.out.push_str(", ");
                self.out.push_str(&tmpl);
                self.out.push_str(", { ");
                for (out_i, &attr_i) in split.dynamic.iter().enumerate() {
                    if out_i > 0 {
                        self.out.push_str(", ");
                    }
                    self.emit_attribute_item(&attrs[attr_i]);
                }
                self.out.push_str(" }");
            }
            self.emit_children(&el.children);
            self.sync_line(el.span.end as usize);
            self.out.push(')');
            return;
        }
        self.out.push_str("__rune_jsx(");
        emit_element_name(&el.opening_element.name, &mut self.out);
        self.out.push_str(", ");
        self.emit_attributes(attrs);
        self.emit_children(&el.children);
        self.sync_line(el.span.end as usize);
        self.out.push(')');
    }

    fn emit_fragment(&mut self, frag: &JSXFragment<'_>) {
        if self.collector.error.is_some() {
            return;
        }
        self.sync_line(frag.span.start as usize);
        self.out.push_str("__rune_jsx(__rune_frag, null");
        self.emit_children(&frag.children);
        self.sync_line(frag.span.end as usize);
        self.out.push(')');
    }

    fn emit_attributes(&mut self, attrs: &[JSXAttributeItem<'_>]) {
        if attrs.is_empty() {
            self.out.push_str("null");
            return;
        }
        self.out.push_str("{ ");
        for (i, item) in attrs.iter().enumerate() {
            if i > 0 {
                self.out.push_str(", ");
            }
            self.emit_attribute_item(item);
        }
        self.out.push_str(" }");
    }

    fn emit_attribute_item(&mut self, item: &JSXAttributeItem<'_>) {
        self.sync_line(item.span().start as usize);
        match item {
            JSXAttributeItem::SpreadAttribute(spread) => {
                self.out.push_str("...");
                self.push_lowered_expr(&spread.argument);
            }
            JSXAttributeItem::Attribute(attr) => {
                emit_attr_key(&attr.name, &mut self.out);
                self.out.push_str(": ");
                match &attr.value {
                    None => self.out.push_str("true"),
                    Some(JSXAttributeValue::StringLiteral(s)) => {
                        let lit = str_lit(s);
                        let decoded = decode_jsx_entities(&lit);
                        self.out.push_str(&js_string_literal(&decoded));
                    }
                    Some(JSXAttributeValue::ExpressionContainer(c)) => {
                        if let Some(expr) = c.expression.as_expression() {
                            self.push_lowered_expr(expr);
                        } else {
                            self.out.push_str("undefined");
                        }
                    }
                    Some(JSXAttributeValue::Element(child_el)) => {
                        self.emit_element(child_el);
                    }
                    Some(JSXAttributeValue::Fragment(child_frag)) => {
                        self.emit_fragment(child_frag);
                    }
                }
            }
        }
    }

    fn emit_children(&mut self, children: &[JSXChild<'_>]) {
        for child in children {
            match child {
                JSXChild::Text(t) => {
                    if let Some(cleaned) = clean_jsx_text(t.value.as_str()) {
                        self.out.push_str(", ");
                        let text_pos = first_non_ws_pos(self.collector.source, t.span);
                        self.sync_line(text_pos);
                        self.out.push_str(&js_string_literal(&cleaned));
                    }
                }
                JSXChild::ExpressionContainer(c) => {
                    if let Some(expr) = c.expression.as_expression() {
                        self.out.push_str(", ");
                        self.push_lowered_expr(expr);
                    }
                }
                JSXChild::Element(child_el) => {
                    self.out.push_str(", ");
                    self.emit_element(child_el);
                }
                JSXChild::Fragment(child_frag) => {
                    self.out.push_str(", ");
                    self.emit_fragment(child_frag);
                }
                JSXChild::Spread(spread) => {
                    self.out.push_str(", ");
                    self.sync_line(spread.span.start as usize);
                    self.out.push_str("...");
                    self.push_lowered_expr(&spread.expression);
                }
            }
        }
    }
}

fn first_non_ws_pos(source: &str, span: Span) -> usize {
    let start = (span.start as usize).min(source.len());
    let end = (span.end as usize).min(source.len());
    let slice = &source[start..end];
    match slice.find(|c: char| !matches!(c, ' ' | '\t' | '\n' | '\r')) {
        Some(rel) => start + rel,
        None => start,
    }
}

fn emit_element_name(name: &JSXElementName<'_>, out: &mut String) {
    match name {
        JSXElementName::Identifier(id) => {
            out.push_str(&js_string_literal(id.name.as_str()));
        }
        JSXElementName::IdentifierReference(id) => {
            out.push_str(id.name.as_str());
        }
        JSXElementName::NamespacedName(ns) => {
            let full = [ns.namespace.name.as_str(), ":", ns.name.name.as_str()].concat();
            out.push_str(&js_string_literal(&full));
        }
        JSXElementName::MemberExpression(mem) => {
            emit_member_expr(mem, out);
        }
        JSXElementName::ThisExpression(_) => {
            out.push_str("this");
        }
    }
}

fn emit_member_expr(mem: &JSXMemberExpression<'_>, out: &mut String) {
    match &mem.object {
        JSXMemberExpressionObject::IdentifierReference(id) => out.push_str(id.name.as_str()),
        JSXMemberExpressionObject::MemberExpression(inner) => emit_member_expr(inner, out),
        JSXMemberExpressionObject::ThisExpression(_) => out.push_str("this"),
    }
    out.push('.');
    out.push_str(mem.property.name.as_str());
}

fn emit_attr_key(name: &JSXAttributeName<'_>, out: &mut String) {
    emit_key_str(&attr_key_str(name), out);
}

fn is_hoistable_tag(name: &JSXElementName<'_>) -> bool {
    matches!(
        name,
        JSXElementName::Identifier(id)
            if !matches!(
                id.name.as_str(),
                "virtualList" | "h" | "Fragment" | "each" | "hex"
            )
    )
}

struct SplitAttrs {
    template: String,
    dynamic: Vec<usize>,
}

fn split_static_attrs(attrs: &[JSXAttributeItem<'_>]) -> Option<SplitAttrs> {
    if attrs.is_empty() {
        return None;
    }
    let mut parsed: Vec<(&JSXAttribute<'_>, Cow<'_, str>)> = Vec::with_capacity(attrs.len());
    for item in attrs {
        let JSXAttributeItem::Attribute(attr) = item else {
            return None;
        };
        let key = attr_key_str(&attr.name);
        if key == "__proto__" {
            return None;
        }
        parsed.push((attr, key));
    }
    let mut static_entries: Vec<(&str, String)> = Vec::new();
    let mut dynamic: Vec<usize> = Vec::new();
    let mut dynamic_aliases = 0u16;
    for (i, (attr, key)) in parsed.iter().enumerate() {
        let key = key.as_ref();
        let mask = alias_mask(key);
        let duplicated = parsed
            .iter()
            .enumerate()
            .any(|(j, (_, other))| j != i && other.as_ref() == key);
        if !duplicated
            && mask & dynamic_aliases == 0
            && let Some(val) = static_attr_value(attr.value.as_ref())
        {
            static_entries.push((key, val));
        } else {
            dynamic.push(i);
            dynamic_aliases |= mask;
        }
    }
    if static_entries.is_empty() {
        return None;
    }
    let mut seen_aliases = 0u16;
    let mut alias_overlap = false;
    for &(key, _) in &static_entries {
        let mask = alias_mask(key);
        if seen_aliases & mask != 0 {
            alias_overlap = true;
            break;
        }
        seen_aliases |= mask;
    }
    if !alias_overlap {
        static_entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
    }
    let mut template = String::from("{ ");
    for (i, (key, val)) in static_entries.iter().enumerate() {
        if i > 0 {
            template.push_str(", ");
        }
        emit_key_str(key, &mut template);
        template.push_str(": ");
        template.push_str(val);
    }
    template.push_str(" }");
    Some(SplitAttrs { template, dynamic })
}

/// Bitmask of order-sensitive shorthand slots mutated eagerly by `ui::props::decode`.
fn alias_mask(key: &str) -> u16 {
    const PL: u16 = 1 << 0;
    const PR: u16 = 1 << 1;
    const PT: u16 = 1 << 2;
    const PB: u16 = 1 << 3;
    const ML: u16 = 1 << 4;
    const MR: u16 = 1 << 5;
    const MT: u16 = 1 << 6;
    const MB: u16 = 1 << 7;
    const WRAP: u16 = 1 << 8;
    match key {
        "pl" => PL,
        "pr" => PR,
        "px" => PL | PR,
        "pt" => PT,
        "pb" => PB,
        "py" => PT | PB,
        "ml" => ML,
        "mr" => MR,
        "mx" => ML | MR,
        "mt" => MT,
        "mb" => MB,
        "my" => MT | MB,
        "m" => ML | MR | MT | MB,
        "wrap" | "noWrap" => WRAP,
        _ => 0,
    }
}

fn static_attr_value(value: Option<&JSXAttributeValue<'_>>) -> Option<String> {
    match value {
        None => Some("true".to_owned()),
        Some(JSXAttributeValue::StringLiteral(s)) => {
            let lit = str_lit(s);
            let decoded = decode_jsx_entities(&lit);
            Some(js_string_literal(&decoded))
        }
        Some(JSXAttributeValue::ExpressionContainer(c)) => {
            let mut expr = c.expression.as_expression()?;
            while let Expression::ParenthesizedExpression(p) = expr {
                expr = &p.expression;
            }
            static_expr_value(expr)
        }
        Some(JSXAttributeValue::Element(_) | JSXAttributeValue::Fragment(_)) => None,
    }
}

fn static_expr_value(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::StringLiteral(s) => Some(js_string_literal(&str_lit(s))),
        Expression::BooleanLiteral(b) => Some(if b.value { "true" } else { "false" }.to_owned()),
        Expression::NullLiteral(_) => Some("null".to_owned()),
        Expression::NumericLiteral(n) => format_js_number(n.value),
        Expression::UnaryExpression(u)
            if matches!(
                u.operator,
                UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus
            ) =>
        {
            let mut arg = &u.argument;
            while let Expression::ParenthesizedExpression(p) = arg {
                arg = &p.expression;
            }
            let Expression::NumericLiteral(n) = arg else {
                return None;
            };
            let val = if u.operator == UnaryOperator::UnaryNegation {
                -n.value
            } else {
                n.value
            };
            format_js_number(val)
        }
        _ => None,
    }
}

fn format_js_number(n: f64) -> Option<String> {
    if !n.is_finite() {
        return None;
    }
    if n == 0.0 {
        return Some(if n.is_sign_negative() { "-0" } else { "0" }.to_owned());
    }
    let abs = n.abs();
    if (1e-6..1e21).contains(&abs) {
        Some(n.to_string())
    } else {
        Some(format!("{n:e}"))
    }
}

fn attr_key_str<'a>(name: &'a JSXAttributeName<'a>) -> Cow<'a, str> {
    match name {
        JSXAttributeName::Identifier(id) => Cow::Borrowed(id.name.as_str()),
        JSXAttributeName::NamespacedName(ns) => {
            Cow::Owned([ns.namespace.name.as_str(), ":", ns.name.name.as_str()].concat())
        }
    }
}

fn emit_key_str(s: &str, out: &mut String) {
    let b = s.as_bytes();
    if !b.is_empty() && is_ident_start(b[0]) && b[1..].iter().all(|&c| is_ident_continue(c)) {
        out.push_str(s);
    } else {
        out.push_str(&js_string_literal(s));
    }
}

/// Collapses multi-line indentation in JSX text children following the React/Babel JSX spec,
/// then decodes JSX HTML character entities. Returns `None` if the result is empty.
fn clean_jsx_text(raw: &str) -> Option<Cow<'_, str>> {
    if !raw.contains(['\n', '\r', '\t']) {
        return (!raw.is_empty()).then(|| decode_jsx_entities(raw));
    }
    let lines: Vec<&str> = split_jsx_lines(raw);
    let last = lines.len().saturating_sub(1);
    let mut out = String::with_capacity(raw.len());
    let mut wrote_any = false;
    for (i, line) in lines.into_iter().enumerate() {
        let owned;
        let mut s = if line.contains('\t') {
            owned = line.replace('\t', " ");
            owned.as_str()
        } else {
            line
        };
        if i > 0 {
            s = s.trim_start_matches(' ');
        }
        if i < last {
            s = s.trim_end_matches(' ');
        }
        if s.is_empty() {
            continue;
        }
        if wrote_any {
            out.push(' ');
        }
        out.push_str(&decode_jsx_entities(s));
        wrote_any = true;
    }
    wrote_any.then_some(Cow::Owned(out))
}

fn split_jsx_lines(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                out.push(&raw[start..i]);
                i += 1;
                if i < bytes.len() && bytes[i] == b'\n' {
                    i += 1;
                }
                start = i;
            }
            b'\n' => {
                out.push(&raw[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    out.push(&raw[start..]);
    out
}

/// Decodes standard JSX HTML character references (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`,
/// `&nbsp;`, numeric `&#ddd;`, and hex `&#xhhh;`). Unknown references pass through unchanged.
fn decode_jsx_entities(s: &str) -> Cow<'_, str> {
    let mut decoded = None;
    let mut copied_until = 0;
    for (amp, _) in s.match_indices('&') {
        let after = &s[amp + 1..];
        // Entity names are at most 12 bytes; the ASCII semicolon is a UTF-8 boundary.
        let Some(semi) = after.bytes().take(13).position(|b| b == b';') else { continue };
        if let Some(ch) = decode_entity(&after[..semi]) {
            let out = decoded.get_or_insert_with(|| String::with_capacity(s.len()));
            out.push_str(&s[copied_until..amp]);
            out.push(ch);
            copied_until = amp + semi + 2;
        }
    }
    match decoded {
        Some(mut out) => {
            out.push_str(&s[copied_until..]);
            Cow::Owned(out)
        }
        None => Cow::Borrowed(s),
    }
}

fn decode_entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{00A0}'),
        "middot" => Some('\u{00B7}'),
        "bull" => Some('\u{2022}'),
        "hellip" => Some('\u{2026}'),
        "copy" => Some('\u{00A9}'),
        "times" => Some('\u{00D7}'),
        "deg" => Some('\u{00B0}'),
        "trade" => Some('\u{2122}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "ldquo" => Some('\u{201C}'),
        "rdquo" => Some('\u{201D}'),
        "mdash" => Some('\u{2014}'),
        "ndash" => Some('\u{2013}'),
        "rarr" => Some('\u{2192}'),
        "larr" => Some('\u{2190}'),
        _ if name.starts_with('#') => {
            let num = &name[1..];
            let code = if let Some(hex) = num.strip_prefix(['x', 'X']) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                num.parse::<u32>().ok()?
            };
            char::from_u32(code)
        }
        _ => None,
    }
}

#[cfg(all(test, feature = "runtime"))]
#[path = "jsx_tests.rs"]
mod tests;

#[cfg(all(test, feature = "runtime"))]
#[path = "jsx_hoist_tests.rs"]
mod hoist_tests;
