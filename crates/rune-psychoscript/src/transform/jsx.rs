//! Line-number-preserving JSX lowering for `.tsx` and `.jsx` files.
//!
//! Lowers JSX elements (`<box gap={8}><text>Hi {name}</text></box>`) and fragments (`<>...</>`)
//! into `__rune_jsx(tag, props, ...children)` calls while keeping every attribute, child element,
//! and embedded JS/TS expression on its exact 1:1 original source line so stack traces and error
//! cards point directly to the author's `.tsx` / `.jsx` line.

use std::borrow::Cow;
use std::fmt::Write as _;

use oxc_ast::ast::{
    Expression, JSXAttributeItem, JSXAttributeName, JSXAttributeValue, JSXChild, JSXElement,
    JSXElementName, JSXFragment, JSXMemberExpression, JSXMemberExpressionObject,
};
use oxc_ast_visit::Visit;
use oxc_span::{GetSpan, Span};
use oxc_syntax::operator::UnaryOperator;

use super::{Collector, MAX_NESTING};
use super::text::{
    apply_edits_into, is_ident_continue, is_ident_start, str_lit, write_js_string_literal,
};

/// Sentinel `KeySpan::rank` value marking a duplicate attribute key in the active element.
const DUP_KEY_RANK: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct KeySpan {
    off: usize,
    len: usize,
    /// Dense lexicographical rank among unique keys, or [`DUP_KEY_RANK`] when duplicated.
    rank: u32,
}

#[derive(Default)]
pub(super) struct JsxAttrScratch {
    /// Pooled attribute keys and formatted static values for the active `split_static_attrs` call.
    buf: String,
    /// Key spans in `buf` plus duplicate/sort rank for each attribute in the active element.
    keys: Vec<KeySpan>,
    /// Pooled index permutation sorted by key slice to detect duplicates and rank keys in O(A log A).
    key_order: Vec<usize>,
    /// `(key_idx, val_off, val_len)` spans in `buf` for hoisted static attributes.
    entries: Vec<(usize, usize, usize)>,
    /// Reused buffer holding the formatted `{ ... }` hoisted template object.
    template: String,
    /// LIFO stack of dynamic attribute indices so nested JSX inside attribute values cannot
    /// clobber an enclosing element's pending indices.
    dynamic: Vec<usize>,
}

impl Collector<'_> {
    /// Streams a single JS/TS/JSX expression into `out` while preserving its internal line breaks
    /// and running all TypeScript erasure and nested JSX lowering inside it.
    fn lower_expression_into(&mut self, expr: &Expression<'_>, out: &mut String) {
        let span = expr.span();
        let base = span.start as usize;
        let end = span.end as usize;
        let mark = self.edits.len();
        let arena_mark = self.arena.len();
        // `Collector` only appends to `self.edits` and `self.arena` during traversal, while each
        // `Emitter` writes into its own `String`. Nested JSX expressions therefore push, apply,
        // and truncate above `(mark, arena_mark)` in strict LIFO order without touching outer data.
        self.visit_expression(expr);
        if self.error.is_some() {
            self.edits.truncate(mark);
            self.arena.truncate(arena_mark);
            return;
        }
        let slice = &self.source[base..end];
        if self.edits.len() == mark {
            self.arena.truncate(arena_mark);
            out.push_str(slice);
            return;
        }
        apply_edits_into(slice, base, &mut self.edits[mark..], &self.arena, out);
        self.edits.truncate(mark);
        self.arena.truncate(arena_mark);
    }
}

fn replace_jsx(collector: &mut Collector<'_>, span: Span, lowered: &str) {
    collector.push_str_edit(span.start as usize, span.end as usize, lowered);
}

/// Lowers a JSX element into `__rune_jsx(...)` while preserving 1:1 line numbers across its span.
pub(super) fn visit_element<'a>(collector: &mut Collector<'_>, el: &JSXElement<'a>) {
    let mut e = Emitter::new(collector, el.span.start as usize);
    e.emit_element(el);
    if e.collector.error.is_some() {
        return;
    }
    e.sync_line(el.span.end as usize);
    let out = e.out;
    replace_jsx(collector, el.span, &out);
}

/// Lowers a JSX fragment (`<>...</>`) into `__rune_jsx(__rune_frag, null, ...)` while preserving
/// 1:1 line numbers across its span.
pub(super) fn visit_fragment<'a>(collector: &mut Collector<'_>, frag: &JSXFragment<'a>) {
    let mut e = Emitter::new(collector, frag.span.start as usize);
    e.emit_fragment(frag);
    if e.collector.error.is_some() {
        return;
    }
    e.sync_line(frag.span.end as usize);
    let out = e.out;
    replace_jsx(collector, frag.span, &out);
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
        if wrap_parens {
            self.out.push('(');
        }
        #[cfg(debug_assertions)]
        let out_start = self.out.len();
        self.collector.lower_expression_into(expr, &mut self.out);
        if self.collector.error.is_some() {
            return;
        }
        let end = (span.end as usize).clamp(self.scanned_pos, self.collector.source.len());
        let orig_nl = self.collector.source[self.scanned_pos..end]
            .bytes()
            .filter(|&b| b == b'\n')
            .count();
        #[cfg(debug_assertions)]
        {
            let lowered_nl = self.out[out_start..]
                .bytes()
                .filter(|&b| b == b'\n')
                .count();
            debug_assert_eq!(
                lowered_nl, orig_nl,
                "lowered JSX expression changed line count"
            );
        }
        if wrap_parens {
            self.out.push(')');
        }
        self.scanned_pos = end;
        self.scanned_newlines += orig_nl;
        self.emitted_newlines += orig_nl;
    }

    fn emit_element(&mut self, el: &JSXElement<'_>) {
        if !self.collector.enter_depth(el.span) {
            return;
        }
        self.emit_element_inner(el);
        self.collector.leave_depth();
    }

    fn emit_element_inner(&mut self, el: &JSXElement<'_>) {
        self.sync_line(el.span.start as usize);
        let attrs = &el.opening_element.attributes;
        if is_hoistable_tag(&el.opening_element.name)
            && let Some(dyn_start) = split_static_attrs(attrs, &mut self.collector.attr_scratch)
        {
            let template = std::mem::take(&mut self.collector.attr_scratch.template);
            let id = self.collector.intern_template(&template);
            self.collector.attr_scratch.template = template;
            self.out.push_str("__rune_jsx_s(");
            self.emit_element_name(&el.opening_element.name);
            if self.collector.error.is_some() {
                self.collector.attr_scratch.dynamic.truncate(dyn_start);
                return;
            }
            self.out.push_str(", ");
            let prefix = self.collector.template_prefix();
            write!(self.out, "{prefix}{id}").ok();
            let dyn_end = self.collector.attr_scratch.dynamic.len();
            if dyn_start == dyn_end {
                self.out.push_str(", null");
            } else {
                self.out.push_str(", { ");
                for idx in dyn_start..dyn_end {
                    if self.collector.error.is_some() {
                        break;
                    }
                    if idx > dyn_start {
                        self.out.push_str(", ");
                    }
                    let attr_i = self.collector.attr_scratch.dynamic[idx];
                    self.emit_attribute_item(&attrs[attr_i]);
                }
                self.out.push_str(" }");
            }
            self.collector.attr_scratch.dynamic.truncate(dyn_start);
            self.emit_children(&el.children);
            if self.collector.error.is_none() {
                self.sync_line(el.span.end as usize);
                self.out.push(')');
            }
            return;
        }
        self.out.push_str("__rune_jsx(");
        self.emit_element_name(&el.opening_element.name);
        if self.collector.error.is_some() {
            return;
        }
        self.out.push_str(", ");
        self.emit_attributes(attrs);
        self.emit_children(&el.children);
        if self.collector.error.is_none() {
            self.sync_line(el.span.end as usize);
            self.out.push(')');
        }
    }

    fn emit_fragment(&mut self, frag: &JSXFragment<'_>) {
        if !self.collector.enter_depth(frag.span) {
            return;
        }
        self.sync_line(frag.span.start as usize);
        self.out.push_str("__rune_jsx(__rune_frag, null");
        self.emit_children(&frag.children);
        if self.collector.error.is_none() {
            self.sync_line(frag.span.end as usize);
            self.out.push(')');
        }
        self.collector.leave_depth();
    }

    fn emit_element_name(&mut self, name: &JSXElementName<'_>) {
        match name {
            JSXElementName::Identifier(id) => {
                write_js_string_literal(id.name.as_str(), &mut self.out);
            }
            JSXElementName::IdentifierReference(id) => {
                self.out.push_str(id.name.as_str());
            }
            JSXElementName::NamespacedName(ns) => {
                let full = [ns.namespace.name.as_str(), ":", ns.name.name.as_str()].concat();
                write_js_string_literal(&full, &mut self.out);
            }
            JSXElementName::MemberExpression(mem) => {
                self.emit_member_expr(mem);
            }
            JSXElementName::ThisExpression(_) => {
                self.out.push_str("this");
            }
        }
    }

    fn emit_member_expr(&mut self, mem: &JSXMemberExpression<'_>) {
        let mut props = Vec::with_capacity(4);
        let mut cur = mem;
        let base = loop {
            if self.collector.depth.saturating_add(props.len() as u32) >= MAX_NESTING {
                self.collector.reject_nesting(cur.span);
                return;
            }
            props.push(cur.property.name.as_str());
            match &cur.object {
                JSXMemberExpressionObject::IdentifierReference(id) => break id.name.as_str(),
                JSXMemberExpressionObject::ThisExpression(_) => break "this",
                JSXMemberExpressionObject::MemberExpression(inner) => cur = inner,
            }
        };
        self.out.push_str(base);
        for prop in props.into_iter().rev() {
            self.out.push('.');
            self.out.push_str(prop);
        }
    }

    fn emit_attributes(&mut self, attrs: &[JSXAttributeItem<'_>]) {
        if attrs.is_empty() {
            self.out.push_str("null");
            return;
        }
        self.out.push_str("{ ");
        for (i, item) in attrs.iter().enumerate() {
            if self.collector.error.is_some() {
                break;
            }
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
                        write_js_string_literal(&decoded, &mut self.out);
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
            if self.collector.error.is_some() {
                break;
            }
            match child {
                JSXChild::Text(t) => {
                    if let Some(cleaned) = clean_jsx_text(t.value.as_str()) {
                        self.out.push_str(", ");
                        let text_pos = first_non_ws_pos(self.collector.source, t.span);
                        self.sync_line(text_pos);
                        write_js_string_literal(&cleaned, &mut self.out);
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

fn split_static_attrs(
    attrs: &[JSXAttributeItem<'_>],
    scratch: &mut JsxAttrScratch,
) -> Option<usize> {
    if attrs.is_empty() {
        return None;
    }
    scratch.buf.clear();
    scratch.keys.clear();
    scratch.entries.clear();
    let dyn_start = scratch.dynamic.len();
    for item in attrs {
        let JSXAttributeItem::Attribute(attr) = item else {
            return None;
        };
        let off = scratch.buf.len();
        push_attr_key(&attr.name, &mut scratch.buf);
        let len = scratch.buf.len() - off;
        if &scratch.buf[off..off + len] == "__proto__" {
            return None;
        }
        scratch.keys.push(KeySpan { off, len, rank: 0 });
    }
    if scratch.keys.len() > 1 {
        scratch.key_order.clear();
        scratch.key_order.extend(0..scratch.keys.len());
        let buf = scratch.buf.as_str();
        let keys = scratch.keys.as_slice();
        scratch.key_order.sort_unstable_by(|&a, &b| {
            let ka = keys[a];
            let kb = keys[b];
            buf[ka.off..ka.off + ka.len].cmp(&buf[kb.off..kb.off + kb.len])
        });
        let first = scratch.key_order[0];
        scratch.keys[first].rank = 0;
        for pos in 1..scratch.key_order.len() {
            let prev = scratch.key_order[pos - 1];
            let cur = scratch.key_order[pos];
            let kp = scratch.keys[prev];
            let kc = scratch.keys[cur];
            if scratch.buf[kp.off..kp.off + kp.len] == scratch.buf[kc.off..kc.off + kc.len] {
                scratch.keys[prev].rank = DUP_KEY_RANK;
                scratch.keys[cur].rank = DUP_KEY_RANK;
            } else {
                debug_assert!(pos < DUP_KEY_RANK as usize);
                scratch.keys[cur].rank =
                    u32::try_from(pos).expect("JSX attribute count exceeds u32::MAX");
            }
        }
    }
    let mut dynamic_aliases = 0u16;
    for (i, item) in attrs.iter().enumerate() {
        let JSXAttributeItem::Attribute(attr) = item else {
            scratch.dynamic.truncate(dyn_start);
            return None;
        };
        let key_span = scratch.keys[i];
        let key = &scratch.buf[key_span.off..key_span.off + key_span.len];
        let mask = alias_mask(key);
        let duplicated = key_span.rank == DUP_KEY_RANK;
        if !duplicated && mask & dynamic_aliases == 0 {
            let v_off = scratch.buf.len();
            if write_static_attr_value(attr.value.as_ref(), &mut scratch.buf) {
                let v_len = scratch.buf.len() - v_off;
                scratch.entries.push((i, v_off, v_len));
                continue;
            }
            scratch.buf.truncate(v_off);
        }
        scratch.dynamic.push(i);
        dynamic_aliases |= mask;
    }
    if scratch.entries.is_empty() {
        scratch.dynamic.truncate(dyn_start);
        return None;
    }
    let mut seen_aliases = 0u16;
    let mut alias_overlap = false;
    for &(k_idx, _, _) in &scratch.entries {
        let key_span = scratch.keys[k_idx];
        let mask = alias_mask(&scratch.buf[key_span.off..key_span.off + key_span.len]);
        if seen_aliases & mask != 0 {
            alias_overlap = true;
            break;
        }
        seen_aliases |= mask;
    }
    if !alias_overlap {
        let keys = scratch.keys.as_slice();
        scratch
            .entries
            .sort_unstable_by_key(|&(k_idx, _, _)| keys[k_idx].rank);
    }
    scratch.template.clear();
    scratch.template.push_str("{ ");
    for (i, &(k_idx, v_off, v_len)) in scratch.entries.iter().enumerate() {
        if i > 0 {
            scratch.template.push_str(", ");
        }
        let key_span = scratch.keys[k_idx];
        emit_key_str(
            &scratch.buf[key_span.off..key_span.off + key_span.len],
            &mut scratch.template,
        );
        scratch.template.push_str(": ");
        scratch
            .template
            .push_str(&scratch.buf[v_off..v_off + v_len]);
    }
    scratch.template.push_str(" }");
    Some(dyn_start)
}

fn push_attr_key(name: &JSXAttributeName<'_>, out: &mut String) {
    match name {
        JSXAttributeName::Identifier(id) => out.push_str(id.name.as_str()),
        JSXAttributeName::NamespacedName(ns) => {
            out.push_str(ns.namespace.name.as_str());
            out.push(':');
            out.push_str(ns.name.name.as_str());
        }
    }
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

fn write_static_attr_value(value: Option<&JSXAttributeValue<'_>>, out: &mut String) -> bool {
    match value {
        None => {
            out.push_str("true");
            true
        }
        Some(JSXAttributeValue::StringLiteral(s)) => {
            let lit = str_lit(s);
            let decoded = decode_jsx_entities(&lit);
            write_js_string_literal(&decoded, out);
            true
        }
        Some(JSXAttributeValue::ExpressionContainer(c)) => {
            let Some(mut expr) = c.expression.as_expression() else {
                return false;
            };
            while let Expression::ParenthesizedExpression(p) = expr {
                expr = &p.expression;
            }
            write_static_expr_value(expr, out)
        }
        Some(JSXAttributeValue::Element(_) | JSXAttributeValue::Fragment(_)) => false,
    }
}

fn write_static_expr_value(expr: &Expression<'_>, out: &mut String) -> bool {
    match expr {
        Expression::StringLiteral(s) => {
            write_js_string_literal(&str_lit(s), out);
            true
        }
        Expression::BooleanLiteral(b) => {
            out.push_str(if b.value { "true" } else { "false" });
            true
        }
        Expression::NullLiteral(_) => {
            out.push_str("null");
            true
        }
        Expression::NumericLiteral(n) => write_js_number(n.value, out),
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
                return false;
            };
            let val = if u.operator == UnaryOperator::UnaryNegation {
                -n.value
            } else {
                n.value
            };
            write_js_number(val, out)
        }
        _ => false,
    }
}

fn write_js_number(n: f64, out: &mut String) -> bool {
    if !n.is_finite() {
        return false;
    }
    if n == 0.0 {
        out.push_str(if n.is_sign_negative() { "-0" } else { "0" });
        return true;
    }
    let abs = n.abs();
    if (1e-6..1e21).contains(&abs) {
        write!(out, "{n}").ok();
    } else {
        write!(out, "{n:e}").ok();
    }
    true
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
        write_js_string_literal(s, out);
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
