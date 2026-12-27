//! Pure scene and canvas data types shared across native rendering, the thin browser `wasm32`
//! host, the `MD01` wire codec, and the `mermaid.wasm` guest.

use std::ops::Range;

use crate::compat::{Align, Color, LineCap, Shape, TextStyle};

use crate::DiagramStyle;

#[path = "cut.rs"]
pub(crate) mod cut;

/// The card's padding on each side.
pub(crate) const CARD_PAD: f32 = 16.0;

/// Points between a diagram's title and its drawing.
pub(crate) const TITLE_GAP: f32 = 12.0;

/// The widest a diagram's drawing can be for its card to fit `paint.max_width`.
pub(crate) fn room(paint: &DiagramStyle) -> f32 {
    paint.max_width - 2.0 * CARD_PAD - 2.0
}

/// Clamps `font`'s numeric metrics to finite ranges with a strictly positive size so derived
/// fonts and text layout cannot produce non-positive sizes, `NaN`, or `f32` overflow.
pub(crate) fn sanitize_font(font: TextStyle) -> TextStyle {
    let size = if font.size.is_finite() && font.size > 0.0 {
        font.size.clamp(0.5, 1024.0)
    } else {
        13.0
    };
    let weight = if font.weight.is_finite() {
        font.weight.clamp(0.0, 1000.0)
    } else {
        400.0
    };
    let line_height = if font.line_height.is_finite() && font.line_height > 0.0 {
        font.line_height.min(4096.0)
    } else {
        0.0
    };
    let tracking = if font.tracking.is_finite() {
        font.tracking.clamp(-1024.0, 1024.0)
    } else {
        0.0
    };
    TextStyle {
        size,
        weight,
        line_height,
        tracking,
        ..font
    }
}

pub(crate) fn title_font(paint: &DiagramStyle) -> TextStyle {
    let base = sanitize_font(paint.font);
    sanitize_font(TextStyle {
        size: base.size + 1.0,
        line_height: if base.line_height > 0.0 {
            base.line_height + 2.0
        } else {
            0.0
        },
        weight: 600.0,
        ..base
    })
}

/// Monospace runs a point smaller than the text around them, so they match its x-height.
pub(crate) fn mono_size(font: TextStyle) -> f32 {
    let s = sanitize_font(font).size;
    (s - 1.0).max(s * 0.88).max(0.5)
}

/// The byte ranges of a label's shown text that are code. `whole`: all of it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Code {
    pub ranges: Vec<Range<usize>>,
    pub whole: bool,
}

impl Code {
    pub(crate) fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// The spans that set the code in `font`'s size, monospaced; code inside prose sits on a
    /// `pill` when one is given, as inline code does in Markdown.
    pub(crate) fn spans(&self, font: TextStyle, pill: Option<Color>) -> Vec<crate::compat::Span> {
        let size = mono_size(font);
        self.ranges
            .iter()
            .map(|r| {
                let mut s = crate::compat::Span::new(r.start, r.end).mono().size(size);
                if let Some(bg) = pill.filter(|_| !self.whole) {
                    s.bg = Some(bg);
                    s.bg_pad = 2.5;
                }
                s
            })
            .collect()
    }
}

#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Op {
    Fill(Vec<[f32; 2]>, Color),
    Stroke {
        points: Vec<[f32; 2]>,
        closed: bool,
        width: f32,
        cap: LineCap,
        color: Color,
        /// Optional `[on, off]` dash pattern in logical points, kept unexpanded for SVG export and
        /// expanded lazily (under a shared per-scene budget) when building `Shape` geometry.
        dash: Option<[f32; 2]>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Label {
    pub text: String,
    pub code: Code,
    pub at: [f32; 2],
    pub size: [f32; 2],
    pub font: TextStyle,
    pub color: Color,
    pub wrap: bool,
    pub align: Align,
}

/// What hovering a flowchart or state diagram node lights up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Hover {
    /// Nothing.
    Off,
    /// The edges in and out of it, with their labels.
    #[default]
    Edges,
    /// Its edges, its outline and the outlines of the nodes they reach.
    Neighbours,
}

/// One hover group: what it is, keyed by the piece it lights (`hover:n:A`, `hover:e:A>B.0`, and
/// `hover:e:A>B.t` over its label) so it stays that node or edge however the layout moves, where
/// (`[x, y, w, h]`, finished), what it draws lit, and which labels it shows in the hover colour.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Spot {
    pub key: String,
    pub rect: [f32; 4],
    pub lit: Shape,
    pub labels: Vec<usize>,
}

/// What a run of drawing is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A node, a participant, a note: fades and grows in.
    Node,
    /// A connector or message: draws on from its source to its target.
    Edge,
    /// A subgraph, a frame, a band, lifelines: fades in.
    Frame,
}

/// The router's port tips and directions, and the op boundary between the
/// shaft, destination head and source head. Dashes and extra cuts are shaft
/// ops, never inferred from the kind of a painted primitive.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RouteInk {
    pub tips: [([f32; 2], [f32; 2]); 2],
    pub end_head: Range<usize>,
    /// Shaft endpoints before dashing, with the label's entry and exit in the middle.
    pub joins: [[f32; 2]; 4],
}

/// One keyed piece of a finished scene: its own shape, placed at `at` and `size` big, in the
/// diagram's finished points.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Piece {
    pub key: String,
    pub kind: Option<Kind>,
    pub at: [f32; 2],
    pub size: [f32; 2],
    pub shape: Shape,
    pub route: Option<Box<RouteInk>>,
    /// For a route split by its label: the far strokes and destination head, in draw
    /// order. The final op is the chip; all other ops belong to the source.
    pub far: Option<Range<usize>>,
    /// True when `shape` carries at least one opt-in `Op::FillDiagram` (scaled uniformly via
    /// `El::scale` instead of stretched through `view_box` so rounded layout pixels never skew
    /// the uniform scale test).
    pub analytic: bool,
}

/// Each label's key and kind, beside [`Scene::labels`].
pub(crate) type LabelKey = (String, Option<Kind>);

/// A laid-out diagram, drawn the same way every build.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Scene {
    /// A horizontal graph laid out vertically to fit the card.
    pub(crate) turned: bool,
    pub(crate) title: Option<String>,
    /// Pre-measured `[width, height]` of `title` in [`title_font`] when produced by the
    /// `mermaid.wasm` guest (used by `Scene::drawing` on browser `wasm32` so the thin host never
    /// pulls in `code::split`).
    pub(crate) title_size: Option<[f32; 2]>,
    /// The size it's drawn at: [`Self::full`] times [`Self::scale`].
    pub(crate) size: [f32; 2],
    /// The size its pieces, labels and hovers are laid out in, before it shrinks to fit.
    pub(crate) full: [f32; 2],
    /// How much it shrinks to fit the room it has.
    pub(crate) scale: f32,
    /// Each node, edge and frame's drawing, and the rest, in drawing order.
    pub(crate) pieces: Vec<Piece>,
    pub(crate) labels: Vec<Label>,
    pub(crate) label_keys: Vec<LabelKey>,
    /// The hover groups over edges, edge labels and nodes, and what each lights up.
    pub(crate) hovers: Vec<Spot>,
    /// The hover colour.
    pub(crate) lit: Color,
    /// What code inside a prose label sits on.
    pub(crate) pill: Color,
    /// What the pieces draw, in the diagram's own points.
    pub(crate) ops: Vec<Op>,
    /// Translation from `ops` coordinates into `0..full` coordinates.
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    pub(crate) ops_offset: [f32; 2],
}

impl Scene {
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    pub(crate) fn with_title(mut self, title: Option<String>) -> Self {
        if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
            self.title = Some(t);
        }
        self
    }
}
