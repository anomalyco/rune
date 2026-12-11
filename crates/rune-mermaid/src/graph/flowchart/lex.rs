//! The flowchart chain lexer: node references with their bracketed or `@{ shape: … }` labels and
//! shapes, `&` groups, and links with their heads, line kinds, lengths, ids, and labels. Shared
//! with block diagrams through the re-exports in [`super`].

use std::borrow::Cow;

use super::Link;
use crate::layout::draw::{Head, Line, NodeShape};
use crate::layout::layered::MAX_MINLEN;
use crate::{Cur, clean, clean_quoted};

/// A node as written in a chain: its id, its shape and label if given, and a `:::class`.
pub(super) struct NodeRef {
    pub(super) id: String,
    pub(super) shape: Option<(Option<String>, NodeShape)>,
    pub(super) class: Option<String>,
}

pub(super) fn group(c: &mut Cur) -> Option<Vec<NodeRef>> {
    let mut v = vec![node_ref(c)?];
    loop {
        c.skip_ws();
        if !c.eat("&") {
            return Some(v);
        }
        c.skip_ws();
        v.push(node_ref(c)?);
    }
}

fn node_ref(c: &mut Cur) -> Option<NodeRef> {
    let id = ident(c)?;
    let shape = shape(c);
    let class = if c.eat(":::") { Some(ident(c)?) } else { None };
    Some(NodeRef { id, shape, class })
}

pub(crate) fn ident(c: &mut Cur) -> Option<String> {
    let start = c.i;
    while let Some(ch) = c.peek() {
        let word = |ch: char| ch.is_alphanumeric() || ch == '_';
        if word(ch) || (ch == '-' && c.i > start && c.peek2().is_some_and(word)) {
            c.bump();
        } else {
            break;
        }
    }
    (c.i > start).then(|| c.s[start..c.i].to_owned())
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
    let (mut depth, mut quoted, mut escaped) = (1usize, false, false);
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let ch = rest.chars().next()?;
        if escaped {
            escaped = false;
            i += ch.len_utf8();
            continue;
        }
        if quoted {
            match ch {
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            i += ch.len_utf8();
            continue;
        }
        if ch == '"' {
            quoted = true;
            i += 1;
            continue;
        }
        if rest.starts_with(close) {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
            i += close.len();
            continue;
        }
        if nested && rest.starts_with(open) {
            depth += 1;
            i += open.len();
            continue;
        }
        i += ch.len_utf8();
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
    let (mut quoted, mut escaped) = (false, false);
    for (i, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quoted {
            match ch {
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        if ch == '"' {
            quoted = true;
            continue;
        }
        if s[i..].starts_with(needle) {
            return Some(i);
        }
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
    let mut out = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (i, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                let seg = s[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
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
        label
    } else {
        let end = find_close(c.rest(), open, close)?;
        let label = c.rest()[..end].to_owned();
        c.i += end + close.len();
        label
    };
    Some((Some(clean(&label)), kind))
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

fn run(c: &mut Cur) -> String {
    let start = c.i;
    while c.peek().is_some_and(|ch| matches!(ch, '-' | '=' | '.' | '~')) {
        c.bump();
    }
    c.s[start..c.i].to_owned()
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

pub(crate) fn link(c: &mut Cur) -> Option<Link> {
    // A v11 edge id, `A e1@--> B`, names the edge for a later `e1@{ … }`.
    let save = c.i;
    let id = ident(c).filter(|_| c.eat("@") && matches!(c.peek(), Some('-' | '=' | '.' | '~' | '<' | 'o' | 'x')));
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
    let mut body = first.clone();
    let mut label = None;
    if end == Head::None && matches!(first.as_str(), "--" | "==" | "-.") {
        let close = if first == "-." { ".-" } else { &first[..] };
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
