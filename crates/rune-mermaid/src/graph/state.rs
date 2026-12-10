//! State diagrams (`stateDiagram` and `stateDiagram-v2`), laid out on [`crate::layout::draw`].

use std::collections::HashMap;

use rune::Color;

use super::lenient::{Lenient, Reader};
use crate::canvas::parts::Names;
use crate::canvas::{Measured, Scene, measure_balanced};
use crate::layout::draw::{ClusterSpec, Dir, DrawNode, Edge, Head, Line, NodeShape, layered_canvas, node_size};
use crate::error::{ParseFail, SourceLine};
use crate::layout::layered::Spacing;
use crate::{
    DiagramStyle, EdgeStyle, Hover, MAX_DEPTH, NodeStyle, StyleSheet, clean_quoted, keyword,
    parse_title_rest, statements,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StateKind {
    Normal,
    Start,
    End,
    Choice,
    Bar,
    Note,
}

#[derive(Debug)]
pub(crate) struct StateNode {
    pub id: String,
    pub label: String,
    pub desc: Vec<String>,
    pub kind: StateKind,
    pub cluster: Option<usize>,
    pub style: NodeStyle,
}

#[derive(Debug)]
pub(crate) struct Composite {
    pub title: String,
    pub parent: Option<usize>,
    /// One of a composite's concurrent regions, split by `--`.
    pub region: bool,
}

#[derive(Debug)]
pub(crate) struct StateDiagram {
    pub title: Option<String>,
    pub dir: Dir,
    pub states: Vec<StateNode>,
    pub edges: Vec<Edge>,
    pub composites: Vec<Composite>,
}

pub(crate) fn parse(header: SourceLine<'_>, body: &[SourceLine<'_>], max_items: usize) -> Result<StateDiagram, ParseFail> {
    let mut p = Parser {
        d: StateDiagram { title: None, dir: Dir::Down, states: Vec::new(), edges: Vec::new(), composites: Vec::new() },
        ids: HashMap::new(),
        composite_ids: HashMap::new(),
        stack: Vec::new(),
        mode: Mode::Reading,
        pseudo_seq: 0,
        styles: StyleSheet::default(),
        max_items,
        limit: None,
    };
    let mut reader = Reader::default();
    for line in std::iter::once(header).chain(body.iter().copied()) {
        p.step(Event::Line(line), &mut reader)?;
    }
    // A note left open closes at the end.
    p.step(Event::End, &mut reader)?;
    for (id, &idx) in &p.ids {
        p.d.states[idx].style = p.styles.get(id);
    }
    p.resolve_composites();
    if p.d.states.is_empty() {
        return Err(reader.into_no_items());
    }
    Ok(p.d)
}

struct Parser {
    d: StateDiagram,
    ids: HashMap<String, usize>,
    composite_ids: HashMap<String, usize>,
    stack: Vec<usize>,
    /// Whether the parser is reading statements or inside a multi-line note.
    mode: Mode,
    pseudo_seq: usize,
    styles: StyleSheet,
    max_items: usize,
    /// Set once the source goes past `max_items` or [`MAX_DEPTH`].
    limit: Option<ParseFail>,
}

/// Reading statements, or inside a note the source has not closed yet.
#[derive(Debug)]
enum Mode {
    Reading,
    /// A multi-line note being read: its state, side and text so far, each line after a `\n`.
    InNote { target: String, side: Side, text: String },
}

/// One thing the parser steps through: a source line, or the end of the input.
#[derive(Clone, Copy, Debug)]
enum Event<'a> {
    Line(SourceLine<'a>),
    End,
}

impl Lenient for Parser {
    type Mark = (usize, usize);
    fn mark(&self) -> (usize, usize) {
        (self.d.states.len(), self.d.edges.len())
    }
    fn undo(&mut self, (states, edges): (usize, usize)) {
        self.d.states.truncate(states);
        self.d.edges.truncate(edges);
        self.ids.retain(|_, &mut i| i < states);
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
        self.reserve_budget(1)
    }

    fn reserve_budget(&mut self, count: usize) -> Option<()> {
        let used = self.d.states.len() + self.d.edges.len() + self.d.composites.len();
        if self.limit.is_none() && used.saturating_add(count) > self.max_items {
            self.limit = Some(ParseFail::ItemLimit { limit: self.max_items, kind: "items" });
        }
        self.limit.is_none().then_some(())
    }

    /// Steps one source line in whatever mode the parser is in, or closes a note left open at the
    /// end of the input. `Err` once the diagram is past its bounds.
    fn step(&mut self, event: Event<'_>, reader: &mut Reader) -> Result<(), ParseFail> {
        let mode = std::mem::replace(&mut self.mode, Mode::Reading);
        match (mode, event) {
            (Mode::Reading, Event::End) => Ok(()),
            (Mode::Reading, Event::Line(line)) => {
                for stmt in statements(line.text) {
                    reader.read(self, line.line, stmt)?;
                }
                Ok(())
            }
            (Mode::InNote { target, side, mut text }, Event::Line(line)) => {
                let line = line.text.trim();
                if !line.eq_ignore_ascii_case("end note") {
                    text.push('\n');
                    text.push_str(line);
                    self.mode = Mode::InNote { target, side, text };
                    return Ok(());
                }
                if self.add_note(&target, side, note_text(&text)).is_none()
                    && let Some(fail) = self.limit.clone()
                {
                    return Err(fail);
                }
                Ok(())
            }
            (Mode::InNote { target, side, text }, Event::End) => {
                if self.add_note(&target, side, note_text(&text)).is_none()
                    && let Some(fail) = self.limit.clone()
                {
                    return Err(fail);
                }
                Ok(())
            }
        }
    }

    fn statement(&mut self, s: &str) -> Option<()> {
        if s == "}" {
            let top = self.stack.pop()?;
            if self.d.composites[top].region {
                self.stack.pop();
            }
            return Some(());
        }
        if s == "--" {
            return self.divide();
        }
        let word = keyword(s);
        match word {
            "title" => {
                if let Some(t) = parse_title_rest(s) {
                    self.d.title = Some(t);
                }
            }
            "direction" => {
                let rest = s["direction".len()..].trim();
                let dir = Dir::parse(rest)?;
                if self.stack.is_empty() && self.d.edges.is_empty() {
                    self.d.dir = dir;
                }
            }
            "note" | "Note" => self.note(s[word.len()..].trim())?,
            "hide" | "accTitle" | "accDescr" => {}
            "classDef" => {
                let _ = self.styles.class_def(&s["classDef".len()..]);
            }
            "class" => {
                let _ = self.styles.assign_classes(&s["class".len()..]);
            }
            "style" => {
                let _ = self.styles.style(&s["style".len()..]);
            }
            "state" => self.state_decl(s["state".len()..].trim())?,
            _ if s.contains("-->") => self.transition(s)?,
            _ if s.contains(':') => self.description(s)?,
            _ => {
                if !valid_state_id(s) {
                    return None;
                }
                self.ensure_state(s)?;
            }
        }
        Some(())
    }

    fn state_decl(&mut self, rest: &str) -> Option<()> {
        let opens = rest.ends_with('{');
        let core = if opens { rest[..rest.len() - 1].trim() } else { rest };
        if let Some((id_part, stereo)) = core.split_once("<<") {
            let stereo = stereo.strip_suffix(">>")?.trim();
            let kind = if stereo.eq_ignore_ascii_case("choice") {
                StateKind::Choice
            } else if stereo.eq_ignore_ascii_case("fork") || stereo.eq_ignore_ascii_case("join") {
                StateKind::Bar
            } else {
                StateKind::Normal
            };
            let id = id_part.trim();
            if !valid_state_id(id) {
                return None;
            }
            let idx = self.ensure_state(id)?;
            self.d.states[idx].kind = kind;
            return Some(());
        }
        let named = name_and_label(core).filter(|(id, _)| valid_state_id(id));
        if opens {
            self.budget()?;
            if self.stack.len() >= MAX_DEPTH {
                self.limit = Some(ParseFail::DepthLimit(MAX_DEPTH));
                return None;
            }
            // A composite whose name doesn't read still opens, so its `}` closes it and not its parent.
            let title = named.as_ref().map_or_else(|| clean_quoted(core), |(_, l)| l.clone());
            self.d.composites.push(Composite { title, parent: self.stack.last().copied(), region: false });
            let cid = self.d.composites.len() - 1;
            if let Some((id, _)) = named {
                self.composite_ids.insert(id.to_owned(), cid);
            }
            self.stack.push(cid);
        } else {
            let (id, label) = named?;
            let idx = self.ensure_state(id)?;
            self.d.states[idx].label = label;
        }
        Some(())
    }

    fn transition(&mut self, s: &str) -> Option<()> {
        let arrow = s.find("-->")?;
        let left_raw = s[..arrow].trim();
        let after = s[arrow + 3..].trim();
        let (right_raw, label) = match after.split_once(':') {
            Some((r, l)) => {
                let text = clean_quoted(l);
                (r.trim(), (!text.is_empty()).then_some(text))
            }
            None => (after, None),
        };
        let from = self.endpoint(left_raw, true)?;
        let to = self.endpoint(right_raw, false)?;
        self.budget()?;
        self.d.edges.push(Edge {
            from: from[0],
            to: to[0],
            label,
            line: Line::Solid,
            start: Head::None,
            end: Head::Arrow,
            minlen: 1,
            style: EdgeStyle::default(),
            on_cluster: [None; 2],
        });
        self.hold_regions(&from, &to);
        Some(())
    }

    /// Invisible edges that keep a composite's other regions beside the one an edge is drawn to,
    /// for edges that run forward in the source; a back edge (`retry --> Ready`) holds nothing, so
    /// breaking its cycle can't flip a region below what follows the composite.
    fn hold_regions(&mut self, from: &[usize], to: &[usize]) {
        let forward = from.iter().max() < to.iter().min();
        if !forward {
            return;
        }
        let pairs = from[1..].iter().map(|&f| (f, to[0])).chain(to[1..].iter().map(|&t| (from[0], t)));
        for (from, to) in pairs.collect::<Vec<_>>() {
            if self.budget().is_none() {
                return;
            }
            self.d.edges.push(Edge {
                from,
                to,
                label: None,
                line: Line::Invisible,
                start: Head::None,
                end: Head::None,
                minlen: 1,
                style: EdgeStyle::default(),
                on_cluster: [None; 2],
            });
        }
    }

    /// Where an edge meets composite `cid`: it enters at the first state of each region and leaves
    /// from the last, the first region's being the one drawn.
    fn composite_ends(&self, cid: usize, leaving: bool) -> Vec<usize> {
        let regions: Vec<usize> = (0..self.d.composites.len()).filter(|&r| self.d.composites[r].region && self.d.composites[r].parent == Some(cid)).collect();
        let scopes = if regions.is_empty() { vec![cid] } else { regions };
        let pick = |scope: usize| {
            let mut members = (0..self.d.states.len()).filter(|&i| self.d.states[i].kind != StateKind::Note && self.within(self.d.states[i].cluster, scope));
            if leaving { members.rfind(|&i| self.d.states[i].kind != StateKind::Start) } else { members.next() }
        };
        scopes.into_iter().filter_map(pick).collect()
    }

    fn description(&mut self, s: &str) -> Option<()> {
        let (id, desc) = s.split_once(':')?;
        let id = self.styles.strip_inline(id)?;
        if !valid_state_id(&id) {
            return None;
        }
        let idx = self.ensure_state(&id)?;
        let text = clean_quoted(desc);
        if !text.is_empty() {
            self.d.states[idx].desc.push(text);
        }
        Some(())
    }

    fn endpoint(&mut self, raw: &str, is_start: bool) -> Option<Vec<usize>> {
        if raw == "[*]" {
            self.budget()?;
            self.pseudo_seq += 1;
            let scope = self.stack.last().copied();
            let key = format!("__pseudo_{}_{}_{:?}", if is_start { "start" } else { "end" }, self.pseudo_seq, scope);
            let kind = if is_start { StateKind::Start } else { StateKind::End };
            self.d.states.push(StateNode { id: key, label: String::new(), desc: Vec::new(), kind, cluster: scope, style: NodeStyle::default() });
            return Some(vec![self.d.states.len() - 1]);
        }
        let id = self.styles.strip_inline(raw)?;
        if !valid_state_id(&id) {
            return None;
        }
        if let Some(&cid) = self.composite_ids.get(&id) {
            let ends = self.composite_ends(cid, is_start);
            if !ends.is_empty() {
                return Some(ends);
            }
        }
        Some(vec![self.ensure_state(&id)?])
    }

    /// A state named before its composite was declared (`[*] --> Busy`, then `state Busy {`) is
    /// that composite: its edges move onto the composite as if named after it, and it goes.
    fn resolve_composites(&mut self) {
        let mut moves: HashMap<usize, (Vec<usize>, Vec<usize>)> = HashMap::new();
        for (id, &cid) in &self.composite_ids {
            let Some(&at) = self.ids.get(id) else { continue };
            if self.within(self.d.states[at].cluster, cid) {
                continue;
            }
            let (enter, leave) = (self.composite_ends(cid, false), self.composite_ends(cid, true));
            if !enter.is_empty() && !leave.is_empty() {
                moves.insert(at, (enter, leave));
            }
        }
        if moves.is_empty() {
            return;
        }
        for e in 0..self.d.edges.len() {
            let (from, to) = (self.d.edges[e].from, self.d.edges[e].to);
            // Borrow the moved ends (or the one end itself) instead of a fresh `Vec` per edge.
            let from: &[usize] = moves
                .get(&from)
                .map_or(std::slice::from_ref(&from), |m| m.1.as_slice());
            let to: &[usize] = moves
                .get(&to)
                .map_or(std::slice::from_ref(&to), |m| m.0.as_slice());
            (self.d.edges[e].from, self.d.edges[e].to) = (from[0], to[0]);
            self.hold_regions(from, to);
        }
        // A dense mask of the states that go, so the remap and `retain` index instead of hashing.
        let mut gone = vec![false; self.d.states.len()];
        for &i in moves.keys() {
            gone[i] = true;
        }
        let mut remap = Vec::with_capacity(gone.len());
        let mut kept = 0;
        for &g in &gone {
            remap.push(kept);
            kept += usize::from(!g);
        }
        for e in &mut self.d.edges {
            (e.from, e.to) = (remap[e.from], remap[e.to]);
        }
        let mut gone = gone.into_iter();
        self.d.states.retain(|_| !gone.next().unwrap_or(false));
        self.ids.clear();
    }

    /// Whether `cluster` is composite `cid` or sits inside it.
    fn within(&self, mut cluster: Option<usize>, cid: usize) -> bool {
        for _ in 0..=MAX_DEPTH {
            match cluster {
                Some(c) if c == cid => return true,
                Some(c) => cluster = self.d.composites[c].parent,
                None => return false,
            }
        }
        false
    }

    /// `--` inside a composite: what came before becomes its first region, and a new one opens.
    fn divide(&mut self) -> Option<()> {
        let &top = self.stack.last()?;
        let parent = if self.d.composites[top].region {
            self.stack.pop();
            self.d.composites[top].parent?
        } else {
            let first = self.region(top)?;
            for st in &mut self.d.states {
                if st.cluster == Some(top) {
                    st.cluster = Some(first);
                }
            }
            for (i, c) in self.d.composites.iter_mut().enumerate() {
                if i != first && c.parent == Some(top) {
                    c.parent = Some(first);
                }
            }
            top
        };
        let next = self.region(parent)?;
        self.stack.push(next);
        Some(())
    }

    fn region(&mut self, parent: usize) -> Option<usize> {
        self.budget()?;
        if self.stack.len() >= MAX_DEPTH {
            self.limit = Some(ParseFail::DepthLimit(MAX_DEPTH));
            return None;
        }
        self.d.composites.push(Composite { title: String::new(), parent: Some(parent), region: true });
        Some(self.d.composites.len() - 1)
    }

    /// `right of A : text` on one line, or `left of A` opening a note that `end note` closes.
    fn note(&mut self, rest: &str) -> Option<()> {
        let (place, text) = rest.split_once(':').map_or((rest, None), |(p, t)| (p.trim(), Some(t)));
        let (side, target) = if place.get(..9).is_some_and(|p| p.eq_ignore_ascii_case("right of ")) {
            (Side::Right, &place[9..])
        } else if place.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("left of ")) {
            (Side::Left, &place[8..])
        } else {
            return None;
        };
        let target = target.trim();
        if !valid_state_id(target) {
            return None;
        }
        match text {
            Some(t) => self.add_note(target, side, &clean_quoted(t)),
            None => {
                self.mode = Mode::InNote { target: target.to_owned(), side, text: String::new() };
                Some(())
            }
        }
    }

    /// A note beside `target`, joined to it by a dotted line.
    fn add_note(&mut self, target: &str, side: Side, text: &str) -> Option<()> {
        let needed = if self.ids.contains_key(target) { 2 } else { 3 };
        self.reserve_budget(needed)?;
        self.d.states.reserve(needed - 1);
        self.d.edges.reserve(1);
        let at = self.ensure_state(target)?;
        let cluster = self.d.states[at].cluster;
        let id = format!("__note_{}", self.d.states.len());
        self.d.states.push(StateNode { id, label: text.to_owned(), desc: Vec::new(), kind: StateKind::Note, cluster, style: NodeStyle::default() });
        let note = self.d.states.len() - 1;
        let (from, to) = if side == Side::Left { (note, at) } else { (at, note) };
        self.d.edges.push(Edge { from, to, label: None, line: Line::Dotted, start: Head::None, end: Head::None, minlen: 1, style: EdgeStyle::default(), on_cluster: [None; 2] });
        Some(())
    }

    fn ensure_state(&mut self, id: &str) -> Option<usize> {
        let cluster = self.stack.last().copied();
        if let Some(&i) = self.ids.get(id) {
            if self.d.states[i].cluster.is_none() {
                self.d.states[i].cluster = cluster;
            }
            return Some(i);
        }
        self.budget()?;
        self.d.states.push(StateNode {
            id: id.to_owned(),
            label: id.to_owned(),
            desc: Vec::new(),
            kind: StateKind::Normal,
            cluster,
            style: NodeStyle::default(),
        });
        let idx = self.d.states.len() - 1;
        self.ids.insert(id.to_owned(), idx);
        Some(idx)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

/// `"Label" as id`, `Label as id` or a bare `id`.
fn name_and_label(core: &str) -> Option<(&str, String)> {
    if let Some(after_q) = core.strip_prefix('"') {
        let end_q = after_q.find('"')?;
        let label = clean_quoted(&core[..end_q + 2]);
        let id = after_q[end_q + 1..].trim().strip_prefix("as ")?.trim();
        Some((id, label))
    } else if let Some((label, id)) = core.split_once(" as ") {
        Some((id.trim(), clean_quoted(label)))
    } else {
        Some((core.trim(), clean_quoted(core)))
    }
}

fn valid_state_id(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// A multi-line note's text: every line is stored after a `\n`, so dropping the first one gives
/// the lines joined by `\n` (an empty first line still keeps its own `\n`).
fn note_text(text: &str) -> &str {
    text.strip_prefix('\n').unwrap_or(text)
}

const SPACING: Spacing = Spacing { node: 34.0, rank: 42.0, cluster: 14.0 };

pub(crate) fn draw(d: &StateDiagram, paint: &DiagramStyle, hover: Option<(Hover, Color)>) -> Option<Scene> {
    let nodes: Vec<DrawNode> = d
        .states
        .iter()
        .map(|s| match s.kind {
            StateKind::Start => DrawNode::Start { cluster: s.cluster },
            StateKind::End => DrawNode::End { cluster: s.cluster },
            StateKind::Bar => DrawNode::Bar { cluster: s.cluster },
            StateKind::Choice => DrawNode::Shape {
                shape: NodeShape::Diamond,
                label: Measured::default(),
                size: [28.0, 28.0],
                cluster: s.cluster,
                style: s.style,
            },
            StateKind::Note => {
                let label = measure_balanced(&s.label, paint.font);
                DrawNode::Shape { shape: NodeShape::Note, size: node_size(NodeShape::Note, label.size), label, cluster: s.cluster, style: s.style }
            }
            StateKind::Normal => {
                let label = if s.desc.is_empty() {
                    measure_balanced(&s.label, paint.font)
                } else {
                    // One exact-size buffer instead of a joined temporary copied again by `format!`.
                    let len = s.label.len() + s.desc.iter().map(|d| d.len() + 1).sum::<usize>();
                    let mut full = String::with_capacity(len);
                    full.push_str(&s.label);
                    for d in &s.desc {
                        full.push('\n');
                        full.push_str(d);
                    }
                    measure_balanced(&full, paint.font)
                };
                DrawNode::Shape { shape: NodeShape::Round, size: node_size(NodeShape::Round, label.size), label, cluster: s.cluster, style: s.style }
            }
        })
        .collect();
    let clusters: Vec<ClusterSpec> = d.composites.iter().map(|c| ClusterSpec { title: c.title.clone(), parent: c.parent }).collect();
    let names = Names::new(d.states.iter().map(|s| s.id.clone()).collect(), &d.edges, Vec::new());
    let mut c = layered_canvas(d.dir, &nodes, &names.nodes, &d.edges, &clusters, &SPACING, paint, hover)?;
    c.names = names;
    c.finish_fit(paint)
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
