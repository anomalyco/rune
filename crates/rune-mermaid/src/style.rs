//! Diagram colours, typography, sizing, item cap, and analytic-fill configuration shared between
//! the host crate (`rune-mermaid`) and the browser `mermaid.wasm` guest.

use std::hash::{Hash, Hasher};

use crate::compat::{Color, TextStyle};

/// Default item cap: diagrams bigger than this are left as source unless a caller opts in via
/// [`DiagramStyle::max_items`].
pub(crate) const MAX_ITEMS: usize = 400;

/// Hard upper bound for [`DiagramStyle::max_items`] so synchronous UI-thread layout stays bounded
/// (chosen from `--profile perf` measurements of chains, dense DAGs, long chords and nested
/// subgraphs alongside [`MAX_DEPTH`] and `MAX_DUMMIES`).
pub(crate) const MAX_ITEMS_CEILING: usize = 1_500;

/// How deep subgraphs, composite states, frames and other blocks may nest.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
pub(crate) const MAX_DEPTH: usize = 8;

/// Default flowchart plain-rectangle minimum size `[width, height]` in points.
pub(crate) const FLOWCHART_RECT_MIN_SIZE: [f32; 2] = [60.0, 36.0];
/// Default flowchart plain-rectangle per-side padding `[horizontal, vertical]` in points
/// (`28.0` pt total width, `16.0` pt total height).
pub(crate) const FLOWCHART_RECT_PADDING: [f32; 2] = [14.0, 8.0];
/// Default flowchart plain-rectangle corner radius in points.
pub(crate) const FLOWCHART_RECT_RADIUS: f32 = 3.0;
/// Default flowchart spacing between neighbouring nodes in the same rank, in points.
pub(crate) const FLOWCHART_NODE_SPACING: f32 = 36.0;
/// Default flowchart spacing between adjacent ranks, in points.
pub(crate) const FLOWCHART_RANK_SPACING: f32 = 44.0;

const MAX_FLOWCHART_RECT_MIN_SIZE: f32 = 4_096.0;
const MAX_FLOWCHART_RECT_PADDING: f32 = 1_024.0;
const MAX_FLOWCHART_RECT_RADIUS: f32 = 2_048.0;
const MAX_FLOWCHART_SPACING: f32 = 2_048.0;

#[inline]
fn sanitize_flowchart_metric(value: f32, max: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.min(max)
    } else {
        0.0
    }
}

/// Optional layout and plain-rectangle geometry overrides for Mermaid flowcharts
/// (`graph` / `flowchart`).
///
/// Values are applied in points before layout and fitting so rectangle sizes, corner radius, and
/// node/rank spacing match an app's design system without scaling text. Non-finite (`NaN`,
/// `±∞`) and negative values sanitize to `0.0`, and positive values clamp to finite ceilings.
/// Other node shapes and diagram types are unaffected.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlowchartGeometry {
    pub(crate) rect_min_size: [f32; 2],
    pub(crate) rect_padding: [f32; 2],
    pub(crate) rect_radius: f32,
    pub(crate) node_spacing: f32,
    pub(crate) rank_spacing: f32,
}

impl Default for FlowchartGeometry {
    fn default() -> Self {
        Self {
            rect_min_size: FLOWCHART_RECT_MIN_SIZE,
            rect_padding: FLOWCHART_RECT_PADDING,
            rect_radius: FLOWCHART_RECT_RADIUS,
            node_spacing: FLOWCHART_NODE_SPACING,
            rank_spacing: FLOWCHART_RANK_SPACING,
        }
    }
}

impl Eq for FlowchartGeometry {}

impl Hash for FlowchartGeometry {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.rect_min_size[0].to_bits().hash(state);
        self.rect_min_size[1].to_bits().hash(state);
        self.rect_padding[0].to_bits().hash(state);
        self.rect_padding[1].to_bits().hash(state);
        self.rect_radius.to_bits().hash(state);
        self.node_spacing.to_bits().hash(state);
        self.rank_spacing.to_bits().hash(state);
    }
}

impl FlowchartGeometry {
    /// Minimum `[width, height]` in points for plain flowchart rectangles (`[60.0, 36.0]` by
    /// default). Boxes still grow to fit longer labels plus [`Self::rect_padding`].
    pub fn rect_min_size(mut self, size: [f32; 2]) -> Self {
        self.rect_min_size = [
            sanitize_flowchart_metric(size[0], MAX_FLOWCHART_RECT_MIN_SIZE),
            sanitize_flowchart_metric(size[1], MAX_FLOWCHART_RECT_MIN_SIZE),
        ];
        self
    }

    /// Per-side `[horizontal, vertical]` padding in points around a plain flowchart rectangle's
    /// label (`[14.0, 8.0]` by default, adding `28.0` pt total width and `16.0` pt total height).
    pub fn rect_padding(mut self, padding: [f32; 2]) -> Self {
        self.rect_padding = [
            sanitize_flowchart_metric(padding[0], MAX_FLOWCHART_RECT_PADDING),
            sanitize_flowchart_metric(padding[1], MAX_FLOWCHART_RECT_PADDING),
        ];
        self
    }

    /// Corner radius in points for plain flowchart rectangles (`3.0` by default). Clamped per box
    /// at draw time to `0.0..=min(width, height) / 2.0`.
    pub fn rect_radius(mut self, radius: f32) -> Self {
        self.rect_radius = sanitize_flowchart_metric(radius, MAX_FLOWCHART_RECT_RADIUS);
        self
    }

    /// Minimum gap in points between neighbouring nodes in the same rank (`36.0` by default).
    pub fn node_spacing(mut self, spacing: f32) -> Self {
        self.node_spacing = sanitize_flowchart_metric(spacing, MAX_FLOWCHART_SPACING);
        self
    }

    /// Minimum gap in points between adjacent ranks (`44.0` by default).
    pub fn rank_spacing(mut self, spacing: f32) -> Self {
        self.rank_spacing = sanitize_flowchart_metric(spacing, MAX_FLOWCHART_SPACING);
        self
    }
}

/// Colours and type a diagram draws with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiagramStyle {
    pub text: Color,
    pub muted: Color,
    pub surface: Color,
    pub surface_border: Color,
    pub node_fill: Color,
    pub node_border: Color,
    pub line: Color,
    pub cluster_fill: Color,
    pub note_fill: Color,
    pub note_border: Color,
    pub font: TextStyle,
    pub max_width: f32,
    /// Set with [`Self::min_scale`].
    pub(crate) min_scale: f32,
    /// Set with [`Self::max_items`].
    pub(crate) max_items: usize,
    /// Set with [`Self::analytic_fills`].
    pub(crate) analytic_fills: bool,
    /// Set with [`Self::path_budget`].
    pub(crate) path_budget: crate::compat::shape::PathBudget,
    /// Set with [`Self::flowchart_geometry`].
    pub(crate) flowchart: FlowchartGeometry,
}

impl Hash for DiagramStyle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        [
            self.text,
            self.muted,
            self.surface,
            self.surface_border,
            self.node_fill,
            self.node_border,
            self.line,
            self.cluster_fill,
            self.note_fill,
            self.note_border,
        ]
        .hash(state);
        self.font.hash(state);
        let bits = if self.max_width == 0.0 {
            0
        } else if self.max_width.is_nan() {
            f32::NAN.to_bits()
        } else {
            self.max_width.to_bits()
        };
        bits.hash(state);
        self.min_scale.to_bits().hash(state);
        self.max_items.hash(state);
        self.analytic_fills.hash(state);
        self.path_budget.hash(state);
        self.flowchart.hash(state);
    }
}

impl DiagramStyle {
    /// The least a diagram wider than [`Self::max_width`] shrinks to (0.75 by default, so its
    /// text stays readable). Past it,
    /// the card shows the middle and fades out at its sides. `0.0` always fits the whole
    /// diagram in.
    pub fn min_scale(mut self, k: f32) -> Self {
        self.min_scale = if k.is_finite() { k.clamp(0.0, 1.0) } else { 0.75 };
        self
    }

    /// Maximum parsed items (such as nodes, edges and subgraphs) before rendering falls back to
    /// `None` (400 by default, clamped to `1..=1_500`). Diagram directives cannot raise this cap.
    ///
    /// ```no_run
    /// # use rune_mermaid::DiagramStyle;
    /// let style = DiagramStyle::neutral(false).max_items(1_000);
    /// # let _ = style;
    /// ```
    pub fn max_items(mut self, limit: usize) -> Self {
        self.max_items = limit.clamp(1, MAX_ITEMS_CEILING);
        self
    }

    /// Enables opt-in analytic curve fills for eligible closed monochrome node shapes (default:
    /// `false`, using sampled triangulated fills). Shapes exceeding [`Self::path_budget`] or using
    /// unsupported constructs fall back automatically to triangulation before draw.
    pub fn analytic_fills(mut self, enabled: bool) -> Self {
        self.analytic_fills = enabled;
        self
    }

    /// Sets the complexity, projected-area and outline-store budget used when
    /// [`Self::analytic_fills`] is enabled.
    pub fn path_budget(mut self, budget: crate::compat::shape::PathBudget) -> Self {
        self.path_budget = budget;
        self
    }

    /// Sets plain-rectangle sizing, corner radius, and node/rank spacing overrides for Mermaid
    /// flowcharts ([`FlowchartGeometry::default`] by default). Other node shapes and diagram
    /// types are unchanged.
    ///
    /// ```no_run
    /// # use rune_mermaid::{DiagramStyle, FlowchartGeometry};
    /// let geometry = FlowchartGeometry::default()
    ///     .rect_min_size([120.0, 28.0])
    ///     .rect_padding([12.0, 4.0])
    ///     .rect_radius(6.0)
    ///     .node_spacing(16.0)
    ///     .rank_spacing(24.0);
    /// let style = DiagramStyle::neutral(false).flowchart_geometry(geometry);
    /// # let _ = style;
    /// ```
    pub fn flowchart_geometry(mut self, geometry: FlowchartGeometry) -> Self {
        self.flowchart = geometry;
        self
    }
}
