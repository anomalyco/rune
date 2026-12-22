//! The flowchart chain lexer: node references with their bracketed or `@{ shape: … }` labels and
//! shapes, `&` groups, and links with their heads, line kinds, lengths, ids, and labels. Shared
//! with block diagrams through the re-exports in [`super`].

use std::borrow::Cow;

use super::Link;
use crate::layout::draw::{Head, Line, NodeShape};
use crate::layout::layered::MAX_MINLEN;
use crate::{Cur, clean, clean_quoted};

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free across lanes).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

#[inline]
fn find_any3(bytes: &[u8], a: u8, b: u8, c: u8) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mask = eq_byte(w, a) | eq_byte(w, b) | eq_byte(w, c);
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    chunks.len() * 8 + tail.iter().copied().position(|x| x == a || x == b || x == c).unwrap_or(tail.len())
}

/// Returns the byte index immediately past the closing unescaped `"` from `i`, or `None`.
#[inline]
fn skip_quoted(s: &str, mut i: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    while i < bytes.len() {
        i += find_any3(&bytes[i..], b'"', b'\\', b'\\');
        if i >= bytes.len() { return None; }
        if bytes[i] == b'"' { return Some(i + 1); }
        i += 1 + s[i + 1..].chars().next()?.len_utf8();
    }
    None
}

/// A node as written in a chain: its id, its shape and label if given, and a `:::class`.
pub(super) struct NodeRef<'a> {
    pub(super) id: &'a str,
    pub(super) shape: Option<(Option<String>, NodeShape)>,
    pub(super) class: Option<&'a str>,
}

pub(super) fn group_into<'a>(c: &mut Cur<'a>, out: &mut Vec<NodeRef<'a>>) -> Option<()> {
    let saved = out.len();
    out.push(node_ref(c)?);
    loop {
        c.skip_ws();
        if !c.eat("&") {
            return Some(());
        }
        c.skip_ws();
        let Some(item) = node_ref(c) else {
            out.truncate(saved);
            return None;
        };
        out.push(item);
    }
}

fn node_ref<'a>(c: &mut Cur<'a>) -> Option<NodeRef<'a>> {
    let id = ident_str(c)?;
    let shape = shape(c);
    let class = if c.eat(":::") { Some(ident_str(c)?) } else { None };
    Some(NodeRef { id, shape, class })
}

pub(super) fn ident_str<'a>(c: &mut Cur<'a>) -> Option<&'a str> {
    let (bytes, start) = (c.s.as_bytes(), c.i);
    let mut i = start;
    let ascii = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    while i < bytes.len() {
        let b = bytes[i];
        if ascii(b) {
            i += 1;
        } else if b == b'-' && i > start && bytes.get(i + 1).is_some_and(|&n| {
            if n < 0x80 { ascii(n) } else { c.s[i + 1..].chars().next().is_some_and(char::is_alphanumeric) }
        }) {
            i += 1;
        } else if b >= 0x80 {
            let Some(ch) = c.s[i..].chars().next() else { break; };
            if !ch.is_alphanumeric() { break; }
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    c.i = i;
    (i > start).then_some(&c.s[start..i])
}

pub(crate) fn ident(c: &mut Cur) -> Option<String> {
    ident_str(c).map(str::to_owned)
}

const SHAPES: &[(&str, &str, NodeShape)] = &[
    ("(((", ")))", NodeShape::DoubleCircle),
    ("([", "])", NodeShape::Stadium),
    ("[[", "]]", NodeShape::Subroutine),
    ("[(", ")]", NodeShape::Cylinder),
    ("((", "))", NodeShape::Circle),
    ("{{", "}}", NodeShape::Hexagon),
    (">", "]", NodeShape::Asymmetric),
    ("[", "]", NodeShape::Rect),
    ("(", ")", NodeShape::Round),
    ("{", "}", NodeShape::Diamond),
];

fn find_close(s: &str, open: &str, close: &str) -> Option<usize> {
    let nested = open.len() == 1 && close.len() == 1 && open != ">";
    let Some(&close_b) = close.as_bytes().first() else { return (!s.is_empty()).then_some(0); };
    let open_b = if nested { open.as_bytes()[0] } else { close_b };
    let (bytes, mut depth, mut i) = (s.as_bytes(), 1usize, 0usize);
    while i < bytes.len() {
        i += find_any3(&bytes[i..], b'"', close_b, open_b);
        if i >= bytes.len() { return None; }
        if bytes[i] == b'"' {
            i = skip_quoted(s, i + 1)?;
            continue;
        }
        if bytes[i..].starts_with(close.as_bytes()) {
            depth -= 1;
            if depth == 0 { return Some(i); }
            i += close.len();
            continue;
        }
        if nested && bytes[i] == open_b { depth += 1; }
        i += 1;
    }
    None
}

fn find_quote_end(s: &str) -> Option<(String, usize)> {
    // Fast path: a quote with no backslash before its close is one exact-size copy.
    let stop = s.find(['"', '\\'])?;
    if s.as_bytes()[stop] == b'"' {
        return Some((s[..stop].to_owned(), stop + 1));
    }
    let mut out = String::with_capacity(stop);
    let mut escaped = false;
    for (i, ch) in s.char_indices() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => return Some((out, i + 1)),
            _ => out.push(ch),
        }
    }
    None
}

fn find_unquoted(s: &str, needle: &str) -> Option<usize> {
    let Some(&needle_b) = needle.as_bytes().first() else { return (!s.is_empty()).then_some(0); };
    let (bytes, mut i) = (s.as_bytes(), 0usize);
    while i < bytes.len() {
        i += find_any3(&bytes[i..], b'"', needle_b, needle_b);
        if i >= bytes.len() { return None; }
        if bytes[i] == b'"' {
            i = skip_quoted(s, i + 1)?;
            continue;
        }
        if bytes[i..].starts_with(needle.as_bytes()) { return Some(i); }
        i += 1;
    }
    None
}

/// Mermaid v11 `@{ shape: cyl, label: "Postgres" }` node metadata. Shapes it doesn't know, and
/// parts it can't read, leave a plain rectangle.
fn parse_at_shape(c: &mut Cur) -> Option<(Option<String>, NodeShape)> {
    c.eat("@{");
    let end = find_close(c.rest(), "{", "}")?;
    let inner = &c.rest()[..end];
    let mut kind = NodeShape::Rect;
    let mut label = None;
    for (k, v) in split_top_commas(inner).into_iter().filter_map(|part| part.split_once(':')) {
        let v = v.trim();
        match k.trim() {
            "shape" => {
                let raw = v.trim_matches('"');
                let lower: Cow<'_, str> = if raw.bytes().all(|b| !b.is_ascii_uppercase()) {
                    Cow::Borrowed(raw)
                } else {
                    Cow::Owned(raw.to_ascii_lowercase())
                };
                kind = NodeShape::named(&lower).unwrap_or(NodeShape::Rect);
            }
            "label" => label = Some(clean_quoted(v)),
            // Icons and images can't be fetched, so they draw as their frame with the label.
            "form" if kind == NodeShape::Rect => {
                kind = match v.trim_matches('"') {
                    "circle" => NodeShape::Circle,
                    "rounded" => NodeShape::Round,
                    _ => NodeShape::Rect,
                }
            }
            _ => {}
        }
    }
    c.i += end + 1;
    Some((label, kind))
}

fn split_top_commas(s: &str) -> Vec<&str> {
    let (bytes, mut out, mut start, mut i) = (s.as_bytes(), Vec::new(), 0usize, 0usize);
    while i < bytes.len() {
        i += find_any3(&bytes[i..], b'"', b',', b',');
        if i >= bytes.len() { break; }
        if bytes[i] == b'"' {
            let Some(next) = skip_quoted(s, i + 1) else { break; };
            i = next;
            continue;
        }
        let seg = s[start..i].trim();
        if !seg.is_empty() { out.push(seg); }
        i += 1;
        start = i;
    }
    let tail = s[start..].trim();
    if !tail.is_empty() { out.push(tail); }
    out
}

/// A node's bracketed label and shape, `None` when it has none. An opener without its closer
/// reads as a plain rectangle holding the text as written, so `[/route]` is the label `/route`.
pub(crate) fn shape(c: &mut Cur) -> Option<(Option<String>, NodeShape)> {
    let start = c.i;
    if !c.rest().starts_with("@{") && !matches!(c.peek()?, '[' | '(' | '{' | '>') {
        return None;
    }
    exact_shape(c).or_else(|| {
        c.i = start;
        Some(loose_shape(c))
    })
}

fn exact_shape(c: &mut Cur) -> Option<(Option<String>, NodeShape)> {
    if c.rest().starts_with("@{") {
        return parse_at_shape(c);
    }
    for open in ["[/", "[\\"] {
        if c.eat(open) {
            let end = find_close(c.rest(), "[", "]")?;
            let inner = &c.rest()[..end];
            let close = inner.chars().next_back().filter(|&ch| ch == '/' || ch == '\\')?;
            let label = clean_quoted(&inner[..inner.len() - 1]);
            c.i += end + 1;
            let kind = match (open, close) {
                ("[/", '/') => NodeShape::LeanRight,
                ("[/", _) => NodeShape::TrapBottom,
                (_, '/') => NodeShape::TrapTop,
                _ => NodeShape::LeanLeft,
            };
            return Some((Some(label), kind));
        }
    }
    let &(open, close, kind) = SHAPES.iter().find(|(open, ..)| c.rest().starts_with(open))?;
    c.eat(open);
    c.skip_ws();
    let label = if c.peek() == Some('"') {
        c.bump();
        let (label, used) = find_quote_end(c.rest())?;
        c.i += used;
        c.skip_ws();
        if !c.eat(close) {
            return None;
        }
        clean(&label)
    } else {
        let end = find_close(c.rest(), open, close)?;
        let label = clean(&c.rest()[..end]);
        c.i += end + close.len();
        label
    };
    Some((Some(label), kind))
}

/// A rectangle from the opener's first bracket to its match, or to the end of the statement.
fn loose_shape(c: &mut Cur) -> (Option<String>, NodeShape) {
    let rest = c.rest();
    let at = rest.starts_with("@{");
    let (open, close) = match rest.chars().next() {
        Some('(') => ("(", ")"),
        Some('{') => ("{", "}"),
        Some('>') => (">", "]"),
        _ if at => ("{", "}"),
        _ => ("[", "]"),
    };
    let skip = if at { 2 } else { 1 };
    let body = &rest[skip..];
    let (text, used) = find_close(body, open, close).map_or((body, rest.len()), |e| (&body[..e], skip + e + 1));
    c.i += used;
    let label = clean_quoted(text);
    ((!at && !label.is_empty()).then_some(label), NodeShape::Rect)
}

fn run<'a>(c: &mut Cur<'a>) -> &'a str {
    let bytes = c.s.as_bytes();
    let start = c.i;
    let mut i = start;
    while i < bytes.len() && matches!(bytes[i], b'-' | b'=' | b'.' | b'~') {
        i += 1;
    }
    c.i = i;
    &c.s[start..i]
}

fn end_head(c: &mut Cur) -> Head {
    match c.peek() {
        Some('>') => {
            c.bump();
            Head::Arrow
        }
        Some(ch @ ('o' | 'x')) if c.peek2().is_none_or(|n| n.is_whitespace() || n == '|') => {
            c.bump();
            if ch == 'o' { Head::Circle } else { Head::Cross }
        }
        _ => Head::None,
    }
}

pub(crate) fn link<'a>(c: &mut Cur<'a>) -> Option<Link<'a>> {
    // A v11 edge id, `A e1@--> B`, names the edge for a later `e1@{ … }`.
    let save = c.i;
    let cand = ident_str(c);
    let id = cand.filter(|_| c.eat("@") && matches!(c.peek(), Some('-' | '=' | '.' | '~' | '<' | 'o' | 'x')));
    if id.is_none() {
        c.i = save;
    }
    let start = if c.eat("<") {
        Head::Arrow
    } else if matches!(c.peek(), Some('o' | 'x')) && matches!(c.peek2(), Some('-' | '=')) {
        let ch = c.peek();
        c.bump();
        if ch == Some('o') { Head::Circle } else { Head::Cross }
    } else {
        Head::None
    };
    let first = run(c);
    if first.len() < 2 {
        return None;
    }
    let mut end = end_head(c);
    let mut body = first;
    let mut label = None;
    if end == Head::None && matches!(first, "--" | "==" | "-.") {
        let close = if first == "-." { ".-" } else { first };
        let at = find_unquoted(c.rest(), close)?;
        let text = clean_quoted(&c.rest()[..at]);
        if text.is_empty() {
            return None;
        }
        label = Some(text);
        c.i += at;
        body = run(c);
        end = end_head(c);
    }
    let line = if body.contains('~') {
        Line::Invisible
    } else if body.contains('=') {
        Line::Thick
    } else if body.contains('.') {
        Line::Dotted
    } else {
        Line::Solid
    };
    let minlen = match line {
        Line::Dotted => body.matches('.').count(),
        _ => {
            let n = body.chars().filter(|&ch| ch == '-' || ch == '=' || ch == '~').count();
            if end == Head::None { n.saturating_sub(2) } else { n.saturating_sub(1) }
        }
    }
    .clamp(1, MAX_MINLEN);
    let save = c.i;
    c.skip_ws();
    if c.eat("|") {
        let at = find_unquoted(c.rest(), "|")?;
        let text = clean_quoted(&c.rest()[..at]);
        c.i += at + 1;
        label = (!text.is_empty()).then_some(text).or(label);
    } else {
        c.i = save;
    }
    Some(Link { id, line, start, end, minlen, label })
}

#[cfg(test)]
#[path = "lex_fast_tests.rs"]
mod lex_fast_tests;
