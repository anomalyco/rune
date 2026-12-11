//! Diagram colours, typography, sizing, item cap, and analytic-fill configuration shared between
//! the host crate (`rune-mermaid`) and the browser `mermaid.wasm` guest.

use std::hash::{Hash, Hasher};

use rune::{Color, TextStyle};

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
    pub(crate) path_budget: rune::shape::PathBudget,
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
    }
}

impl DiagramStyle {
    /// The least a diagram wider than [`Self::max_width`] shrinks to (0.75 by default, so its
    /// text stays readable). Past it,
    /// the card shows the middle and fades out at its sides. `0.0` always fits the whole
    /// diagram in.
    pub fn min_scale(mut self, k: f32) -> Self {
        self.min_scale = k.clamp(0.0, 1.0);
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
    pub fn path_budget(mut self, budget: rune::shape::PathBudget) -> Self {
        self.path_budget = budget;
        self
    }
}
