//! Native ```` ```mermaid ```` diagrams: flowcharts, sequence, state, class and
//! entity-relationship diagrams, gantt and pie charts, mindmaps, timelines, user journeys, git
//! graphs, quadrant and XY charts, sankey, block, requirement and C4 diagrams, parsed and laid out
//! in Rust and drawn with Rune shapes and text, so they theme with the app and stay crisp at
//! any scale. No JavaScript, web view or network on native targets; on browser
//! `wasm32-unknown-unknown`, diagram parsing, layout, and SVG export run inside a lazily-fetched
//! `mermaid.wasm` WebAssembly module so the main web bundle stays small.
//!
//! **Flowcharts** (`graph` or `flowchart`, directions `TD`/`TB`/`BT`/`LR`/`RL`): node shapes
//! `[rect]`, `(rounded)`, `([stadium])`, `[[subroutine]]`, `[(cylinder)]`, `((circle))`,
//! `(((double circle)))`, `>asymmetric]`, `{diamond}`, `{{hexagon}}`, `[/lean right/]`,
//! `[\lean left\]`, `[/trapezoid\]`, `[\inverted trapezoid/]`, and every v11
//! `@{ shape: …, label: … }` name and alias (documents, stacked shapes, cylinders, braces,
//! markers, bang, cloud and the rest; icons and images draw as their frame); edge ids
//! (`A e1@--> B`, with `e1@{ … }` settings read and left out); links `-->`, `---`, `-.->`, `==>`, `~~~`, `<-->`, `--o`, `--x`,
//! longer forms for longer links, labels as `-- text -->`, `-- "text" -->` or `-->|text|`; chains
//! (`A --> B --> C`), `&` groups, quoted labels, `<br>` and `\n` breaks, nested `subgraph … end`
//! (including edges to/from subgraph ids), node tints from `style`/`classDef`/`class`/`:::class`,
//! and edge tints from `linkStyle`.
//!
//! **Sequence diagrams** (`sequenceDiagram`): `participant` and `actor` with `as` aliases;
//! `box` participant column groups; `rect` highlight bands; messages `->`, `-->`, `->>`, `-->>`,
//! `-x`, `--x`, `-)`, `--)`, `<<->>` and `<<-->>`, with `+`/`-` activation; `activate` and
//! `deactivate`; `Note left of|right of|over A[,B]`; `autonumber [start [step]]` and
//! `autonumber off`; `create` and `destroy`; v11 participant types (`@{ "type": "database" }`:
//! boundary, control, entity, database, collections, queue); and `loop`, `alt`/`else`, `opt`,
//! `par`/`and`, `critical`/`option` and `break` frames.
//!
//! **State diagrams** (`stateDiagram` or `stateDiagram-v2`): `direction TB|BT|LR|RL`, `[*]`
//! start and end pseudostates, `state "Label" as id`, `state id <<choice>>` (`<<fork>>`,
//! `<<join>>`), `id : description`, transitions `A --> B : label`, composite `state Name { … }`
//! with `--` concurrent regions, and `note left of|right of` notes, on one line or up to `end note`.
//!
//! **Class diagrams** (`classDiagram`): `class Name { +field \n +method() }`, `Name : +member`,
//! `<<trait>>` / `<<enum>>` stereotypes, `namespace Name { … }`, and UML relationships `<|--`,
//! `*--`, `o--`, `-->`, `..>`, `..|>`, `--` and `..` with labels and cardinalities.
//!
//! **Entity-relationship diagrams** (`erDiagram`): entities with `{ type name PK, FK "comment" }`
//! attribute tables, `name["Alias"]` and quoted names, relationships in crow's-foot notation
//! (`||`, `|o`, `}|`, `}o` either side of `--` or `..`, or worded: `only one to zero or more`,
//! `optionally to`) with labels, `direction`, and `classDef`/`class`/`style` tints.
//!
//! **Gantt charts** (`gantt`): `dateFormat` (dayjs tokens), `axisFormat` (d3 `%` codes),
//! `tickInterval`, `section`s, tasks `Name :[done|active|crit|milestone|vert,] [id,] [start,]
//! end` with dates, durations (`3d`, `1w`, `12h`), `after a b` and `until a`, `excludes`
//! (weekends, weekdays, dates; `weekend friday`) and `inclusiveEndDates`. Times have no zone,
//! and there is no today marker, so a chart draws the same anywhere.
//!
//! **Pie charts** (`pie`): `showData`, `title`, and `"Label" : value` slices.
//!
//! **Mindmaps** (`mindmap`): nesting by indentation from one root, node shapes `[square]`,
//! `(rounded)`, `((circle))`, `))bang((`, `)cloud(` and `{{hexagon}}`, with `::icon(…)` and
//! `:::class` read and left out. Branches split to either side of the root, each in its colour.
//!
//! **Timelines** (`timeline`, `timeline TD`): `title`, `section`s, and `period : event : event`
//! with `: event` continuation lines. Periods that don't fit across run top to bottom.
//!
//! **User journeys** (`journey`): `title`, `section`s, and `Task: score: actor, actor` tasks, with a
//! face for each score from 1 to 5 and a legend of actors.
//!
//! **Git graphs** (`gitGraph`, `gitGraph TB:`, `gitGraph BT:`): `commit` with `id`, `tag` and
//! `type: NORMAL | REVERSE | HIGHLIGHT`, `branch` (with `order`), `checkout`/`switch`, `merge` and
//! `cherry-pick`. Commits without an `id` are unlabelled.
//!
//! **Quadrant charts** (`quadrantChart`): `title`, `x-axis`/`y-axis` with `low --> high` ends,
//! `quadrant-1` to `quadrant-4`, and `Name: [x, y]` points with `radius`, `color`, `stroke-color`
//! and `stroke-width`, inline or from `classDef` and `:::class`.
//!
//! **XY charts** (`xychart-beta`, `xychart-beta horizontal`): `title`, `x-axis` as `[categories]`
//! or `min --> max`, `y-axis "title" min --> max`, and `bar` and `line` series (optionally named,
//! with a legend). Without a y range the axis rounds out from the data and takes in zero.
//!
//! **Sankey diagrams** (`sankey-beta`): `source,target,value` CSV rows with quoted fields. Nodes
//! sit in columns by their longest path, sinks last, joined by bands as thick as their flow.
//!
//! **Block diagrams** (`block-beta`): `columns n`, blocks with the flowchart shapes, `id:n` spans,
//! `space[:n]`, nested `block[:id[:n]] … end` groups, block arrows `id<["label"]>(right|left|up|down|x|y)`,
//! edges with labels, and `style`/`classDef`/`class`. Blocks fill rows left to right and wrap.
//!
//! **Requirement diagrams** (`requirementDiagram`): `requirement` (and the functional, interface,
//! performance, physical and design-constraint kinds) and `element` blocks with their fields,
//! `a - satisfies -> b` and `b <- copies - a` relationships of the seven kinds, `direction`, and
//! `style`/`classDef`/`class`/`:::class`.
//!
//! **C4 diagrams** (`C4Context`, `C4Container`, `C4Component`, `C4Dynamic`, `C4Deployment`):
//! `Person`, `System`, `Container` and `Component` with their `Db`, `Queue` and `_Ext` forms;
//! `Boundary`, `Enterprise_Boundary`, `System_Boundary`, `Container_Boundary` and
//! `Deployment_Node`/`Node` frames, nested; `Rel`, `BiRel`, `Rel_Back`, the `Rel_U`/`D`/`L`/`R`
//! forms and `RelIndex`, with technology, numbered in `C4Dynamic`. Style and layout updates are
//! read and left out.
//!
//! **Leniency.** A statement that doesn't read is skipped and the rest still draws; a shape opener
//! without its closer (`B[/items split view]`) is a plain rectangle holding the text as written;
//! blocks left open close at the end. [`render`] returns `None`, so callers can show the source,
//! only for a diagram type it doesn't know (kanban, packet, architecture, …), when nothing reads,
//! or past the size bounds (400 items by default — configurable up to 1,500 via
//! [`DiagramStyle::max_items`] — and nesting 8 deep).
//!
//! **Streaming.** Each node, edge, participant, message and frame is its own element, keyed by
//! what it is (a flowchart node by its id), so a diagram rebuilt as its source grows keeps what
//! it has drawn. [`render_streaming`] brings each new one in on its own: nodes fade and grow in,
//! edges and messages draw on from source to target with the arrowhead landing last, frames
//! fade; anything already there glides to its new place. While it streams the diagram only grows:
//! each build holds to the last one's ranks, order and places, so nothing doubles back and no gap
//! closes. [`render_streamed`] lays the finished source out as [`render`] and
//! [`render_with_hover`] do (they draw everything the frame it mounts), so a diagram settles in
//! one glide once it has all arrived and doesn't move after.
//!
//! A complete line that draws nothing must not take the drawing before it off screen.
//! [`try_render_streaming_fence`] draws one open fence by its [`FenceId`]: the same complete
//! lines cost a comparison, a line that only extends the last one builds once held to its
//! layouts, and a line that reads into no drawing at all leaves the last drawing that did paint
//! in place (`held`) until a later line draws again, the fence closes ([`forget_fence`]), or
//! the stream ends. The drawing is kept per fence, never as the answer for its failing text.
//!
//! **SVG-only builds.** Disable default features (`default-features = false`) to parse diagrams and
//! export static SVG via [`try_render_svg`] and [`try_render_svg_bare`] without linking the `rune`
//! UI runtime or `procwatch`. Without `ui`, text is measured with [`ApproxTextMeasurer`]; callers
//! with their own font metrics can pass a [`TextMeasurer`] to [`try_render_svg_with`] or
//! [`try_render_svg_bare_with`].

#![forbid(unsafe_code)]

#[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
mod bridge;
mod canvas;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod chart;
#[cfg(all(feature = "ui", any(test, all(target_arch = "wasm32", target_os = "unknown"))))]
mod coalesce;
mod compat;
mod error;
#[cfg(feature = "ui")]
mod fence;
#[cfg(all(test, feature = "ui", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "fence_tests.rs"]
mod fence_tests;
#[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
mod fetch;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod graph;
mod header;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod layout;
#[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
mod measure;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod parser;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod sequence;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod sheet;
#[cfg_attr(not(feature = "ui"), allow(dead_code))]
mod steady_mem;
mod style;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod syntax;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests;
#[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
mod wasm_host;
#[cfg(feature = "ui")]
mod web_state;
#[cfg(any(test, all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod wire;
#[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
mod worker;

#[cfg(feature = "ui")]
use rune::El;
use rune_core::{oklch, oklcha, tok};

#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
use canvas::Scene;
#[cfg(feature = "ui")]
use canvas::scenes;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
use parser::{Diagram, parse, parse_with, try_parse_with};
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
use parser::{Parsed, cleaned, guarded};

#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use rune_core::sort;
pub(crate) use rune_core::tls;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use sheet::{
    EdgeStyle, NodeStyle, StyleSheet, adapt_fill, adapt_stroke, oklab_mix, parse_color_spec,
    parse_edge_style_props, parse_px, parse_style_props,
};
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use style::MAX_DEPTH;
pub(crate) use style::{MAX_ITEMS, MAX_ITEMS_CEILING};
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use syntax::{Cur, clean, clean_quoted, keyword, parse_title_rest, statements, word};

#[cfg(feature = "ui")]
pub use canvas::drawing::DrawingModel;
#[cfg(feature = "ui")]
pub use canvas::drawing::prepare_drawing;
#[cfg(feature = "ui")]
pub use canvas::drawing::try_prepare_drawing;
pub use canvas::model::Hover;
pub use compat::ApproxTextMeasurer;
pub use compat::TextMeasurer;
pub use error::MermaidError;
pub use error::SkippedStatement;
#[cfg(feature = "ui")]
pub use fence::{FenceDrawing, FenceId, forget_fence, try_render_streaming_fence};
pub use rune_core::Color;
pub use rune_core::Family;
pub use rune_core::OpticalSize;
pub use rune_core::TextStyle;
pub use rune_shape::PathBudget;
pub use style::{DiagramStyle, FlowchartGeometry};
#[cfg(feature = "ui")]
pub use web_state::set_web_mermaid_url;
#[cfg(feature = "ui")]
pub use web_state::set_web_waker;
#[cfg(feature = "ui")]
pub use web_state::web_ready_generation;

impl DiagramStyle {
    /// Neutral light or dark colours derived from Rune's core tokens.
    pub fn neutral(dark: bool) -> Self {
        let t = tok::theme(dark);
        Self {
            text: t.text,
            muted: t.text_secondary,
            surface: t.bg,
            surface_border: t.separator,
            node_fill: t.card,
            node_border: t.text.alpha(if dark { 0.16 } else { 0.18 }),
            line: t.text.alpha(0.5),
            cluster_fill: t.text.alpha(if dark { 0.035 } else { 0.03 }),
            note_fill: oklcha(if dark { 0.3 } else { 0.95 }, 0.04, 80.0, 1.0),
            note_border: oklch(if dark { 0.4 } else { 0.85 }, 0.08, 80.0),
            font: TextStyle::new(13.0, 400.0).lh(18.0),
            max_width: 680.0,
            min_scale: 0.75,
            max_items: MAX_ITEMS,
            analytic_fills: false,
            path_budget: PathBudget::DEFAULT,
            flowchart: FlowchartGeometry::default(),
        }
    }
}

/// `src` drawn as a diagram card in `style`, or `None` when it is outside the supported subset.
#[cfg(feature = "ui")]
pub fn render(src: &str, style: &DiagramStyle) -> Option<El> {
    try_render(src, style).ok()
}

/// Like [`render`], returning a [`MermaidError`] explaining why `src` produced no diagram.
#[cfg(feature = "ui")]
pub fn try_render(src: &str, style: &DiagramStyle) -> Result<El, MermaidError> {
    try_render_with_hover(src, style, Hover::Edges, style.text.alpha(0.9))
}

/// [`render`], with `hover` lighting up in `color` while the pointer is over a flowchart, state
/// or class diagram node; an edge, or its label, lights itself and its label whatever `hover` is
/// short of [`Hover::Off`].
#[cfg(feature = "ui")]
pub fn render_with_hover(
    src: &str,
    style: &DiagramStyle,
    hover: Hover,
    color: Color,
) -> Option<El> {
    try_render_with_hover(src, style, hover, color).ok()
}

/// Like [`render_with_hover`], returning a [`MermaidError`] explaining why `src` produced no
/// diagram.
#[cfg(feature = "ui")]
pub fn try_render_with_hover(
    src: &str,
    style: &DiagramStyle,
    hover: Hover,
    color: Color,
) -> Result<El, MermaidError> {
    render_inner(src, style, hover, color, Mode::Still)
}

/// [`render_with_hover`] for a source still arriving (pass only its complete lines): each node,
/// edge and frame new since the last build comes in on its own, and the rest glide into place.
/// The diagram only grows: what's drawn keeps its order and place, as far as what's new leaves
/// room, and no gap closes.
#[cfg(feature = "ui")]
pub fn render_streaming(src: &str, style: &DiagramStyle, hover: Hover, color: Color) -> Option<El> {
    render_inner(src, style, hover, color, Mode::Growing).ok()
}

/// [`render_streaming`] for the whole source once it has all arrived: laid out as
/// [`render_with_hover`] lays it out, so the diagram settles there in one glide, while what's
/// new since the last build still comes in on its own.
#[cfg(feature = "ui")]
pub fn render_streamed(src: &str, style: &DiagramStyle, hover: Hover, color: Color) -> Option<El> {
    render_inner(src, style, hover, color, Mode::Settled).ok()
}

/// A diagram's title and drawing without its card, for a viewer that frames and scales it
/// itself (a lightbox whose frame stays the card's size while the drawing grows).
#[cfg(feature = "ui")]
#[non_exhaustive]
pub struct Drawing {
    pub el: El,
    /// The points `el` takes.
    pub size: [f32; 2],
    /// The fill and border of the card it would draw in, for the viewer's frame.
    pub surface: Color,
    pub surface_border: Color,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    scene: std::rc::Rc<Scene>,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    src: std::rc::Rc<str>,
    style: DiagramStyle,
}

#[cfg(feature = "ui")]
impl Drawing {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn new(
        el: El,
        size: [f32; 2],
        scene: std::rc::Rc<Scene>,
        style: DiagramStyle,
    ) -> Self {
        Self {
            el,
            size,
            surface: style.surface,
            surface_border: style.surface_border,
            scene,
            style,
        }
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn new(el: El, size: [f32; 2], style: DiagramStyle, src: std::rc::Rc<str>) -> Self {
        Self {
            el,
            size,
            surface: style.surface,
            surface_border: style.surface_border,
            src,
            style,
        }
    }

    /// Serializes this already-laid-out diagram (including its fitted scale, title, paths, and
    /// measured `<text>` labels) as a static, self-contained framed-card SVG document.
    pub fn to_svg(&self) -> String {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            canvas::svg::render(&self.scene, &self.style, true)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            wasm_host::render_svg(&self.src, &self.style, true).unwrap_or_default()
        }
    }

    /// Like [`Self::to_svg`], without the surrounding surface card frame or card padding.
    pub fn to_svg_bare(&self) -> String {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            canvas::svg::render(&self.scene, &self.style, false)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            wasm_host::render_svg(&self.src, &self.style, false).unwrap_or_default()
        }
    }
}

/// [`render_with_hover`]'s title and drawing alone, laid out and fitted for `style.max_width`
/// as its card would be.
#[cfg(feature = "ui")]
pub fn render_drawing(
    src: &str,
    style: &DiagramStyle,
    hover: Hover,
    color: Color,
) -> Option<Drawing> {
    try_render_drawing(src, style, hover, color).ok()
}

/// Like [`render_drawing`], returning a [`MermaidError`] explaining why `src` produced no diagram.
#[cfg(feature = "ui")]
pub fn try_render_drawing(
    src: &str,
    style: &DiagramStyle,
    hover: Hover,
    color: Color,
) -> Result<Drawing, MermaidError> {
    let hover = (hover != Hover::Off).then_some((hover, color));
    let scene = scenes::built(src, style, hover, None).0?;
    let (el, size) = scene.drawing(style, None);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        Ok(Drawing::new(el, size, scene, *style))
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        Ok(Drawing::new(el, size, *style, std::rc::Rc::from(src)))
    }
}

/// Renders `src` in `style` as a static, self-contained framed-card SVG document (surface fill,
/// border, padding, title, fitted scale/viewBox, paths, and measured `<text>` labels, with no
/// scripts, images, external fonts, or `url()` references), or `None` when `src` is outside the
/// supported subset.
pub fn render_svg(src: &str, style: &DiagramStyle) -> Option<String> {
    try_render_svg(src, style).ok()
}

/// Like [`render_svg`], returning a [`MermaidError`] explaining why `src` produced no diagram.
pub fn try_render_svg(src: &str, style: &DiagramStyle) -> Result<String, MermaidError> {
    #[cfg(all(feature = "ui", not(all(target_arch = "wasm32", target_os = "unknown"))))]
    {
        let scene = scenes::built_for_svg(src, style).0?;
        Ok(canvas::svg::render(&scene, style, true))
    }
    #[cfg(not(feature = "ui"))]
    {
        render_svg_uncached(src, style, true)
    }
    #[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
    {
        render_svg_web(src, style, true)
    }
}

/// Like [`render_svg`], emitting only the title and fitted diagram without the card frame or
/// card padding.
pub fn render_svg_bare(src: &str, style: &DiagramStyle) -> Option<String> {
    try_render_svg_bare(src, style).ok()
}

/// Like [`render_svg_bare`], returning a [`MermaidError`] explaining why `src` produced no
/// diagram.
pub fn try_render_svg_bare(src: &str, style: &DiagramStyle) -> Result<String, MermaidError> {
    #[cfg(all(feature = "ui", not(all(target_arch = "wasm32", target_os = "unknown"))))]
    {
        let scene = scenes::built_for_svg(src, style).0?;
        Ok(canvas::svg::render(&scene, style, false))
    }
    #[cfg(not(feature = "ui"))]
    {
        render_svg_uncached(src, style, false)
    }
    #[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
    {
        render_svg_web(src, style, false)
    }
}

/// Like [`try_render_svg`], measuring and wrapping text with a caller-supplied [`TextMeasurer`]
/// instead of the default shaper or [`ApproxTextMeasurer`].
///
/// Bypasses the `ui` runtime scene cache so custom metrics never collide with cached UI layouts.
/// Share a stateful measurer across calls with [`std::rc::Rc`] or [`std::sync::Arc`].
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub fn try_render_svg_with<M: TextMeasurer + 'static>(
    src: &str,
    style: &DiagramStyle,
    measurer: M,
) -> Result<String, MermaidError> {
    render_svg_with_inner(src, style, true, std::rc::Rc::new(measurer))
}

/// Like [`try_render_svg_bare`], measuring and wrapping text with a caller-supplied
/// [`TextMeasurer`] instead of the default shaper or [`ApproxTextMeasurer`].
///
/// Bypasses the `ui` runtime scene cache so custom metrics never collide with cached UI layouts.
/// Share a stateful measurer across calls with [`std::rc::Rc`] or [`std::sync::Arc`].
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub fn try_render_svg_bare_with<M: TextMeasurer + 'static>(
    src: &str,
    style: &DiagramStyle,
    measurer: M,
) -> Result<String, MermaidError> {
    render_svg_with_inner(src, style, false, std::rc::Rc::new(measurer))
}

#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
fn render_svg_with_inner(
    src: &str,
    style: &DiagramStyle,
    framed: bool,
    measurer: std::rc::Rc<dyn TextMeasurer>,
) -> Result<String, MermaidError> {
    compat::text::with_measurer(measurer, || render_svg_uncached(src, style, framed))
}

#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
fn render_svg_uncached(
    src: &str,
    style: &DiagramStyle,
    framed: bool,
) -> Result<String, MermaidError> {
    let scene = canvas::with_svg_only(|| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| try_scene(src, style, None)))
            .unwrap_or(Err(MermaidError::InternalError))
    })?;
    Ok(canvas::svg::render(&scene, style, framed))
}

#[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
fn render_svg_web(src: &str, style: &DiagramStyle, framed: bool) -> Result<String, MermaidError> {
    match header::classify_header(src) {
        header::HeaderKind::Empty => Err(MermaidError::Empty),
        header::HeaderKind::Unsupported(header) => Err(MermaidError::UnsupportedDiagram {
            header: header.to_owned(),
        }),
        header::HeaderKind::Supported(_) => wasm_host::render_svg(src, style, framed),
    }
}

#[cfg(feature = "ui")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Laid out afresh and drawn the frame it mounts.
    Still,
    /// Laid out afresh; what's new comes in on its own.
    Settled,
    /// Held to the build one line shorter; what's new comes in on its own.
    Growing,
}

#[cfg(feature = "ui")]
fn render_inner(
    src: &str,
    style: &DiagramStyle,
    hover: Hover,
    color: Color,
    mode: Mode,
) -> Result<El, MermaidError> {
    let hover = (hover != Hover::Off).then_some((hover, color));
    let scene = if mode == Mode::Growing {
        scenes::growing(src, style, hover)
    } else {
        scenes::built(src, style, hover, None).0
    };
    scene.map(|s| s.el(style, mode != Mode::Still))
}

/// Whether `src`, the complete lines of a diagram still arriving, may draw once more arrive: it
/// has no header yet (only blank lines, comments or front matter), or its header names a type
/// this crate draws. On browser `wasm32`, returns `false` once `mermaid.wasm` fails to load so
/// open streaming fences fall back to showing source instead of holding a blank placeholder.
pub fn may_draw(src: &str) -> bool {
    #[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
    if wasm_host::is_failed() {
        return false;
    }
    header::may_draw(src)
}

/// Whether `src` parses as a supported diagram under the default item limit (400).
pub fn supported(src: &str) -> bool {
    #[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
    {
        parse(src).is_some()
    }
    #[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
    {
        matches!(
            header::classify_header(src),
            header::HeaderKind::Supported(_)
        ) && wasm_host::is_supported(src, MAX_ITEMS)
    }
}

/// Whether `src` parses as a supported diagram under `style`'s settings (such as
/// [`DiagramStyle::max_items`]).
///
/// ```no_run
/// # use rune_mermaid::{DiagramStyle, supported_with};
/// let style = DiagramStyle::neutral(false).max_items(1_000);
/// let _ok = supported_with("flowchart TD\n  A --> B", &style);
/// ```
pub fn supported_with(src: &str, style: &DiagramStyle) -> bool {
    #[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
    {
        parse_with(src, style.max_items).is_some()
    }
    #[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
    {
        matches!(
            header::classify_header(src),
            header::HeaderKind::Supported(_)
        ) && wasm_host::is_supported(src, style.max_items)
    }
}

/// The statements a diagram that draws leaves out, in source order, under the default item limit
/// (400). Empty when every statement reads, or when nothing draws (see [`try_render_svg`]).
///
/// Comments, directives, front matter, and statements that are read and ignored on purpose (such
/// as `click` or `accTitle`) are not listed. On browser `wasm32-unknown-unknown`, returns an empty
/// list because parsing runs inside the lazily-fetched `mermaid.wasm` module.
pub fn skipped(src: &str) -> Vec<String> {
    skipped_statements(src).into_iter().map(|s| s.statement).collect()
}

/// Like [`skipped`], also returning each skipped statement's 1-based line number in `src`.
pub fn skipped_statements(src: &str) -> Vec<SkippedStatement> {
    skipped_statements_inner(src, MAX_ITEMS)
}

/// Like [`skipped_statements`], using `style`'s settings (such as [`DiagramStyle::max_items`]).
pub fn skipped_statements_with(src: &str, style: &DiagramStyle) -> Vec<SkippedStatement> {
    skipped_statements_inner(src, style.max_items)
}

fn skipped_statements_inner(src: &str, max_items: usize) -> Vec<SkippedStatement> {
    #[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
    {
        let (res, items) = error::collect_skipped(|| try_parse_with(src, max_items));
        if res.is_ok() { items } else { Vec::new() }
    }
    #[cfg(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = (src, max_items);
        Vec::new()
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) fn scene(
    src: &str,
    paint: &DiagramStyle,
    hover: Option<(Hover, Color)>,
) -> Option<Scene> {
    try_scene(src, paint, hover).ok()
}

#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn try_scene(
    src: &str,
    paint: &DiagramStyle,
    hover: Option<(Hover, Color)>,
) -> Result<Scene, MermaidError> {
    let parsed = try_parse_with(src, paint.max_items)?;
    let layered = matches!(
        parsed.diagram,
        Diagram::Flowchart(_)
            | Diagram::State(_)
            | Diagram::Class(_)
            | Diagram::Er(_)
            | Diagram::Requirement(_)
            | Diagram::C4(_)
    );
    let drawn = match &parsed.diagram {
        Diagram::Flowchart(f) => graph::flowchart::draw(f, paint, hover),
        Diagram::Sequence(s) => sequence::draw(s, paint),
        Diagram::State(s) => graph::state::draw(s, paint, hover),
        Diagram::Class(c) => graph::class::draw(c, paint, hover),
        Diagram::Er(e) => graph::er::draw(e, paint, hover),
        Diagram::Gantt(g) => chart::gantt::draw(g, paint),
        Diagram::Pie(p) => chart::pie::draw(p, paint),
        Diagram::Mindmap(m) => chart::mindmap::draw(m, paint),
        Diagram::Timeline(t) => chart::timeline::draw(t, paint),
        Diagram::Journey(j) => chart::journey::draw(j, paint),
        Diagram::Git(g) => chart::git::draw(g, paint),
        Diagram::Quadrant(q) => chart::quadrant::draw(q, paint),
        Diagram::XyChart(x) => chart::xychart::draw(x, paint),
        Diagram::Sankey(s) => chart::sankey::draw(s, paint),
        Diagram::Block(b) => graph::block::draw(b, paint),
        Diagram::Requirement(r) => graph::requirement::draw(r, paint, hover),
        Diagram::C4(c) => graph::c4::draw(c, paint, hover),
    };
    let Some(s) = drawn else {
        return Err(if layered {
            MermaidError::LayoutLimitExceeded {
                diagram: parsed.kind,
            }
        } else {
            MermaidError::NoItems {
                diagram: parsed.kind,
                line: None,
                statement: None,
            }
        });
    };
    Ok(s.with_title(parsed.title))
}
