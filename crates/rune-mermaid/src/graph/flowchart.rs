//! Flowcharts: the parser for `graph`/`flowchart` sources and their drawing on [`crate::layout::draw`].

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use crate::compat::Color;

use crate::canvas::parts::Names;
use crate::canvas::{Canvas, Scene, measure_balanced};
use crate::layout::draw::{ClusterSpec, Dir, DrawNode, Edge, Head, Line, NodeShape, layered_canvas_with_rect_radius, node_size};
use crate::error::{ParseFail, Skipped, SourceLine};
use crate::layout::layered::Spacing;
use crate::{
    Cur, DiagramStyle, EdgeStyle, Hover, MAX_DEPTH, NodeStyle, StyleSheet, clean_quoted, keyword,
    parse_edge_style_props, parse_title_rest, statements,
};

mod lex;

pub(crate) use lex::{ident, link, shape};
use lex::{NodeRef, group_into};

const FX_MUL: u64 = 0xf135_7aea_2e62_a9c5;

/// Fast non-cryptographic hasher for internal bounded `usize` edge and node indices. Kept local so
/// `tools/mermaid-wasm` can compile `graph/flowchart.rs` directly without depending on
/// `rune-core`.
#[derive(Default)]
struct IndexHasher(u64);

impl Hasher for IndexHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.wrapping_add(u64::from(b)).wrapping_mul(FX_MUL);
        }
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = self.0.wrapping_add(i as u64).wrapping_mul(FX_MUL);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }
}

type IndexMap<V> = HashMap<usize, V, BuildHasherDefault<IndexHasher>>;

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
    pub dir: Option<Dir>,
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
pub(crate) fn parse<'a>(header: SourceLine<'a>, body: &[SourceLine<'a>], max_items: usize) -> Result<Flowchart, ParseFail> {
    let (dir, rest) = header.text.trim_start().split_once(|c: char| c.is_whitespace() || c == ';').unwrap_or((header.text.trim(), ""));
    // A direction it doesn't know reads top-down.
    let dir = Dir::parse(dir).unwrap_or(Dir::Down);
    let mut p = Parser {
        f: Flowchart { title: None, dir, nodes: Vec::new(), edges: Vec::new(), subgraphs: Vec::new() },
        ids: HashMap::new(),
        stack: Vec::new(),
        ref_items: Vec::new(),
        group_nodes: Vec::new(),
        group_offs: Vec::new(),
        chain_links: Vec::new(),
        styles: StyleSheet::default(),
        default_edge_style: EdgeStyle::default(),
        edge_styles: HashMap::default(),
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
    resolve_subgraph_endpoints(&mut p.f, &p.ids);
    if p.f.nodes.is_empty() {
        return Err(skipped.into_no_items());
    }
    Ok(p.f)
}

/// Redirects edges targeting a `subgraph id` placeholder onto that subgraph's first/last member,
/// which ranks the edge, and marks that end to stop on the subgraph's border. An edge from inside
/// the subgraph to itself keeps the member.
fn resolve_subgraph_endpoints(f: &mut Flowchart, ids: &HashMap<String, usize>) {
    let candidates: Vec<(usize, usize)> = f
        .subgraphs
        .iter()
        .enumerate()
        .filter_map(|(sg_idx, sg)| {
            let &node_idx = ids.get(sg.id.as_deref()?)?;
            (!f.nodes[node_idx].explicit_shape).then_some((sg_idx, node_idx))
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    // A dense mask of candidate placeholders; compute initial kept `(first, last)` bounds per
    // subgraph, then simultaneously unmark any placeholder whose subgraph has no kept member so
    // nested or mutual placeholders never redirect to a removed node. One synchronous wave is a
    // fixpoint because unmarking only adds kept members and never empties a non-empty subgraph.
    let mut gone = vec![false; f.nodes.len()];
    for &(_, node_idx) in &candidates {
        gone[node_idx] = true;
    }
    let mut bounds: Vec<Option<(usize, usize)>> = vec![None; f.subgraphs.len()];
    for (i, node) in f.nodes.iter().enumerate() {
        if !gone[i]
            && let Some(c) = node.cluster
        {
            bounds[c] = Some(match bounds[c] {
                Some((first, _)) => (first, i),
                None => (i, i),
            });
        }
    }
    for s in 0..f.subgraphs.len() {
        if let Some(span) = bounds[s] {
            merge_bounds(f.subgraphs[s].parent, span, &f.subgraphs, &mut bounds);
        }
    }
    let mut revived = Vec::new();
    for &(sg_idx, node_idx) in &candidates {
        if gone[node_idx] && bounds[sg_idx].is_none() {
            gone[node_idx] = false;
            revived.push(node_idx);
        }
    }
    for node_idx in revived {
        merge_bounds(f.nodes[node_idx].cluster, (node_idx, node_idx), &f.subgraphs, &mut bounds);
    }
    let mut redirects: IndexMap<(usize, usize, usize)> = HashMap::default();
    for &(sg_idx, node_idx) in &candidates {
        if gone[node_idx]
            && let Some((first, last)) = bounds[sg_idx]
        {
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
    let mut remap = vec![0usize; f.nodes.len()];
    let mut kept = 0;
    for (slot, &g) in remap.iter_mut().zip(&gone) {
        if !g {
            *slot = kept;
            kept += 1;
        }
    }
    for e in &mut f.edges {
        debug_assert!(!gone[e.from] && !gone[e.to]);
        e.from = remap[e.from];
        e.to = remap[e.to];
    }
    let mut gone = gone.into_iter();
    f.nodes.retain(|_| !gone.next().unwrap_or(false));
}

fn merge_bounds(
    start: Option<usize>,
    span: (usize, usize),
    subgraphs: &[Subgraph],
    bounds: &mut [Option<(usize, usize)>],
) {
    let mut cur = start;
    let mut steps = 0;
    while let Some(c) = cur {
        bounds[c] = Some(match bounds[c] {
            Some((first, last)) => (first.min(span.0), last.max(span.1)),
            None => span,
        });
        cur = subgraphs[c].parent;
        steps += 1;
        if steps > subgraphs.len() {
            break;
        }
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

struct Parser<'a> {
    f: Flowchart,
    ids: HashMap<String, usize>,
    stack: Vec<usize>,
    ref_items: Vec<NodeRef<'a>>,
    group_nodes: Vec<usize>,
    group_offs: Vec<usize>,
    chain_links: Vec<Link<'a>>,
    styles: StyleSheet,
    default_edge_style: EdgeStyle,
    edge_styles: IndexMap<EdgeStyle>,
    edge_ids: HashSet<String>,
    max_items: usize,
    /// Set once the source goes past `max_items` or [`MAX_DEPTH`].
    limit: Option<ParseFail>,
}

pub(crate) struct Link<'a> {
    pub id: Option<&'a str>,
    pub line: Line,
    pub start: Head,
    pub end: Head,
    pub minlen: usize,
    pub label: Option<String>,
}

impl<'a> Parser<'a> {
    fn budget(&mut self) -> Option<()> {
        if self.limit.is_none() && self.f.nodes.len() + self.f.edges.len() + self.f.subgraphs.len() >= self.max_items {
            self.limit = Some(ParseFail::ItemLimit { limit: self.max_items, kind: "items" });
        }
        self.limit.is_none().then_some(())
    }

    fn statement(&mut self, s: &'a str) -> Option<()> {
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
                self.f.subgraphs.push(Subgraph { id: sg_id, title, parent: self.stack.last().copied(), dir: None });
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
                if let Some(&sg) = self.stack.last() {
                    if !rest.is_empty()
                        && let Some(d) = Dir::parse(rest)
                    {
                        self.f.subgraphs[sg].dir = Some(d);
                    }
                } else if self.f.edges.is_empty()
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
                        } else if let Ok(idx) = tok.parse::<usize>()
                            && idx < self.max_items
                        {
                            self.edge_styles
                                .entry(idx)
                                .and_modify(|cur| *cur = cur.merge(st))
                                .or_insert(st);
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
    fn chain(&mut self, s: &'a str) -> Option<()> {
        let mut c = Cur::new(s);
        // `e1@{ animate: true }` sets how a named edge moves, which a still drawing leaves out.
        if let Some((id, _)) = s.split_once("@{")
            && self.edge_ids.contains(id.trim())
        {
            return Some(());
        }
        self.ref_items.clear();
        group_into(&mut c, &mut self.ref_items)?;
        c.skip_ws();
        if c.done() {
            let mut ref_items = std::mem::take(&mut self.ref_items);
            for n in ref_items.drain(..) {
                self.node(n)?;
            }
            self.ref_items = ref_items;
            return Some(());
        }
        let first_link = link(&mut c)?;
        self.group_nodes.clear();
        self.group_offs.clear();
        self.chain_links.clear();
        self.group_offs.push(0);
        self.group_offs.push(self.ref_items.len());
        self.chain_links.push(first_link);
        loop {
            c.skip_ws();
            group_into(&mut c, &mut self.ref_items)?;
            self.group_offs.push(self.ref_items.len());
            c.skip_ws();
            if c.done() {
                break;
            }
            self.chain_links.push(link(&mut c)?);
        }
        let mut ref_items = std::mem::take(&mut self.ref_items);
        for n in ref_items.drain(..) {
            let id = self.node(n)?;
            self.group_nodes.push(id);
        }
        self.ref_items = ref_items;
        for id in self.chain_links.iter().filter_map(|l| l.id) {
            if !self.edge_ids.contains(id) {
                self.edge_ids.insert(id.to_owned());
            }
        }
        for i in 0..self.chain_links.len() {
            let (from_start, mid, to_end) = (self.group_offs[i], self.group_offs[i + 1], self.group_offs[i + 2]);
            for fi in from_start..mid {
                for ti in mid..to_end {
                    self.budget()?;
                    let link = &self.chain_links[i];
                    self.f.edges.push(Edge {
                        from: self.group_nodes[fi],
                        to: self.group_nodes[ti],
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

    fn node(&mut self, r: NodeRef<'_>) -> Option<usize> {
        let NodeRef { id, shape, class } = r;
        if let Some(cls) = class {
            self.styles.add_class(id, cls);
        }
        let cluster = self.stack.last().copied();
        let i = match self.ids.get(id) {
            Some(&i) => i,
            None => {
                self.budget()?;
                self.f.nodes.push(Node {
                    label: id.to_owned(),
                    id: id.to_owned(),
                    shape: NodeShape::Rect,
                    cluster,
                    style: NodeStyle::default(),
                    explicit_shape: false,
                });
                self.ids.insert(id.to_owned(), self.f.nodes.len() - 1);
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

const CLUSTER_SPACING: f32 = 14.0;

pub(crate) fn draw(f: &Flowchart, paint: &DiagramStyle, hover: Option<(Hover, Color)>) -> Option<Scene> {
    draw_canvas(f, paint, hover)?.finish_fit(paint)
}

/// `f` drawn at full size, before [`Canvas::finish`].
pub(crate) fn draw_canvas(f: &Flowchart, paint: &DiagramStyle, hover: Option<(Hover, Color)>) -> Option<Canvas> {
    let geom = paint.flowchart;
    let nodes: Vec<DrawNode> = f
        .nodes
        .iter()
        .map(|n| {
            let label = measure_balanced(&n.label, paint.font);
            let size = if n.shape == NodeShape::Rect {
                [
                    (label.size[0] + 2.0 * geom.rect_padding[0]).max(geom.rect_min_size[0]),
                    (label.size[1] + 2.0 * geom.rect_padding[1]).max(geom.rect_min_size[1]),
                ]
            } else {
                node_size(n.shape, label.size)
            };
            DrawNode::Shape { shape: n.shape, size, label, cluster: n.cluster, style: n.style }
        })
        .collect();
    let clusters: Vec<ClusterSpec> = f.subgraphs.iter().map(|s| ClusterSpec { title: s.title.clone(), parent: s.parent, dir: s.dir }).collect();
    let names = names(f);
    let spacing = Spacing { node: geom.node_spacing, rank: geom.rank_spacing, cluster: CLUSTER_SPACING };
    let mut c = layered_canvas_with_rect_radius(
        f.dir,
        &nodes,
        &names.nodes,
        &f.edges,
        &clusters,
        &spacing,
        paint,
        hover,
        geom.rect_radius,
    )?;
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
