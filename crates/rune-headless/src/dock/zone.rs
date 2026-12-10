//! Drop targets, drop-zone configuration, docking outcomes, and drop-zone hit-testing for [`DockLayout`].

use super::{
    DEFAULT_EDGE_FRACTION, DEFAULT_LEAF_SPLIT_RATIO, DEFAULT_MAX_RATIO, DEFAULT_MIN_RATIO, DEFAULT_OUTER_EDGE_FRACTION,
    DockEdge, DockLayout, clamp_dock_ratio,
};

/// Resolved drop target inside a docking workspace.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DockDropTarget<Id> {
    /// An empty workspace: dropping sets the incoming pane as the single root leaf.
    Empty,
    /// A specific leaf pane's directional edge (split) or center (swap/replace).
    Leaf { pane: Id, edge: DockEdge },
    /// The workspace's outer perimeter band (full-width or full-height root split).
    Outer(DockEdge),
}

impl<Id> DockDropTarget<Id> {
    /// Returns the preview [`DockEdge`] (`Center` for [`DockDropTarget::Empty`]).
    #[inline]
    pub const fn edge(&self) -> DockEdge {
        match self {
            Self::Empty => DockEdge::Center,
            Self::Leaf { edge, .. } | Self::Outer(edge) => *edge,
        }
    }
    /// Returns the targeted leaf `Id` when this is [`DockDropTarget::Leaf`].
    #[inline]
    pub const fn leaf(&self) -> Option<&Id> {
        match self { Self::Leaf { pane, .. } => Some(pane), Self::Empty | Self::Outer(_) => None }
    }
    /// Returns `true` when targeting the workspace's outer edge band.
    #[inline]
    pub const fn is_outer(&self) -> bool { matches!(self, Self::Outer(_)) }
    /// Returns `true` when targeting an empty workspace.
    #[inline]
    pub const fn is_empty_target(&self) -> bool { matches!(self, Self::Empty) }
}

/// Configuration for per-leaf and workspace outer-edge drop-zone hit-testing and split ratios.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DockZoneConfig {
    /// Normalized fraction (`0.0..=0.5`) along each edge of a leaf treated as a split zone.
    pub edge_fraction: f32,
    /// Optional workspace outer-edge band width in logical points (`0.0` disables outer drops).
    pub outer_edge_band: f32,
    /// Fraction given to the incoming pane for outer-edge previews and splits (`0.25` default).
    pub outer_edge_fraction: f32,
    /// Fraction given to the incoming pane for per-leaf edge previews and splits (`0.5` default).
    pub leaf_split_ratio: f32,
    /// Whether the center zone of a leaf is active (`true` default). When `false`, the entire leaf
    /// divides into four directional edge quadrants (`Left`, `Right`, `Top`, `Bottom`).
    pub allow_center: bool,
}

impl Default for DockZoneConfig {
    fn default() -> Self {
        Self {
            edge_fraction: DEFAULT_EDGE_FRACTION,
            outer_edge_band: 0.0,
            outer_edge_fraction: DEFAULT_OUTER_EDGE_FRACTION,
            leaf_split_ratio: DEFAULT_LEAF_SPLIT_RATIO,
            allow_center: true,
        }
    }
}

impl DockZoneConfig {
    /// Creates a default [`DockZoneConfig`].
    #[inline]
    pub fn new() -> Self { Self::default() }
    /// Sets the normalized leaf edge-zone fraction, clamped to `0.0..=0.5`.
    #[inline]
    pub fn edge_fraction(mut self, fraction: f32) -> Self {
        self.edge_fraction = sanitize_edge_fraction(fraction);
        self
    }
    /// Enables or disables workspace outer-edge drops using a band of `points` along each side.
    #[inline]
    pub fn outer_edge_band(mut self, points: f32) -> Self {
        self.outer_edge_band = if points.is_finite() { points.max(0.0) } else { 0.0 };
        self
    }
    /// Sets the fraction given to panes docked onto a workspace outer edge.
    #[inline]
    pub fn outer_edge_fraction(mut self, fraction: f32) -> Self {
        self.outer_edge_fraction = clamp_dock_ratio(fraction, DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO);
        self
    }
    /// Sets the fraction given to panes docked onto a leaf edge.
    #[inline]
    pub fn leaf_split_ratio(mut self, ratio: f32) -> Self {
        self.leaf_split_ratio = clamp_dock_ratio(ratio, DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO);
        self
    }
    /// Enables or disables the [`DockEdge::Center`] zone on leaves.
    #[inline]
    pub const fn allow_center(mut self, allow: bool) -> Self { self.allow_center = allow; self }
    /// Effective leaf edge fraction passed to [`hit_test_leaf`] (`0.5` when `!allow_center`).
    #[inline]
    pub fn effective_edge_fraction(&self) -> f32 {
        if self.allow_center { sanitize_edge_fraction(self.edge_fraction) } else { 0.5 }
    }
    /// Default incoming-pane split ratio associated with `target`.
    #[inline]
    pub fn split_ratio_for<Id>(&self, target: &DockDropTarget<Id>) -> f32 {
        let raw = match target {
            DockDropTarget::Outer(_) => self.outer_edge_fraction,
            DockDropTarget::Leaf { .. } | DockDropTarget::Empty => self.leaf_split_ratio,
        };
        clamp_dock_ratio(raw, DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO)
    }
}

/// Result of a docking mutation on [`DockLayout`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockOutcome<Id> {
    /// An external pane was added as the root or as a new split leaf.
    Inserted,
    /// An existing pane in this layout moved to a new split location (its previous split collapsed).
    Moved,
    /// Two existing panes in this layout swapped positions (`Center` drop).
    Swapped,
    /// An external pane replaced an existing leaf in place (`Center` drop), returning the displaced
    /// `Id` so callers managing tab groups can inspect or merge it.
    Replaced { previous: Id },
    /// The operation was a valid no-op (e.g. dropping a pane onto itself).
    NoOp,
    /// The target leaf was not present in the layout; returns the unplaced `pane`.
    TargetNotFound(Id),
}

impl<Id> DockOutcome<Id> {
    /// Returns `true` if the layout was modified.
    #[inline]
    pub const fn changed(&self) -> bool {
        matches!(self, Self::Inserted | Self::Moved | Self::Swapped | Self::Replaced { .. })
    }
    /// Returns `true` if the operation was [`DockOutcome::NoOp`].
    #[inline]
    pub const fn is_noop(&self) -> bool { matches!(self, Self::NoOp) }
}

fn sanitize_edge_fraction(fraction: f32) -> f32 {
    if fraction.is_finite() { fraction.clamp(0.0, 0.5) } else { DEFAULT_EDGE_FRACTION }
}

fn nearest_edge(left: f32, right: f32, top: f32, bottom: f32) -> (DockEdge, f32) {
    let mut best = (DockEdge::Left, left);
    if right < best.1 { best = (DockEdge::Right, right); }
    if top < best.1 { best = (DockEdge::Top, top); }
    if bottom < best.1 { best = (DockEdge::Bottom, bottom); }
    best
}

/// Resolves which [`DockEdge`] a local point `(x, y)` hits inside a leaf of size `(w, h)`.
///
/// Corners split diagonally toward the nearest normalized edge (`Left > Right > Top > Bottom`
/// tie-break). Pass `edge_fraction = 0.5` for four directional quadrants with no center.
pub fn hit_test_leaf(x: f32, y: f32, w: f32, h: f32, edge_fraction: f32) -> Option<DockEdge> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 { return None; }
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x > w || y > h { return None; }
    let frac = sanitize_edge_fraction(edge_fraction);
    if frac <= 0.0 { return Some(DockEdge::Center); }
    let (nx, ny) = (x / w, y / h);
    let (edge, dist) = nearest_edge(nx, 1.0 - nx, ny, 1.0 - ny);
    let in_edge = if frac >= 0.5 { dist <= frac } else { dist < frac };
    Some(if in_edge { edge } else { DockEdge::Center })
}

/// Resolves whether a local point `(x, y)` inside `(w, h)` falls inside the workspace outer edge
/// band of `band` logical points (clamped to `min(w, h) * 0.5` on small workspaces).
pub fn hit_test_outer_edge(x: f32, y: f32, w: f32, h: f32, band: f32) -> Option<DockEdge> {
    if !band.is_finite() || band <= 0.0 { return None; }
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 { return None; }
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x > w || y > h { return None; }
    let eff = band.min(w.min(h) * 0.5);
    let (edge, dist) = nearest_edge(x, w - x, y, h - y);
    (dist < eff).then_some(edge)
}

/// Resolves a [`DockDropTarget`] for `point = [px, py]` inside `root_rect = [rx, ry, rw, rh]`,
/// checking empty root, opt-in outer edge band, and visible leaf rects (respecting `maximized`).
pub fn resolve_drop_target<Id: Clone + PartialEq>(
    layout: &DockLayout<Id>,
    root_rect: [f32; 4],
    point: [f32; 2],
    config: DockZoneConfig,
) -> Option<DockDropTarget<Id>> {
    let [rx, ry, rw, rh] = root_rect;
    let [px, py] = point;
    if ![rx, ry, rw, rh, px, py].iter().all(|v| v.is_finite()) || rw <= 0.0 || rh <= 0.0 {
        return None;
    }
    let (lx, ly) = (px - rx, py - ry);
    if lx < 0.0 || ly < 0.0 || lx > rw || ly > rh { return None; }
    if layout.is_empty() { return Some(DockDropTarget::Empty); }
    if let Some(edge) = hit_test_outer_edge(lx, ly, rw, rh, config.outer_edge_band) {
        return Some(DockDropTarget::Outer(edge));
    }
    let frac = config.effective_edge_fraction();
    for (id, [bx, by, bw, bh]) in layout.leaf_rects(root_rect) {
        if let Some(edge) = hit_test_leaf(px - bx, py - by, bw, bh, frac) {
            return Some(DockDropTarget::Leaf { pane: id.clone(), edge });
        }
    }
    None
}

/// Computes the drop-preview rectangle `[x, y, w, h]` inside `bounds` for `edge` and `fraction`.
pub fn preview_rect(bounds: [f32; 4], edge: DockEdge, fraction: f32) -> [f32; 4] {
    let [x, y, rw, rh] = bounds;
    let w = if rw.is_finite() { rw.max(0.0) } else { 0.0 };
    let h = if rh.is_finite() { rh.max(0.0) } else { 0.0 };
    let f = clamp_dock_ratio(fraction, 0.0, 1.0);
    match edge {
        DockEdge::Left => [x, y, w * f, h],
        DockEdge::Right => [x + w * (1.0 - f), y, w * f, h],
        DockEdge::Top => [x, y, w, h * f],
        DockEdge::Bottom => [x, y + h * (1.0 - f), w, h * f],
        DockEdge::Center => [x, y, w, h],
    }
}
