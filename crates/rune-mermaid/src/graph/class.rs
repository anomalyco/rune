//! UML class and Rust struct/trait diagrams (`classDiagram`), laid out on [`crate::layout::draw`].

use std::collections::HashMap;

use crate::compat::Color;

use super::lenient::{Lenient, Reader};
use crate::canvas::Scene;
use crate::layout::draw::{ClusterSpec, Dir, DrawNode, Edge, Head, Line, class_box, draw_layered};
use crate::error::{ParseFail, SourceLine};
use crate::layout::layered::Spacing;
use crate::{DiagramStyle, EdgeStyle, Hover, NodeStyle, StyleSheet, clean, clean_quoted, keyword, parse_title_rest, statements};

#[derive(Debug)]
pub(crate) struct ClassNode {
    #[cfg_attr(not(test), allow(dead_code, reason = "tests check parsing by id"))]
    pub id: String,
    pub label: String,
    pub stereo: Option<String>,
    pub fields: Vec<String>,
    pub methods: Vec<String>,
    pub namespace: Option<usize>,
    pub style: NodeStyle,
}

#[derive(Debug)]
pub(crate) struct Namespace {
    pub title: String,
}

#[derive(Debug)]
pub(crate) struct ClassDiagram {
    pub title: Option<String>,
    pub dir: Dir,
    pub classes: Vec<ClassNode>,
    pub edges: Vec<Edge>,
    pub namespaces: Vec<Namespace>,
}

/// Relationship tokens, longest first: `(token, start_head, end_head, line)`.
const RELS: &[(&str, Head, Head, Line)] = &[
    ("<|..", Head::OpenTriangle, Head::None, Line::Dotted),
    ("..|>", Head::None, Head::OpenTriangle, Line::Dotted),
    ("<|--", Head::OpenTriangle, Head::None, Line::Solid),
    ("--|>", Head::None, Head::OpenTriangle, Line::Solid),
    ("*--", Head::DiamondFilled, Head::None, Line::Solid),
    ("--*", Head::None, Head::DiamondFilled, Line::Solid),
    ("o--", Head::DiamondOpen, Head::None, Line::Solid),
    ("--o", Head::None, Head::DiamondOpen, Line::Solid),
    ("<-->", Head::Arrow, Head::Arrow, Line::Solid),
    ("<..>", Head::Arrow, Head::Arrow, Line::Dotted),
    ("-->", Head::None, Head::Arrow, Line::Solid),
    ("<--", Head::Arrow, Head::None, Line::Solid),
    ("..>", Head::None, Head::Arrow, Line::Dotted),
    ("<..", Head::Arrow, Head::None, Line::Dotted),
    ("--", Head::None, Head::None, Line::Solid),
    ("..", Head::None, Head::None, Line::Dotted),
];

pub(crate) fn parse(header: SourceLine<'_>, body: &[SourceLine<'_>], max_items: usize) -> Result<ClassDiagram, ParseFail> {
    let mut p = Parser {
        d: ClassDiagram { title: None, dir: Dir::Down, classes: Vec::new(), edges: Vec::new(), namespaces: Vec::new() },
        ids: HashMap::new(),
        active_class: None,
        active_ns: None,
        styles: StyleSheet::default(),
        members: 0,
        max_items,
        limit: None,
    };
    let mut reader = Reader::default();
    for line in std::iter::once(header).chain(body.iter().copied()) {
        for stmt in statements(line.text) {
            reader.read(&mut p, line.line, stmt)?;
        }
    }
    for (id, &idx) in &p.ids {
        p.d.classes[idx].style = p.styles.get(id);
    }
    if p.d.classes.is_empty() {
        return Err(reader.into_no_items());
    }
    Ok(p.d)
}

struct Parser {
    d: ClassDiagram,
    ids: HashMap<String, usize>,
    active_class: Option<usize>,
    active_ns: Option<usize>,
    styles: StyleSheet,
    members: usize,
    max_items: usize,
    /// Set once the source goes past `max_items` (or four times that in members).
    limit: Option<ParseFail>,
}

impl Lenient for Parser {
    type Mark = (usize, usize);
    fn mark(&self) -> (usize, usize) {
        (self.d.classes.len(), self.d.edges.len())
    }
    fn undo(&mut self, (classes, edges): (usize, usize)) {
        self.d.edges.truncate(edges);
        if self.d.classes.len() <= classes {
            return;
        }
        for (off, node) in self.d.classes.drain(classes..).enumerate() {
            if self.ids.get(&node.id) == Some(&(classes + off)) {
                self.ids.remove(&node.id);
            }
        }
    }
    fn read_statement(&mut self, s: &str) -> Option<()> {
        self.statement(s)
    }
    fn limit(&self) -> Option<ParseFail> {
        self.limit.clone()
    }
}

impl Parser {
    fn budget(&mut self) -> Option<()> {
        if self.limit.is_none() && self.d.classes.len() + self.d.edges.len() + self.d.namespaces.len() >= self.max_items {
            self.limit = Some(ParseFail::ItemLimit { limit: self.max_items, kind: "items" });
        }
        self.limit.is_none().then_some(())
    }

    fn statement(&mut self, s: &str) -> Option<()> {
        if let Some(idx) = self.active_class {
            if s == "}" {
                self.active_class = None;
                return Some(());
            }
            self.add_member(idx, s);
            return self.limit.is_none().then_some(());
        }
        if s == "}" {
            self.active_ns.take()?;
            return Some(());
        }
        let word = keyword(s);
        match word {
            "title" => {
                if let Some(t) = parse_title_rest(s) {
                    self.d.title = Some(t);
                }
            }
            "direction" => {
                let d = Dir::parse(s["direction".len()..].trim())?;
                if self.d.edges.is_empty() {
                    self.d.dir = d;
                }
            }
            "namespace" => {
                if self.active_ns.is_some() {
                    return None;
                }
                let rest = s["namespace".len()..].trim().strip_suffix('{')?.trim();
                self.budget()?;
                self.d.namespaces.push(Namespace { title: clean_quoted(rest) });
                self.active_ns = Some(self.d.namespaces.len() - 1);
            }
            "class" => self.class_decl(s["class".len()..].trim())?,
            "note" | "Note" | "link" | "click" | "callback" | "accTitle" | "accDescr" => {}
            "classDef" => {
                let _ = self.styles.class_def(&s["classDef".len()..]);
            }
            "cssClass" => {
                let rest = s["cssClass".len()..].trim();
                if let Some((targets, cls)) = rest.rsplit_once(char::is_whitespace) {
                    let cls = cls.trim().trim_matches('"');
                    for id in targets.trim().trim_matches('"').split(',').map(str::trim) {
                        self.styles.add_class(id, cls);
                    }
                }
            }
            "style" => {
                let _ = self.styles.style(&s["style".len()..]);
            }
            _ if s.starts_with("<<") && s.contains(">>") => {
                let end = s.find(">>")?;
                let stereo = clean(&s[2..end]);
                let id = s[end + 2..].trim();
                let idx = self.ensure_class(id)?;
                self.d.classes[idx].stereo = Some(stereo);
            }
            _ => {
                if let Some(()) = self.try_relation(s) {
                    return Some(());
                }
                if let Some((lhs, member)) = s.split_once(':') {
                    let id = self.styles.strip_inline(lhs)?;
                    let idx = self.ensure_class(&id)?;
                    self.add_member(idx, member.trim());
                    return self.limit.is_none().then_some(());
                }
                return None;
            }
        }
        Some(())
    }

    fn class_decl(&mut self, rest: &str) -> Option<()> {
        let opens = rest.ends_with('{');
        let core = if opens { rest[..rest.len() - 1].trim() } else { rest };
        let (core, inline_stereo) = if let Some(at) = core.find("<<") {
            let end = core[at + 2..].find(">>")?;
            let st = clean(&core[at + 2..at + 2 + end]);
            (core[..at].trim(), Some(st))
        } else {
            (core, None)
        };
        let core = self.styles.strip_inline(core)?;
        let (id, label) = if let Some(b) = core.find('[')
            && core.ends_with(']')
        {
            (core[..b].trim(), Some(clean_quoted(&core[b + 1..core.len() - 1])))
        } else if let Some((id, alias)) = core.split_once(" as ") {
            (id.trim(), Some(clean_quoted(alias)))
        } else {
            (core.as_str(), None)
        };
        // `class A,B` declares multiple empty classes on one line.
        if !opens && label.is_none() && id.contains(',') {
            for part in id.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                let idx = self.ensure_class(part)?;
                if let Some(st) = &inline_stereo {
                    self.d.classes[idx].stereo = Some(st.clone());
                }
            }
            return Some(());
        }
        let idx = self.ensure_class(id)?;
        if let Some(l) = label {
            self.d.classes[idx].label = l;
        }
        if let Some(st) = inline_stereo {
            self.d.classes[idx].stereo = Some(st);
        }
        if opens {
            self.active_class = Some(idx);
        }
        Some(())
    }

    fn add_member(&mut self, idx: usize, raw: &str) {
        let t = raw.trim();
        if t.is_empty() {
            return;
        }
        if let Some(st) = t.strip_prefix("<<").and_then(|r| r.strip_suffix(">>")) {
            self.d.classes[idx].stereo = Some(clean(st));
            return;
        }
        self.members += 1;
        let max_members = self.max_items.saturating_mul(4);
        if self.limit.is_none() && self.members > max_members {
            self.limit = Some(ParseFail::ItemLimit { limit: max_members, kind: "members" });
        }
        let cleaned = clean(&tilde_generics(t));
        if cleaned.contains('(') && cleaned.contains(')') {
            self.d.classes[idx].methods.push(cleaned);
        } else {
            self.d.classes[idx].fields.push(cleaned);
        }
    }

    fn try_relation(&mut self, s: &str) -> Option<()> {
        let (lhs_rel, label_part) = match find_colon_outside_quotes(s) {
            Some(at) => (&s[..at], Some(clean_quoted(&s[at + 1..]))),
            None => (s, None),
        };
        let (pos, &(tok, start_h, end_h, line)) = find_rel(lhs_rel)?;
        let (left_id, left_card) = parse_side(lhs_rel[..pos].trim(), true)?;
        let (right_id, right_card) = parse_side(lhs_rel[pos + tok.len()..].trim(), false)?;
        let left_id = self.styles.strip_inline(&left_id)?;
        let right_id = self.styles.strip_inline(&right_id)?;
        let from = self.ensure_class(&left_id)?;
        let to = self.ensure_class(&right_id)?;
        self.budget()?;
        let mut label: Option<String> = None;
        for part in [left_card, label_part, right_card].into_iter().flatten() {
            if part.is_empty() {
                continue;
            }
            match &mut label {
                None => label = Some(part),
                Some(buf) => {
                    buf.push_str(" · ");
                    buf.push_str(&part);
                }
            }
        }
        // Inheritance `<|--` puts the base class at the top and the derived class below it.
        let (from, to, start, end) = if start_h == Head::OpenTriangle && end_h == Head::None {
            (from, to, start_h, end_h)
        } else if end_h == Head::OpenTriangle && start_h == Head::None {
            (to, from, Head::OpenTriangle, Head::None)
        } else {
            (from, to, start_h, end_h)
        };
        self.d.edges.push(Edge { from, to, label, line, start, end, minlen: 1, style: EdgeStyle::default(), on_cluster: [None; 2] });
        Some(())
    }

    fn ensure_class(&mut self, raw: &str) -> Option<usize> {
        let (id, generic) = match raw.find('~') {
            // `A~` ends in a tilde with nothing after the first one: the slice `at + 1..len - 1`
            // would run backwards, and there is no generic to read either way, so the name is no
            // name. (`A~~` keeps its empty generic, as it always read.)
            Some(at) if raw.ends_with('~') && at > 0 && at + 1 < raw.len() => {
                (&raw[..at], Some(&raw[at + 1..raw.len() - 1]))
            }
            _ => (raw, None),
        };
        let id = id.trim().trim_matches('`');
        if !valid_class_id(id) {
            return None;
        }
        let ns = self.active_ns;
        if let Some(&idx) = self.ids.get(id) {
            if self.d.classes[idx].namespace.is_none() {
                self.d.classes[idx].namespace = ns;
            }
            if let Some(g) = generic {
                self.d.classes[idx].label = [id, "<", g, ">"].concat();
            }
            return Some(idx);
        }
        self.budget()?;
        let label = match generic {
            Some(g) => [id, "<", g, ">"].concat(),
            None => id.to_owned(),
        };
        self.d.classes.push(ClassNode {
            id: id.to_owned(),
            label,
            stereo: None,
            fields: Vec::new(),
            methods: Vec::new(),
            namespace: ns,
            style: NodeStyle::default(),
        });
        let idx = self.d.classes.len() - 1;
        self.ids.insert(id.to_owned(), idx);
        Some(idx)
    }
}

fn valid_class_id(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn tilde_generics(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut open = false;
    for ch in s.chars() {
        if ch == '~' {
            out.push(if open { '>' } else { '<' });
            open = !open;
        } else {
            out.push(ch);
        }
    }
    out
}

fn find_colon_outside_quotes(s: &str) -> Option<usize> {
    let mut quoted = false;
    for (i, ch) in s.char_indices() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch == ':' && !quoted && s.as_bytes().get(i + 1) != Some(&b':') && i.checked_sub(1).and_then(|p| s.as_bytes().get(p)) != Some(&b':') {
            return Some(i);
        }
    }
    None
}

/// Where `s` starts a relation, and its entry in the grouped relation table.
type Relation = (usize, &'static (&'static str, Head, Head, Line));

fn find_rel(s: &str) -> Option<Relation> {
    let mut quoted = false;
    for (i, ch) in s.char_indices() {
        if ch == '"' {
            quoted = !quoted;
            continue;
        }
        if quoted {
            continue;
        }
        if let Some(rel) = RELS.iter().find(|r| s[i..].starts_with(r.0)) {
            // Avoid matching a single `-` inside a hyphenated identifier like `rune-kit`:
            // `--` only counts as a relation when whitespace or a quote borders it.
            let prev = s[..i].chars().next_back();
            let next = s[i + rel.0.len()..].chars().next();
            if rel.0 == "--" && prev.is_some_and(|c| c.is_alphanumeric()) && next.is_some_and(|c| c.is_alphanumeric()) {
                continue;
            }
            return Some((i, rel));
        }
    }
    None
}

fn parse_side(s: &str, left: bool) -> Option<(String, Option<String>)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if left && s.ends_with('"') {
        let without_end = &s[..s.len() - 1];
        let q = without_end.rfind('"')?;
        let card = clean(&without_end[q + 1..]);
        return Some((without_end[..q].trim().to_owned(), Some(card)));
    }
    if !left && let Some(rest) = s.strip_prefix('"') {
        let q = rest.find('"')?;
        let card = clean(&rest[..q]);
        return Some((rest[q + 1..].trim().to_owned(), Some(card)));
    }
    Some((s.to_owned(), None))
}

const SPACING: Spacing = Spacing { node: 38.0, rank: 48.0, cluster: 16.0 };

pub(crate) fn draw(d: &ClassDiagram, paint: &DiagramStyle, hover: Option<(Hover, Color)>) -> Option<Scene> {
    let nodes: Vec<DrawNode> = d.classes.iter().map(|c| class_box(c.stereo.as_deref(), &c.label, &c.fields, &c.methods, c.namespace, c.style, paint)).collect();
    let clusters: Vec<ClusterSpec> = d.namespaces.iter().map(|n| ClusterSpec { title: n.title.clone(), parent: None, dir: None }).collect();
    draw_layered(d.dir, &nodes, &d.edges, &clusters, &SPACING, paint, hover)
}

#[cfg(test)]
#[path = "class_tests.rs"]
mod tests;
