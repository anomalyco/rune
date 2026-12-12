//! Native ```` ```mermaid ```` diagrams inside [`crate::Markdown`], backed by [`rune_mermaid`].
//!
//! Covers flowcharts (`graph`/`flowchart` in `TD`/`TB`/`BT`/`LR`/`RL` with subgraphs, all node
//! shapes including `@{ shape: … }`, link styles and `style`/`classDef`/`linkStyle` tints),
//! sequence diagrams (`sequenceDiagram` with participants and their v11 types, actors, `box`
//! groups, `rect` bands, activations, notes, frames, `create`/`destroy` and `autonumber`), state
//! diagrams (`stateDiagram`/`stateDiagram-v2` with `[*]`, composite states and `--` regions,
//! notes, `<<choice>>` and `<<fork>>`/`<<join>>`), class diagrams (`classDiagram` with fields,
//! methods, stereotypes, namespaces and UML relations), entity-relationship diagrams
//! (`erDiagram` with attribute tables and crow's-foot cardinalities), gantt charts (`gantt` with
//! sections, durations, `after`/`until` links and `excludes`), pie charts (`pie`, with
//! `showData`), mindmaps (`mindmap`), timelines (`timeline`), user journeys (`journey`), git
//! graphs (`gitGraph` with branches, merges, cherry-picks, tags and commit types), quadrant
//! charts (`quadrantChart`), XY charts (`xychart-beta` bars and lines, upright or horizontal),
//! sankey diagrams (`sankey-beta`), block diagrams (`block-beta` with columns, spans, groups and
//! block arrows), requirement diagrams (`requirementDiagram`) and C4 diagrams (`C4Context`,
//! `C4Container`, `C4Component`, `C4Dynamic` and `C4Deployment`). Lines that don't read are
//! skipped and the rest draws; an unknown diagram type, or a source where nothing reads, returns
//! `None`, and [`crate::Markdown`] falls back to the code block.

use rune::El;

use crate::markdown::{DiagramPaint, MarkdownStyle};

pub use rune_mermaid::{
    DiagramStyle, Drawing, DrawingModel, FlowchartGeometry, Hover, MermaidError, may_draw,
    render_svg,
    render_svg_bare, set_web_mermaid_url, set_web_waker, supported, supported_with,
    try_prepare_drawing, try_render_drawing, try_render_svg, try_render_svg_bare,
    try_render_with_hover, web_ready_generation,
};

/// Prepare the drawn label runs for a viewer that searches and highlights a diagram.
pub fn prepare(src: &str, style: &MarkdownStyle, max_width: f32) -> Option<DrawingModel> {
    try_prepare(src, style, max_width).ok()
}

/// Like [`prepare`], returning a [`MermaidError`] explaining why `src` produced no diagram.
pub fn try_prepare(src: &str, style: &MarkdownStyle, max_width: f32) -> Result<DrawingModel, MermaidError> {
    let paint = &style.diagram;
    let mut full = self::style(style);
    full.max_width = max_width;
    rune_mermaid::try_prepare_drawing(src, &full, hover(paint), paint.hover)
}

/// `src` drawn as a diagram card with `style`'s diagram colours, or `None` when it is outside
/// the supported subset.
pub fn render(src: &str, style: &MarkdownStyle) -> Option<El> {
    try_render(src, style).ok()
}

/// Like [`render`], returning a [`MermaidError`] explaining why `src` produced no diagram.
pub fn try_render(src: &str, style: &MarkdownStyle) -> Result<El, MermaidError> {
    let paint = &style.diagram;
    let card = rune_mermaid::try_render_with_hover(src, &self::style(style), hover(paint), paint.hover)?;
    Ok(card.role("figure").label(kind(src)).description(src.trim()))
}

/// `src` rendered as a static, self-contained framed-card SVG document with `style`'s diagram
/// colours, or `None` when it is outside the supported subset.
pub fn svg(src: &str, style: &MarkdownStyle) -> Option<String> {
    try_svg(src, style).ok()
}

/// Like [`svg`], returning a [`MermaidError`] explaining why `src` produced no diagram.
pub fn try_svg(src: &str, style: &MarkdownStyle) -> Result<String, MermaidError> {
    rune_mermaid::try_render_svg(src, &self::style(style))
}

/// Like [`svg`], without the surrounding card frame or card padding.
pub fn svg_bare(src: &str, style: &MarkdownStyle) -> Option<String> {
    try_svg_bare(src, style).ok()
}

/// Like [`svg_bare`], returning a [`MermaidError`] explaining why `src` produced no diagram.
pub fn try_svg_bare(src: &str, style: &MarkdownStyle) -> Result<String, MermaidError> {
    rune_mermaid::try_render_svg_bare(src, &self::style(style))
}

/// [`render`]'s title and drawing without the card, laid out for a card `max_width` points wide
/// rather than `style`'s column: a lightbox passes the window's width, so a wide flowchart draws
/// as it reads best instead of turned to fit the column, and a chart fills the room. For a
/// viewer that frames and scales the drawing itself.
pub fn drawing(src: &str, style: &MarkdownStyle, max_width: f32) -> Option<Drawing> {
    try_drawing(src, style, max_width).ok()
}

/// Like [`drawing`], returning a [`MermaidError`] explaining why `src` produced no diagram.
pub fn try_drawing(src: &str, style: &MarkdownStyle, max_width: f32) -> Result<Drawing, MermaidError> {
    let paint = &style.diagram;
    let mut full = self::style(style);
    full.max_width = max_width;
    let mut d = rune_mermaid::try_render_drawing(src, &full, hover(paint), paint.hover)?;
    d.el = std::mem::replace(&mut d.el, rune::el()).role("figure").label(kind(src)).description(src.trim());
    Ok(d)
}

/// How a `mermaid` fence is being drawn this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FenceState {
    /// The document is still arriving: the fence may grow again.
    pub(crate) streaming: bool,
    /// The fence's closing line has not arrived.
    pub(crate) open: bool,
}

fn hover(paint: &DiagramPaint) -> Hover {
    match (paint.hover.a > 0.0, paint.hover_neighbours) {
        (false, _) => Hover::Off,
        (true, false) => Hover::Edges,
        (true, true) => Hover::Neighbours,
    }
}

/// `src` drawn as a diagram card for a fence in `state`.
///
/// An open fence in a live stream only grows ([`rune_mermaid::render_streaming`]), holding its
/// layout to the last line, and with a `fence` identity keeps its last good drawing over complete
/// lines that draw nothing. A closed fence, or an open one whose stream has ended, is final and
/// lays out once ([`rune_mermaid::render_streamed`]), so its source shows when it does not draw.
/// Motion only chooses transitions (`El::instant_changes`, applied by the caller): an open fence
/// still grows line by line with it off.
pub(crate) fn diagram(
    src: &str,
    md: &MarkdownStyle,
    state: FenceState,
    fence: Option<rune_mermaid::FenceId>,
) -> Option<El> {
    let paint = &md.diagram;
    let diag_style = style(md);
    let card = if state.streaming && state.open {
        match fence {
            Some(fence) => {
                rune_mermaid::try_render_streaming_fence(src, &diag_style, hover(paint), paint.hover, fence)
                    .ok()
                    .map(|d| d.el)
            }
            None => rune_mermaid::render_streaming(src, &diag_style, hover(paint), paint.hover),
        }
    } else {
        if let Some(fence) = fence {
            rune_mermaid::forget_fence(fence);
        }
        if state.streaming {
            rune_mermaid::render_streamed(src, &diag_style, hover(paint), paint.hover)
        } else {
            rune_mermaid::render_with_hover(src, &diag_style, hover(paint), paint.hover)
        }
    }?;
    // A drawing says nothing to a screen reader: it reads the diagram's kind, then its source.
    Some(card.role("figure").label(kind(src)).description(src.trim()))
}

/// What a diagram's first word says it is, as a reader names it.
fn kind(src: &str) -> &'static str {
    let first = src.split_whitespace().find(|w| !w.starts_with("%%")).unwrap_or("");
    match first.trim_end_matches("-beta").trim_end_matches("-v2") {
        "graph" | "flowchart" => "Flowchart",
        "sequenceDiagram" => "Sequence diagram",
        "stateDiagram" => "State diagram",
        "classDiagram" => "Class diagram",
        "erDiagram" => "Entity relationship diagram",
        "gantt" => "Gantt chart",
        "pie" => "Pie chart",
        "mindmap" => "Mind map",
        "timeline" => "Timeline",
        "journey" => "User journey",
        "gitGraph" => "Git graph",
        "quadrantChart" => "Quadrant chart",
        "xychart" => "XY chart",
        "sankey" => "Sankey diagram",
        "block" => "Block diagram",
        "requirementDiagram" => "Requirement diagram",
        c if c.starts_with("C4") => "C4 diagram",
        _ => "Diagram",
    }
}

/// `md`'s diagram paint and flowchart geometry as `rune_mermaid`'s style.
fn style(md: &MarkdownStyle) -> DiagramStyle {
    let paint = &md.diagram;
    let mut s = DiagramStyle::neutral(false)
        .min_scale(paint.min_scale)
        .max_items(paint.max_items)
        .flowchart_geometry(md.diagram_flowchart);
    s.text = paint.text;
    s.muted = paint.muted;
    s.surface = paint.surface;
    s.surface_border = paint.surface_border;
    s.node_fill = paint.node_fill;
    s.node_border = paint.node_border;
    s.line = paint.line;
    s.cluster_fill = paint.cluster_fill;
    s.note_fill = paint.note_fill;
    s.note_border = paint.note_border;
    s.font = paint.font;
    s.max_width = paint.max_width;
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kit_mermaid_svg_and_reexports_render_framed_and_bare() {
        let md = MarkdownStyle::neutral(false);
        let src = "flowchart LR\n  A[One] --> B[Two]\n";
        let framed = svg(src, &md).expect("kit mermaid::svg");
        let bare = svg_bare(src, &md).expect("kit mermaid::svg_bare");
        let direct = render_svg(src, &DiagramStyle::neutral(false)).expect("re-exported render_svg");
        assert!(framed.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg""#));
        assert!(framed.contains("<rect "));
        assert!(!bare.contains("<rect "));
        assert!(direct.contains(">One</text>"));
        assert!(svg("unsupported", &md).is_none());
    }

    #[test]
    fn kit_mermaid_try_apis_expose_errors_and_preserve_option_behavior() {
        let md = MarkdownStyle::neutral(false);
        let valid = "flowchart LR\n  A[One] --> B[Two]\n";
        let unknown = "kanban\n  col[Item]";
        let empty = "   \n%% only comment";
        let no_items = "flowchart LR\n  not valid syntax";

        assert_eq!(try_svg(valid, &md).ok(), svg(valid, &md));
        assert_eq!(try_svg_bare(valid, &md).ok(), svg_bare(valid, &md));
        assert!(try_render(valid, &md).is_ok());
        assert!(try_drawing(valid, &md, 680.0).is_ok());
        assert!(try_prepare(valid, &md, 680.0).is_ok());
        assert!(try_render_svg(valid, &DiagramStyle::neutral(false)).is_ok());
        assert!(try_render_svg_bare(valid, &DiagramStyle::neutral(false)).is_ok());

        assert_eq!(try_svg(unknown, &md), Err(MermaidError::UnsupportedDiagram { header: "kanban".into() }));
        assert_eq!(try_svg_bare(empty, &md), Err(MermaidError::Empty));
        assert_eq!(
            try_render(no_items, &md).err(),
            Some(MermaidError::NoItems {
                diagram: "flowchart".into(),
                line: Some(2),
                statement: Some("not valid syntax".into()),
            })
        );
        assert_eq!(try_drawing(unknown, &md, 680.0).err(), Some(MermaidError::UnsupportedDiagram { header: "kanban".into() }));
        assert_eq!(try_prepare(unknown, &md, 680.0).err(), Some(MermaidError::UnsupportedDiagram { header: "kanban".into() }));
        assert_eq!(
            try_render_svg(unknown, &DiagramStyle::neutral(false)),
            Err(MermaidError::UnsupportedDiagram { header: "kanban".into() })
        );

        let small = MarkdownStyle::neutral(false).diagram_max_items(2);
        assert_eq!(
            try_svg("flowchart TD\n  A --> B\n  B --> C", &small),
            Err(MermaidError::ItemLimitExceeded { diagram: "flowchart".into(), limit: 2, kind: "items" })
        );
    }

    #[test]
    fn markdown_mermaid_fence_rendering_and_fallback_remain_unchanged() {
        let md = MarkdownStyle::neutral(false);
        // Valid fence renders a diagram card; invalid fence returns None so Markdown falls back to code block.
        let final_fence = FenceState { streaming: false, open: false };
        assert!(diagram("flowchart LR\n  A --> B", &md, final_fence, None).is_some());
        assert!(diagram("kanban\n  todo", &md, final_fence, None).is_none());
        let doc = "```mermaid\nflowchart LR\n  A --> B\n```\n\n```mermaid\nkanban\n  todo\n```\n".to_owned();
        let mut rt = rune::Runtime::new(
            doc,
            |src: &String, _: &mut rune::Cx<String>| {
                let st = MarkdownStyle::neutral(false);
                rune::col().w(680.0).child(crate::Markdown::new(src).render(&st).key("md"))
            },
            (680.0, 800.0),
            rune::Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
        assert!(keys.iter().any(|k| k == "diagram"), "valid fence renders diagram: {keys:?}");
        assert!(keys.iter().any(|k| k == "source"), "invalid fence falls back to code block: {keys:?}");
    }

    #[test]
    fn kit_markdown_style_flowchart_geometry_hashes_and_renders() {
        use std::hash::{Hash, Hasher};

        let hash_of = |s: &MarkdownStyle| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            s.hash(&mut h);
            h.finish()
        };

        let base = MarkdownStyle::neutral(false);
        let geom = FlowchartGeometry::default()
            .rect_min_size([140.0, 32.0])
            .rect_padding([12.0, 4.0])
            .rect_radius(6.0)
            .node_spacing(16.0)
            .rank_spacing(24.0);
        let custom = base.clone().diagram_flowchart_geometry(geom);
        assert_eq!(custom.diagram_flowchart(), geom);
        assert_ne!(hash_of(&base), hash_of(&custom));

        let flow_src = "flowchart LR\n  A[One] --> B[Two]\n";
        let d0 = drawing(flow_src, &base, 680.0).expect("default drawing");
        let d1 = drawing(flow_src, &custom, 680.0).expect("custom drawing");
        assert!(d1.size[0] > d0.size[0], "wider min rects grow flowchart width: {:?} vs {:?}", d1.size, d0.size);
        assert_ne!(svg_bare(flow_src, &base), svg_bare(flow_src, &custom));

        let state_src = "stateDiagram-v2\n  Idle --> Running\n";
        assert_eq!(svg_bare(state_src, &base), svg_bare(state_src, &custom));
    }
}
