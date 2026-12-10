//! Flowcharts: the parser for `graph`/`flowchart` sources and their drawing on [`crate::layout::draw`].

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use rune::Color;

use crate::canvas::parts::Names;
use crate::canvas::{Canvas, Scene, measure_balanced};
use crate::layout::draw::{ClusterSpec, Dir, DrawNode, Edge, Head, Line, NodeShape, layered_canvas, node_size};
use crate::error::{ParseFail, Skipped, SourceLine};
use crate::layout::layered::{MAX_MINLEN, Spacing};
use crate::{
    Cur, DiagramStyle, EdgeStyle, Hover, MAX_DEPTH, NodeStyle, StyleSheet, clean, clean_quoted,
    keyword, parse_edge_style_props, parse_title_rest, statements,
};

#[derive(Debug)]
pub(crate) struct Node {
    pub id: String,
    pub label: String,
    pub shape: NodeShape,
    pub cluster: Option<usize>,
    pub style: NodeStyle,
    pub explicit_shape: bool,
}

#[derive(Debug)]
pub(crate) struct Subgraph {
    pub id: Option<String>,
    pub title: String,
    pub parent: Option<usize>,
}

#[derive(Debug)]
pub(crate) struct Flowchart {
    pub title: Option<String>,
    pub dir: Dir,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub subgraphs: Vec<Subgraph>,
}

/// `header` is what follows `graph`/`flowchart` on its line; `body` the remaining lines.
pub(crate) fn parse(header: SourceLine<'_>, body: &[SourceLine<'_>], max_items: usize) -> Result<Flowchart, ParseFail> {
    let (dir, rest) = header.text.trim_start().split_once(|c: char| c.is_whitespace() || c == ';').unwrap_or((header.text.trim(), ""));
    // A direction it doesn't know reads top-down.
    let dir = Dir::parse(dir).unwrap_or(Dir::Down);
    let mut p = Parser {
        f: Flowchart { title: None, dir, nodes: Vec::new(), edges: Vec::new(), subgraphs: Vec::new() },
        ids: HashMap::new(),
        stack: Vec::new(),
        styles: StyleSheet::default(),
        default_edge_style: EdgeStyle::default(),
        edge_styles: HashMap::new(),
        edge_ids: HashSet::new(),
        max_items,
        limit: None,
    };
    let mut skipped = Skipped::default();
    let head = SourceLine { line: header.line, indent: 0, text: rest };
    // A statement that doesn't read is skipped; one past the bounds leaves the whole diagram as source.
    for line in std::iter::once(head).chain(body.iter().copied()) {
        for stmt in statements(line.text) {
            if p.statement(stmt).is_none() {
                if let Some(fail) = p.limit {
                    return Err(fail);
                }
                skipped.record(line.line, stmt);
            }
        }
    }
    for (id, &idx) in &p.ids {
        p.f.nodes[idx].style = p.styles.get(id);
    }
    for (i, e) in p.f.edges.iter_mut().enumerate() {
        let mut st = p.default_edge_style;
        if let Some(&es) = p.edge_styles.get(&i) {
            st = st.merge(es);
        }
        e.style = st;
    }
    resolve_subgraph_endpoints(&mut p.f);
    if p.f.nodes.is_empty() {
        return Err(skipped.into_no_items());
    }
    Ok(p.f)
}

/// Redirects edges targeting a `subgraph id` placeholder onto that subgraph's first/last member,
/// which ranks the edge, and marks that end to stop on the subgraph's border. An edge from inside
/// the subgraph to itself keeps the member.
fn resolve_subgraph_endpoints(f: &mut Flowchart) {
    let mut redirects: HashMap<usize, (usize, usize, usize)> = HashMap::new();
    for (sg_idx, sg) in f.subgraphs.iter().enumerate() {
        let Some(id) = &sg.id else { continue };
        let Some(node_idx) = f.nodes.iter().position(|n| &n.id == id && !n.explicit_shape) else { continue };
        let members: Vec<usize> = (0..f.nodes.len())
            .filter(|&i| i != node_idx && in_cluster(i, sg_idx, &f.nodes, &f.subgraphs))
            .collect();
        if let (Some(&first), Some(&last)) = (members.first(), members.last()) {
            redirects.insert(node_idx, (first, last, sg_idx));
        }
    }
    if redirects.is_empty() {
        return;
    }
    for e in &mut f.edges {
        let (from, to) = (e.from, e.to);
        let inside = |v: usize, sg: usize| match redirects.get(&v) {
            Some(r) => std::iter::successors(Some(r.2), |&s| f.subgraphs[s].parent).take(f.subgraphs.len() + 1).any(|s| s == sg),
            None => in_cluster(v, sg, &f.nodes, &f.subgraphs),
        };
        if let Some(&(_, last, sg)) = redirects.get(&from) {
            e.from = last;
            e.on_cluster[0] = (!inside(to, sg)).then_some(sg);
        }
        if let Some(&(first, _, sg)) = redirects.get(&to) {
            e.to = first;
            e.on_cluster[1] = (!inside(from, sg)).then_some(sg);
        }
    }
    // A dense mask of the placeholders that go, then one in-place `retain`: no per-node hash
    // probes and no rebuilding every node through a map keyed by its index.
    let mut gone = vec![false; f.nodes.len()];
    for &i in redirects.keys() {
        gone[i] = true;
    }
    let mut remap = vec![0usize; f.nodes.len()];
    let mut kept = 0;
    for (slot, &g) in remap.iter_mut().zip(&gone) {
        if !g {
            *slot = kept;
            kept += 1;
        }
    }
    let mut gone = gone.into_iter();
    f.nodes.retain(|_| !gone.next().unwrap_or(false));
    for e in &mut f.edges {
        e.from = remap[e.from];
        e.to = remap[e.to];
    }
}

fn in_cluster(node_idx: usize, target: usize, nodes: &[Node], subgraphs: &[Subgraph]) -> bool {
    let mut cur = nodes[node_idx].cluster;
    let mut steps = 0;
    while let Some(c) = cur {
        if c == target {
            return true;
        }
        cur = subgraphs[c].parent;
        steps += 1;
        if steps > subgraphs.len() {
            break;
        }
    }
    false
}

struct Parser {
    f: Flowchart,
    ids: HashMap<String, usize>,
    stack: Vec<usize>,
    styles: StyleSheet,
    default_edge_style: EdgeStyle,
    edge_styles: HashMap<usize, EdgeStyle>,
    edge_ids: HashSet<String>,
    max_items: usize,
    /// Set once the source goes past `max_items` or [`MAX_DEPTH`].
    limit: Option<ParseFail>,
}

pub(crate) struct Link {
    pub id: Option<String>,
    pub line: Line,
    pub start: Head,
    pub end: Head,
    pub minlen: usize,
    pub label: Option<String>,
}

impl Parser {
    fn budget(&mut self) -> Option<()> {
        if self.limit.is_none() && self.f.nodes.len() + self.f.edges.len() + self.f.subgraphs.len() >= self.max_items {
            self.limit = Some(ParseFail::ItemLimit { limit: self.max_items, kind: "items" });
        }
        self.limit.is_none().then_some(())
    }

    fn statement(&mut self, s: &str) -> Option<()> {
        let word = keyword(s);
        match word {
            "subgraph" => {
                let rest = s["subgraph".len()..].trim();
                let (sg_id, title) = match rest.find('[') {
                    Some(i) if rest.ends_with(']') => {
                        let raw_id = rest[..i].trim();
                        let id = (!raw_id.is_empty()).then(|| raw_id.to_owned());
                        (id, clean_quoted(&rest[i + 1..rest.len() - 1]))
                    }
                    _ => {
                        let id = (!rest.starts_with('"') && !rest.contains(char::is_whitespace) && !rest.is_empty()).then(|| rest.to_owned());
                        (id, clean_quoted(rest))
                    }
                };
                self.budget()?;
                if self.stack.len() >= MAX_DEPTH {
                    self.limit = Some(ParseFail::DepthLimit(MAX_DEPTH));
                    return None;
                }
                self.f.subgraphs.push(Subgraph { id: sg_id, title, parent: self.stack.last().copied() });
                self.stack.push(self.f.subgraphs.len() - 1);
            }
            "end" if s == "end" => {
                self.stack.pop()?;
            }
            "title" => {
                if let Some(t) = parse_title_rest(s) {
                    self.f.title = Some(t);
                }
            }
            "direction" => {
                let rest = s["direction".len()..].trim();
                if self.stack.is_empty() && self.f.edges.is_empty()
                    && let Some(d) = Dir::parse(rest)
                {
                    self.f.dir = d;
                }
            }
            "classDef" => {
                let _ = self.styles.class_def(&s["classDef".len()..]);
            }
            "class" => {
                let _ = self.styles.assign_classes(&s["class".len()..]);
            }
            "style" => {
                let _ = self.styles.style(&s["style".len()..]);
            }
            "linkStyle" => {
                let rest = s["linkStyle".len()..].trim();
                if let Some((targets, props)) = rest.split_once(char::is_whitespace) {
                    let st = parse_edge_style_props(props);
                    for tok in targets.split(',').map(str::trim) {
                        if tok == "default" {
                            self.default_edge_style = self.default_edge_style.merge(st);
                        } else if let Ok(idx) = tok.parse::<usize>() {
                            let cur = self.edge_styles.get(&idx).copied().unwrap_or_default();
                            self.edge_styles.insert(idx, cur.merge(st));
                        }
                    }
                }
            }
            "click" | "accTitle" | "accDescr" => {}
            _ => self.chain(s)?,
        }
        Some(())
    }

    /// `A --> B & C -.-> D`, read whole before anything is added, so a chain that doesn't read
    /// leaves no stray nodes behind.
    fn chain(&mut self, s: &str) -> Option<()> {
        let mut c = Cur::new(s);
        // `e1@{ animate: true }` sets how a named edge moves, which a still drawing leaves out.
        if let Some((id, _)) = s.split_once("@{")
            && self.edge_ids.contains(id.trim())
        {
            return Some(());
        }
        let mut groups = vec![group(&mut c)?];
        let mut links = Vec::new();
        loop {
            c.skip_ws();
            if c.done() {
                break;
            }
            links.push(link(&mut c)?);
            c.skip_ws();
            groups.push(group(&mut c)?);
        }
        let groups: Vec<Vec<usize>> = groups.into_iter().map(|g| g.into_iter().map(|n| self.node(n)).collect()).collect::<Option<_>>()?;
        self.edge_ids.extend(links.iter().filter_map(|l| l.id.clone()));
        for (link, pair) in links.iter().zip(groups.windows(2)) {
            for &from in &pair[0] {
                for &to in &pair[1] {
                    self.budget()?;
                    self.f.edges.push(Edge {
                        from,
                        to,
                        label: link.label.clone(),
                        line: link.line,
                        start: link.start,
                        end: link.end,
                        minlen: link.minlen,
                        style: EdgeStyle::default(),
                        on_cluster: [None; 2],
                    });
                }
            }
        }
        Some(())
    }

    fn node(&mut self, r: NodeRef) -> Option<usize> {
        let NodeRef { id, shape, class } = r;
        if let Some(cls) = class {
            self.styles.add_class(&id, &cls);
        }
        let cluster = self.stack.last().copied();
        let i = match self.ids.get(&id) {
            Some(&i) => i,
            None => {
                self.budget()?;
                self.f.nodes.push(Node {
                    label: id.clone(),
                    id: id.clone(),
                    shape: NodeShape::Rect,
                    cluster,
                    style: NodeStyle::default(),
                    explicit_shape: false,
                });
                self.ids.insert(id, self.f.nodes.len() - 1);
                self.f.nodes.len() - 1
            }
        };
        let n = &mut self.f.nodes[i];
        if n.cluster.is_none() {
            n.cluster = cluster;
        }
        if let Some((label, shape)) = shape {
            if let Some(l) = label {
                n.label = l;
            }
            n.shape = shape;
            n.explicit_shape = true;
        }
        Some(i)
    }
}

/// A node as written in a chain: its id, its shape and label if given, and a `:::class`.
struct NodeRef {
    id: String,
    shape: Option<(Option<String>, NodeShape)>,
    class: Option<String>,
}

fn group(c: &mut Cur) -> Option<Vec<NodeRef>> {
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
            let close = inner.chars().last().filter(|&ch| ch == '/' || ch == '\\')?;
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

const SPACING: Spacing = Spacing { node: 36.0, rank: 44.0, cluster: 14.0 };

pub(crate) fn draw(f: &Flowchart, paint: &DiagramStyle, hover: Option<(Hover, Color)>) -> Option<Scene> {
    draw_canvas(f, paint, hover)?.finish_fit(paint)
}

/// `f` drawn at full size, before [`Canvas::finish`].
pub(crate) fn draw_canvas(f: &Flowchart, paint: &DiagramStyle, hover: Option<(Hover, Color)>) -> Option<Canvas> {
    let nodes: Vec<DrawNode> = f
        .nodes
        .iter()
        .map(|n| {
            let label = measure_balanced(&n.label, paint.font);
            DrawNode::Shape { shape: n.shape, size: node_size(n.shape, label.size), label, cluster: n.cluster, style: n.style }
        })
        .collect();
    let clusters: Vec<ClusterSpec> = f.subgraphs.iter().map(|s| ClusterSpec { title: s.title.clone(), parent: s.parent }).collect();
    let names = names(f);
    let mut c = layered_canvas(f.dir, &nodes, &names.nodes, &f.edges, &clusters, &SPACING, paint, hover)?;
    c.names = names;
    Some(c)
}

/// Nodes and subgraphs by id, edges by their ends.
fn names(f: &Flowchart) -> Names {
    let frames = f.subgraphs.iter().enumerate().map(|(i, s)| s.id.clone().unwrap_or_else(|| format!("#{i}"))).collect();
    Names::new(f.nodes.iter().map(|n| n.id.clone()).collect(), &f.edges, frames)
}

#[cfg(test)]
#[path = "flowchart_tests.rs"]
mod tests;
