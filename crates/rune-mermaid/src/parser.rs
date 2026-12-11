use crate::error::SourceLine;
use crate::{MAX_ITEMS, MAX_ITEMS_CEILING, MermaidError, chart, clean_quoted, graph, sequence};

pub(crate) enum Diagram {
    Flowchart(graph::flowchart::Flowchart),
    Sequence(sequence::Sequence),
    State(graph::state::StateDiagram),
    Class(graph::class::ClassDiagram),
    Er(graph::er::ErDiagram),
    Gantt(chart::gantt::Gantt),
    Pie(chart::pie::Pie),
    Mindmap(chart::mindmap::Mindmap),
    Timeline(chart::timeline::Timeline),
    Journey(chart::journey::Journey),
    Git(chart::git::GitGraph),
    Quadrant(chart::quadrant::Quadrant),
    XyChart(chart::xychart::XyChart),
    Sankey(chart::sankey::Sankey),
    Block(graph::block::BlockDiagram),
    Requirement(graph::requirement::Requirements),
    C4(graph::c4::C4),
}

pub(crate) struct Parsed {
    pub kind: String,
    pub title: Option<String>,
    pub diagram: Diagram,
}

/// Whether `src`, the complete lines of a diagram still arriving, may draw once more arrive: it
/// has no header yet (only blank lines, comments or front matter), or its header names a type
/// this crate draws.
pub fn may_draw(src: &str) -> bool {
    let (_, mut lines) = cleaned(src);
    lines.next().is_none_or(|header| KINDS.contains(&header.text.split_once(|c: char| c.is_whitespace() || c == ';').map_or(header.text, |h| h.0)))
}

/// Every diagram type [`parse`] reads, by its header's first word.
const KINDS: &[&str] = &[
    "graph", "flowchart", "sequenceDiagram", "stateDiagram", "stateDiagram-v2", "classDiagram", "erDiagram", "gantt", "pie",
    "mindmap", "timeline", "journey", "gitGraph", "gitGraph:", "quadrantChart", "xychart-beta", "xychart", "sankey-beta",
    "sankey", "block-beta", "block", "requirementDiagram", "C4Context", "C4Container", "C4Component", "C4Dynamic",
    "C4Deployment",
];

/// `src`'s front-matter title, and its lines with their line numbers and indents, without
/// comments, directives and front matter.
pub(super) fn cleaned(src: &str) -> (Option<String>, impl Iterator<Item = SourceLine<'_>>) {
    let mut in_directive = false;
    let mut lines = src.lines().enumerate().filter_map(move |(idx, raw)| {
        let line = raw.trim();
        let (indent, text) = if in_directive || line.starts_with("%%{") {
            let Some((_, rest)) = line.split_once("}%%") else {
                in_directive = true;
                return None;
            };
            in_directive = false;
            (0, rest.trim())
        } else {
            // Mindmaps nest by indentation.
            (raw.len() - raw.trim_start().len(), line)
        };
        (!text.is_empty() && !text.starts_with("%%")).then_some(SourceLine { line: idx + 1, indent, text })
    }).peekable();
    let mut fm_title = None;
    // A front-matter block (`---` … `---`) may carry `title: …` and config.
    if lines.peek().map(|l| l.text) == Some("---") {
        lines.next();
        for l in lines.by_ref() {
            if l.text == "---" {
                break;
            }
            if let Some(rest) = l.text.strip_prefix("title:") {
                let t = clean_quoted(rest);
                if !t.is_empty() {
                    fm_title = Some(t);
                }
            }
        }
    }
    (fm_title, lines)
}

pub(crate) fn parse(src: &str) -> Option<Parsed> {
    parse_with(src, MAX_ITEMS)
}

pub(crate) fn parse_with(src: &str, max_items: usize) -> Option<Parsed> {
    try_parse_with(src, max_items).ok()
}

pub(crate) fn try_parse_with(src: &str, max_items: usize) -> Result<Parsed, MermaidError> {
    // Defensive: a bug in a parser must cost a diagram, not the app. Search asks whether a fence
    // draws without laying it out, and so outside the layout's own guard, where a panic would
    // escape into `find`. The `?` carries the barrier's error (a panic) out; its `Ok` is the
    // parse's own result.
    guarded(|| parse_inner(src, max_items))?
}

/// Runs `f`, turning a panic into [`MermaidError::InternalError`].
pub(super) fn guarded<T>(f: impl FnOnce() -> T) -> Result<T, MermaidError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| MermaidError::InternalError)
}

fn parse_inner(src: &str, max_items: usize) -> Result<Parsed, MermaidError> {
    let max_items = max_items.clamp(1, MAX_ITEMS_CEILING);
    let (fm_title, mut lines) = cleaned(src);
    let Some(header_line) = lines.next() else {
        return Err(MermaidError::Empty);
    };
    let (kind, rest) = header_line.text.split_once(|c: char| c.is_whitespace() || c == ';').unwrap_or((header_line.text, ""));
    let header = SourceLine { line: header_line.line, indent: 0, text: rest };
    let body: Vec<SourceLine<'_>> = lines.collect();
    let res = match kind {
        "graph" | "flowchart" => graph::flowchart::parse(header, &body, max_items).map(|f| (f.title.clone(), Diagram::Flowchart(f))),
        "sequenceDiagram" => sequence::parse(header, &body, max_items).map(|s| (s.title.clone(), Diagram::Sequence(s))),
        "stateDiagram" | "stateDiagram-v2" => graph::state::parse(header, &body, max_items).map(|s| (s.title.clone(), Diagram::State(s))),
        "classDiagram" => graph::class::parse(header, &body, max_items).map(|c| (c.title.clone(), Diagram::Class(c))),
        "erDiagram" => graph::er::parse(header, &body, max_items).map(|e| (e.title.clone(), Diagram::Er(e))),
        "gantt" => chart::gantt::parse(header, &body, max_items).map(|g| (g.title.clone(), Diagram::Gantt(g))),
        "pie" => chart::pie::parse(header, &body, max_items).map(|p| (p.title.clone(), Diagram::Pie(p))),
        "mindmap" => chart::mindmap::parse(&body, max_items).map(|m| (None, Diagram::Mindmap(m))),
        "timeline" => chart::timeline::parse(rest, &body, max_items).map(|t| (t.title.clone(), Diagram::Timeline(t))),
        "journey" => chart::journey::parse(&body, max_items).map(|j| (j.title.clone(), Diagram::Journey(j))),
        "gitGraph" | "gitGraph:" => chart::git::parse(rest, &body, max_items).map(|g| (None, Diagram::Git(g))),
        "quadrantChart" => chart::quadrant::parse(&body, max_items).map(|q| (q.title.clone(), Diagram::Quadrant(q))),
        "xychart-beta" | "xychart" => chart::xychart::parse(rest, &body, max_items).map(|x| (x.title.clone(), Diagram::XyChart(x))),
        "sankey-beta" | "sankey" => chart::sankey::parse(&body, max_items).map(|s| (None, Diagram::Sankey(s))),
        "block-beta" | "block" => graph::block::parse(&body, max_items).map(|b| (None, Diagram::Block(b))),
        "requirementDiagram" => graph::requirement::parse(&body, max_items).map(|r| (None, Diagram::Requirement(r))),
        "C4Context" | "C4Container" | "C4Component" | "C4Dynamic" | "C4Deployment" => {
            graph::c4::parse(kind, &body, max_items).map(|c| (c.title.clone(), Diagram::C4(c)))
        }
        _ => return Err(MermaidError::UnsupportedDiagram { header: kind.to_owned() }),
    };
    let (body_title, diagram) = res.map_err(|fail| fail.into_error(kind))?;
    Ok(Parsed { kind: kind.to_owned(), title: body_title.or(fm_title), diagram })
}
