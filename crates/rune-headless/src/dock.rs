//! Pure docking split-tree model and drop-zone hit-testing primitives.
//!
//! Designed for single-`Id` leaves (apps that want tabbed panes represent a tab group with a
//! single `Id`), supporting an empty root for cross-window pane moves, split/move/swap/replace/
//! remove/retain operations with automatic single-child split collapse, maximize/restore without
//! losing the underlying split tree, ratio clamping, deterministic per-leaf and opt-in workspace
//! outer-edge drop-zone hit-testing, and optional `serde` serialization (`feature = "serde"`).

#[cfg(test)]
#[path = "dock_tests.rs"]
mod tests;
mod zone;

pub use zone::{
    DockDropTarget, DockOutcome, DockZoneConfig, hit_test_leaf, hit_test_outer_edge, preview_rect, resolve_drop_target,
};

/// Default split ratio (`0.5`) used when creating even splits or resetting a divider.
pub const DEFAULT_SPLIT_RATIO: f32 = 0.5;
/// Default lower bound for clamped split ratios (`0.05`).
pub const DEFAULT_MIN_RATIO: f32 = 0.05;
/// Default upper bound for clamped split ratios (`0.95`).
pub const DEFAULT_MAX_RATIO: f32 = 0.95;
/// Default normalized leaf edge-zone thickness (`0.25`, outer quarter of each side).
pub const DEFAULT_EDGE_FRACTION: f32 = 0.25;
/// Default fraction given to the incoming pane when splitting an existing leaf (`0.5`).
pub const DEFAULT_LEAF_SPLIT_RATIO: f32 = 0.5;
/// Default fraction given to the incoming pane when docking onto a workspace outer edge (`0.25`).
pub const DEFAULT_OUTER_EDGE_FRACTION: f32 = 0.25;

/// Split axis of an internal [`DockNode::Split`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DockAxis {
    /// Two children placed side by side (`first` on the left, `second` on the right).
    #[default]
    Horizontal,
    /// Two children stacked top to bottom (`first` on top, `second` on the bottom).
    Vertical,
}

/// Drop zone within a leaf pane or along the workspace perimeter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DockEdge {
    /// Split horizontally, placing the incoming pane on the left (`first`).
    Left,
    /// Split horizontally, placing the incoming pane on the right (`second`).
    Right,
    /// Split vertically, placing the incoming pane on top (`first`).
    Top,
    /// Split vertically, placing the incoming pane on the bottom (`second`).
    Bottom,
    /// Swap with an existing sibling pane or replace with an external pane.
    Center,
}

impl DockEdge {
    /// Returns `true` for directional split edges (`Left`, `Right`, `Top`, `Bottom`).
    #[inline]
    pub const fn is_edge(self) -> bool { !matches!(self, Self::Center) }
    /// Returns `true` for [`DockEdge::Center`].
    #[inline]
    pub const fn is_center(self) -> bool { matches!(self, Self::Center) }
    /// Returns the split axis for a directional edge, or `None` for [`DockEdge::Center`].
    #[inline]
    pub const fn axis(self) -> Option<DockAxis> {
        match self {
            Self::Left | Self::Right => Some(DockAxis::Horizontal),
            Self::Top | Self::Bottom => Some(DockAxis::Vertical),
            Self::Center => None,
        }
    }
    /// Returns `true` when the incoming pane occupies the `first` slot (`Left` or `Top`).
    #[inline]
    pub const fn is_first(self) -> bool { matches!(self, Self::Left | Self::Top) }
}

/// Step from a [`DockNode::Split`] into either its `first` or `second` child.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DockBranch {
    /// First child (left in horizontal splits, top in vertical splits).
    First,
    /// Second child (right in horizontal splits, bottom in vertical splits).
    Second,
}

/// Deterministic root-to-node address inside a [`DockLayout`] binary split tree.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DockPath(Vec<DockBranch>);

impl DockPath {
    /// Path addressing the root node.
    #[inline]
    pub fn root() -> Self { Self(Vec::new()) }
    /// Builds a path from a sequence of [`DockBranch`] steps.
    #[inline]
    pub fn from_branches(branches: impl Into<Vec<DockBranch>>) -> Self { Self(branches.into()) }
    /// Appends one branch step to this path.
    #[inline]
    pub fn push(&mut self, branch: DockBranch) { self.0.push(branch); }
    /// Returns a cloned path extended by `branch`.
    pub fn with(&self, branch: DockBranch) -> Self {
        let mut next = self.0.clone();
        next.push(branch);
        Self(next)
    }
    /// The branch steps from the root to the addressed node.
    #[inline]
    pub fn branches(&self) -> &[DockBranch] { &self.0 }
    /// Number of splits traversed from the root (`0` for the root node).
    #[inline]
    pub fn depth(&self) -> usize { self.0.len() }
    /// Returns `true` when addressing the root node.
    #[inline]
    pub fn is_root(&self) -> bool { self.0.is_empty() }
    /// Stable element-key suffix (`"root"` for the root, otherwise `"0-1-0"`).
    pub fn key_suffix(&self) -> String {
        if self.0.is_empty() {
            return "root".to_owned();
        }
        let mut out = String::with_capacity(self.0.len() * 2 - 1);
        for (i, b) in self.0.iter().enumerate() {
            if i > 0 { out.push('-'); }
            out.push(match b { DockBranch::First => '0', DockBranch::Second => '1' });
        }
        out
    }
}

impl AsRef<[DockBranch]> for DockPath {
    #[inline]
    fn as_ref(&self) -> &[DockBranch] { &self.0 }
}

impl std::ops::Deref for DockPath {
    type Target = [DockBranch];
    #[inline]
    fn deref(&self) -> &[DockBranch] { &self.0 }
}

/// A node in a binary docking split tree.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DockNode<Id> {
    /// A single leaf pane identifier.
    Leaf(Id),
    /// A binary split dividing space along `axis` with `first` receiving `ratio` (`0.0..=1.0`).
    Split { axis: DockAxis, ratio: f32, first: Box<DockNode<Id>>, second: Box<DockNode<Id>> },
}

impl<Id> DockNode<Id> {
    /// Returns the total number of leaves in this subtree.
    pub fn pane_count(&self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Split { first, second, .. } => first.pane_count() + second.pane_count(),
        }
    }

    /// Appends references to all leaves in left-to-right / top-to-bottom order.
    pub fn visit_panes<'a>(&'a self, out: &mut Vec<&'a Id>) {
        match self {
            Self::Leaf(id) => out.push(id),
            Self::Split { first, second, .. } => {
                first.visit_panes(out);
                second.visit_panes(out);
            }
        }
    }

    /// Appends `(leaf_id, [x, y, w, h])` for each leaf subdivided inside `bounds`.
    pub fn leaf_rects<'a>(&'a self, bounds: [f32; 4], out: &mut Vec<(&'a Id, [f32; 4])>) {
        let [x, y, raw_w, raw_h] = bounds;
        let w = if raw_w.is_finite() { raw_w.max(0.0) } else { 0.0 };
        let h = if raw_h.is_finite() { raw_h.max(0.0) } else { 0.0 };
        match self {
            Self::Leaf(id) => out.push((id, [x, y, w, h])),
            Self::Split { axis, ratio, first, second } => {
                let r = clamp_dock_ratio(*ratio, 0.0, 1.0);
                let (a, b) = match axis {
                    DockAxis::Horizontal => ([x, y, w * r, h], [x + w * r, y, (w - w * r).max(0.0), h]),
                    DockAxis::Vertical => ([x, y, w, h * r], [x, y + h * r, w, (h - h * r).max(0.0)]),
                };
                first.leaf_rects(a, out);
                second.leaf_rects(b, out);
            }
        }
    }

    /// Returns `true` when `id` appears as a leaf in this subtree.
    pub fn contains(&self, id: &Id) -> bool where Id: PartialEq {
        match self {
            Self::Leaf(leaf) => leaf == id,
            Self::Split { first, second, .. } => first.contains(id) || second.contains(id),
        }
    }

    fn clamp_ratios(&mut self, min: f32, max: f32) {
        if let Self::Split { ratio, first, second, .. } = self {
            *ratio = clamp_dock_ratio(*ratio, min, max);
            first.clamp_ratios(min, max);
            second.clamp_ratios(min, max);
        }
    }

    fn find_path(&self, id: &Id, out: &mut Vec<DockBranch>) -> bool where Id: PartialEq {
        match self {
            Self::Leaf(leaf) => leaf == id,
            Self::Split { first, second, .. } => {
                out.push(DockBranch::First);
                if first.find_path(id, out) { return true; }
                out.pop();
                out.push(DockBranch::Second);
                if second.find_path(id, out) { return true; }
                out.pop();
                false
            }
        }
    }

    fn leaf_mut(&mut self, id: &Id) -> Option<&mut Id> where Id: PartialEq {
        match self {
            Self::Leaf(leaf) => (leaf == id).then_some(leaf),
            Self::Split { first, second, .. } => first.leaf_mut(id).or_else(|| second.leaf_mut(id)),
        }
    }

    fn swap_leaves(&mut self, a: &Id, b: &Id) -> bool where Id: PartialEq {
        let Self::Split { first, second, .. } = self else { return false };
        match (first.contains(a), first.contains(b)) {
            (true, true) => first.swap_leaves(a, b),
            (false, false) => second.swap_leaves(a, b),
            (true, false) => match (first.leaf_mut(a), second.leaf_mut(b)) {
                (Some(pa), Some(pb)) => { std::mem::swap(pa, pb); true }
                _ => false,
            },
            (false, true) => match (first.leaf_mut(b), second.leaf_mut(a)) {
                (Some(pb), Some(pa)) => { std::mem::swap(pa, pb); true }
                _ => false,
            },
        }
    }

    fn split_leaf(self, target: &Id, incoming: Id, edge: DockEdge, ratio_in: f32) -> Result<Self, (Self, Id)>
    where
        Id: PartialEq,
    {
        match self {
            Self::Leaf(leaf) if &leaf == target => Ok(wrap_split(Self::Leaf(leaf), incoming, edge, ratio_in)),
            Self::Leaf(leaf) => Err((Self::Leaf(leaf), incoming)),
            Self::Split { axis, ratio, first, second } => match first.split_leaf(target, incoming, edge, ratio_in) {
                Ok(f) => Ok(Self::Split { axis, ratio, first: Box::new(f), second }),
                Err((f, inc)) => match second.split_leaf(target, inc, edge, ratio_in) {
                    Ok(s) => Ok(Self::Split { axis, ratio, first: Box::new(f), second: Box::new(s) }),
                    Err((s, inc)) => Err((Self::Split { axis, ratio, first: Box::new(f), second: Box::new(s) }, inc)),
                },
            },
        }
    }

    fn remove_leaf(self, id: &Id) -> (Option<Self>, bool) where Id: PartialEq {
        match self {
            Self::Leaf(leaf) if &leaf == id => (None, true),
            Self::Leaf(leaf) => (Some(Self::Leaf(leaf)), false),
            Self::Split { axis, ratio, first, second } => {
                let (nf, rf) = first.remove_leaf(id);
                if rf {
                    let kept = match nf { Some(f) => Self::Split { axis, ratio, first: Box::new(f), second }, None => *second };
                    return (Some(kept), true);
                }
                let (ns, rs) = second.remove_leaf(id);
                let node = match (nf, ns) {
                    (Some(f), Some(s)) => Some(Self::Split { axis, ratio, first: Box::new(f), second: Box::new(s) }),
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                };
                (node, rs)
            }
        }
    }

    fn retain_leaves<F: FnMut(&Id) -> bool>(self, keep: &mut F) -> (Option<Self>, usize) {
        match self {
            Self::Leaf(id) => if keep(&id) { (Some(Self::Leaf(id)), 0) } else { (None, 1) },
            Self::Split { axis, ratio, first, second } => {
                let (nf, df) = first.retain_leaves(keep);
                let (ns, ds) = second.retain_leaves(keep);
                let node = match (nf, ns) {
                    (Some(f), Some(s)) => Some(Self::Split { axis, ratio, first: Box::new(f), second: Box::new(s) }),
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                };
                (node, df + ds)
            }
        }
    }
}

fn wrap_split<Id>(existing: DockNode<Id>, incoming: Id, edge: DockEdge, incoming_ratio: f32) -> DockNode<Id> {
    let r = clamp_dock_ratio(incoming_ratio, DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO);
    let axis = edge.axis().unwrap_or(DockAxis::Horizontal);
    let inc = DockNode::Leaf(incoming);
    if edge.is_first() {
        DockNode::Split { axis, ratio: r, first: Box::new(inc), second: Box::new(existing) }
    } else {
        let ratio = clamp_dock_ratio(1.0 - r, DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO);
        DockNode::Split { axis, ratio, first: Box::new(existing), second: Box::new(inc) }
    }
}

/// Pure binary docking layout with single-`Id` leaves, optional empty root, and maximize/restore.
///
/// Removing a leaf collapses its parent split to the surviving sibling; removing the last leaf
/// yields an empty root (`is_empty() == true`) for cross-window moves. Maximizing a pane keeps
/// the underlying split tree intact. Enable the optional `serde` feature to derive `Serialize` and
/// `Deserialize`, and call [`DockLayout::sanitize`] after loading untrusted data.
#[cfg(feature = "serde")]
fn default_none<T>() -> Option<T> { None }

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DockLayout<Id> {
    #[cfg_attr(feature = "serde", serde(default = "default_none", skip_serializing_if = "Option::is_none"))]
    root: Option<DockNode<Id>>,
    #[cfg_attr(feature = "serde", serde(default = "default_none", skip_serializing_if = "Option::is_none"))]
    maximized: Option<Id>,
}

impl<Id> Default for DockLayout<Id> {
    #[inline]
    fn default() -> Self { Self::empty() }
}

impl<Id> DockLayout<Id> {
    /// Creates an empty docking layout (`pane_count() == 0`).
    #[inline]
    pub const fn empty() -> Self { Self { root: None, maximized: None } }
    /// Creates a docking layout with a single root leaf `id`.
    #[inline]
    pub fn single(id: Id) -> Self { Self { root: Some(DockNode::Leaf(id)), maximized: None } }
    /// Creates a docking layout from an optional root node, clamping split ratios into
    /// `[DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO]`.
    pub fn from_root(mut root: Option<DockNode<Id>>) -> Self {
        if let Some(node) = &mut root { node.clamp_ratios(DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO); }
        Self { root, maximized: None }
    }
    /// Returns `true` when the layout contains no panes.
    #[inline]
    pub const fn is_empty(&self) -> bool { self.root.is_none() }
    /// Returns a reference to the root node, if any.
    #[inline]
    pub const fn root(&self) -> Option<&DockNode<Id>> { self.root.as_ref() }
    /// Returns the total number of leaf panes in the underlying split tree.
    pub fn pane_count(&self) -> usize { self.root.as_ref().map_or(0, DockNode::pane_count) }
    /// Returns references to all leaf panes in left-to-right / top-to-bottom order.
    pub fn panes(&self) -> Vec<&Id> {
        let mut out = Vec::new();
        if let Some(root) = &self.root { root.visit_panes(&mut out); }
        out
    }
    /// Returns the currently maximized pane `Id`, if any.
    #[inline]
    pub const fn maximized(&self) -> Option<&Id> { self.maximized.as_ref() }
    /// Returns a reference to the node addressed by `path`, if it exists.
    pub fn node_at(&self, path: &[DockBranch]) -> Option<&DockNode<Id>> {
        let mut cur = self.root.as_ref()?;
        for branch in path {
            let DockNode::Split { first, second, .. } = cur else { return None };
            cur = match branch { DockBranch::First => first, DockBranch::Second => second };
        }
        Some(cur)
    }
    fn node_at_mut(&mut self, path: &[DockBranch]) -> Option<&mut DockNode<Id>> {
        let mut cur = self.root.as_mut()?;
        for branch in path {
            let DockNode::Split { first, second, .. } = cur else { return None };
            cur = match branch { DockBranch::First => first, DockBranch::Second => second };
        }
        Some(cur)
    }
    /// Returns the split ratio at `path`, or `None` if `path` does not address a split node.
    pub fn split_ratio(&self, path: &[DockBranch]) -> Option<f32> {
        match self.node_at(path)? { DockNode::Split { ratio, .. } => Some(*ratio), DockNode::Leaf(_) => None }
    }
    /// Sets the split ratio at `path`, clamped to `[DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO]`.
    pub fn set_ratio(&mut self, path: &[DockBranch], ratio: f32) -> bool {
        self.set_ratio_in(path, ratio, DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO)
    }
    /// Sets the split ratio at `path`, clamped to sanitized `[min, max]` inside `0.0..=1.0`.
    pub fn set_ratio_in(&mut self, path: &[DockBranch], ratio: f32, min: f32, max: f32) -> bool {
        let Some(DockNode::Split { ratio: slot, .. }) = self.node_at_mut(path) else { return false };
        *slot = clamp_dock_ratio(ratio, min, max);
        true
    }
    /// Resets the split ratio at `path` to [`DEFAULT_SPLIT_RATIO`] (`0.5`).
    pub fn reset_ratio(&mut self, path: &[DockBranch]) -> bool { self.set_ratio(path, DEFAULT_SPLIT_RATIO) }
    /// Replaces the entire tree with a single root leaf `id` and clears any maximized state.
    pub fn set_root(&mut self, id: Id) { self.root = Some(DockNode::Leaf(id)); self.maximized = None; }
    /// Removes all panes and clears any maximized state.
    pub fn clear(&mut self) { self.root = None; self.maximized = None; }
    /// Clears the maximized pane without modifying the underlying split tree.
    pub fn restore(&mut self) -> Option<Id> { self.maximized.take() }
    /// Computes `[x, y, w, h]` rectangles for every leaf in the underlying split tree.
    pub fn all_leaf_rects(&self, bounds: [f32; 4]) -> Vec<(&Id, [f32; 4])> {
        let mut out = Vec::new();
        if let Some(root) = &self.root { root.leaf_rects(bounds, &mut out); }
        out
    }
    /// Computes `[x, y, w, h]` rectangles for currently visible panes (respecting `maximized`).
    pub fn leaf_rects(&self, bounds: [f32; 4]) -> Vec<(&Id, [f32; 4])> where Id: PartialEq {
        if let Some(max_id) = &self.maximized && self.contains(max_id) {
            let [x, y, rw, rh] = bounds;
            let w = if rw.is_finite() { rw.max(0.0) } else { 0.0 };
            let h = if rh.is_finite() { rh.max(0.0) } else { 0.0 };
            return vec![(max_id, [x, y, w, h])];
        }
        self.all_leaf_rects(bounds)
    }
}

impl<Id: PartialEq> DockLayout<Id> {
    /// Returns `true` when `id` is currently a leaf in the tree.
    pub fn contains(&self, id: &Id) -> bool { self.root.as_ref().is_some_and(|n| n.contains(id)) }
    /// Returns the root-to-leaf [`DockPath`] for `id`, if present.
    pub fn find_pane(&self, id: &Id) -> Option<DockPath> {
        let mut branches = Vec::new();
        let found = self.root.as_ref()?.find_path(id, &mut branches);
        found.then_some(DockPath(branches))
    }
    /// Returns `true` when `id` is currently maximized.
    pub fn is_maximized(&self, id: &Id) -> bool { self.maximized.as_ref().is_some_and(|m| m == id) }
    /// Maximizes `id` without altering the split tree. Returns `false` if absent.
    pub fn maximize(&mut self, id: Id) -> bool {
        if !self.contains(&id) { return false; }
        self.maximized = Some(id);
        true
    }
    /// Toggles maximized state for `id`. Returns `true` if `id` is maximized after the call.
    pub fn toggle_maximize(&mut self, id: Id) -> bool {
        if self.is_maximized(&id) { self.maximized = None; false } else { self.maximize(id) }
    }
    /// Removes `id`, collapsing its parent split to the surviving sibling (or empty root).
    pub fn remove(&mut self, id: &Id) -> bool {
        let Some(root) = self.root.take() else { return false };
        let (next, removed) = root.remove_leaf(id);
        self.root = next;
        if removed && self.maximized.as_ref().is_some_and(|m| m == id) { self.maximized = None; }
        removed
    }
    /// Swaps two distinct existing panes in place without altering split structure or ratios.
    pub fn swap(&mut self, a: &Id, b: &Id) -> bool {
        a != b && self.root.as_mut().is_some_and(|r| r.swap_leaves(a, b))
    }
    /// Replaces `target` with an external `replacement` pane in place, returning the displaced
    /// `target`. Returns `None` if `target == replacement`, `target` is absent, or `replacement`
    /// already exists elsewhere in the layout.
    pub fn replace(&mut self, target: &Id, replacement: Id) -> Option<Id> {
        if target == &replacement || self.contains(&replacement) { return None; }
        let slot = self.root.as_mut()?.leaf_mut(target)?;
        let previous = std::mem::replace(slot, replacement);
        if self.maximized.as_ref().is_some_and(|m| m == &previous) { self.maximized = None; }
        Some(previous)
    }
    /// Keeps only leaves where `keep(id)` is `true`, collapsing orphaned splits bottom-up.
    pub fn retain(&mut self, mut keep: impl FnMut(&Id) -> bool) -> usize {
        let Some(root) = self.root.take() else { return 0 };
        let (next, dropped) = root.retain_leaves(&mut keep);
        self.root = next;
        if let Some(m) = &self.maximized && !self.contains(m) { self.maximized = None; }
        dropped
    }
    /// Docks `pane` onto `target` along `edge`, allocating `incoming_ratio` to `pane` on split.
    ///
    /// Self-drops return [`DockOutcome::NoOp`] without touching ratios or `maximized`.
    /// [`DockEdge::Center`] swaps existing panes or replaces with an external pane. Directional
    /// edges move an existing pane (collapsing its old split) or insert an external pane, clearing
    /// `maximized` so the new split is immediately visible.
    pub fn dock_at_leaf(&mut self, pane: Id, target: &Id, edge: DockEdge, incoming_ratio: f32) -> DockOutcome<Id> {
        if &pane == target { return DockOutcome::NoOp; }
        if !self.contains(target) { return DockOutcome::TargetNotFound(pane); }
        if edge.is_center() {
            if self.contains(&pane) {
                return if self.swap(&pane, target) { DockOutcome::Swapped } else { DockOutcome::NoOp };
            }
            return self.replace(target, pane).map_or(DockOutcome::NoOp, |previous| DockOutcome::Replaced { previous });
        }
        let moved = self.remove(&pane);
        let Some(root) = self.root.take() else {
            self.root = Some(DockNode::Leaf(pane));
            self.maximized = None;
            return if moved { DockOutcome::Moved } else { DockOutcome::Inserted };
        };
        match root.split_leaf(target, pane, edge, incoming_ratio) {
            Ok(next) => {
                self.root = Some(next);
                self.maximized = None;
                if moved { DockOutcome::Moved } else { DockOutcome::Inserted }
            }
            Err((restored, unplaced)) => { self.root = Some(restored); DockOutcome::TargetNotFound(unplaced) }
        }
    }
    /// Docks `pane` against the workspace root along `edge`, allocating `incoming_ratio` to `pane`.
    pub fn dock_at_root(&mut self, pane: Id, edge: DockEdge, incoming_ratio: f32) -> DockOutcome<Id> {
        if self.root.is_none() {
            self.root = Some(DockNode::Leaf(pane));
            self.maximized = None;
            return DockOutcome::Inserted;
        }
        if matches!(&self.root, Some(DockNode::Leaf(only)) if only == &pane) {
            return DockOutcome::NoOp;
        }
        if edge.is_center() {
            if matches!(&self.root, Some(DockNode::Leaf(_))) {
                let Some(DockNode::Leaf(previous)) = self.root.replace(DockNode::Leaf(pane)) else {
                    return DockOutcome::NoOp;
                };
                self.maximized = None;
                return DockOutcome::Replaced { previous };
            }
            return DockOutcome::NoOp;
        }
        let moved = self.remove(&pane);
        self.root = Some(match self.root.take() {
            Some(existing) => wrap_split(existing, pane, edge, incoming_ratio),
            None => DockNode::Leaf(pane),
        });
        self.maximized = None;
        if moved { DockOutcome::Moved } else { DockOutcome::Inserted }
    }
    /// Applies a resolved [`DockDropTarget`] using `incoming_ratio` for splits.
    pub fn apply_drop(&mut self, pane: Id, target: &DockDropTarget<Id>, incoming_ratio: f32) -> DockOutcome<Id> {
        match target {
            DockDropTarget::Empty => if self.root.is_none() {
                self.root = Some(DockNode::Leaf(pane));
                self.maximized = None;
                DockOutcome::Inserted
            } else {
                DockOutcome::NoOp
            },
            DockDropTarget::Leaf { pane: target_id, edge } => {
                self.dock_at_leaf(pane, target_id, *edge, incoming_ratio)
            }
            DockDropTarget::Outer(edge) => self.dock_at_root(pane, *edge, incoming_ratio),
        }
    }
    /// Returns `true` if dropping `pane` onto `target` would leave the layout unchanged.
    pub fn would_drop_be_noop(&self, pane: &Id, target: &DockDropTarget<Id>) -> bool {
        match target {
            DockDropTarget::Empty => self.root.is_some(),
            DockDropTarget::Leaf { pane: target_id, .. } => target_id == pane || !self.contains(target_id),
            DockDropTarget::Outer(edge) => match &self.root {
                None => false,
                Some(DockNode::Leaf(only)) => only == pane,
                Some(DockNode::Split { .. }) => edge.is_center(),
            },
        }
    }
    /// Clamps ratios to `[DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO]`, prunes duplicate leaves
    /// (keeping first occurrence), and clears orphaned `maximized` state.
    pub fn sanitize(&mut self) where Id: Clone {
        self.sanitize_with_bounds(DEFAULT_MIN_RATIO, DEFAULT_MAX_RATIO);
    }
    /// Like [`Self::sanitize`], using explicit ratio bounds `[min, max]` inside `0.0..=1.0`.
    pub fn sanitize_with_bounds(&mut self, min: f32, max: f32) where Id: Clone {
        let mut seen: Vec<Id> = Vec::new();
        let _removed = self.retain(|id| {
            if seen.iter().any(|prev| prev == id) { false } else { seen.push(id.clone()); true }
        });
        if let Some(root) = &mut self.root { root.clamp_ratios(min, max); }
        if let Some(m) = &self.maximized && !self.contains(m) { self.maximized = None; }
    }
}

/// Clamps `ratio` into sanitized `[min, max]` within `0.0..=1.0` (non-finite -> `0.5`).
pub fn clamp_dock_ratio(ratio: f32, min: f32, max: f32) -> f32 {
    let lo = if min.is_finite() { min.clamp(0.0, 1.0) } else { DEFAULT_MIN_RATIO };
    let hi = if max.is_finite() { max.clamp(lo, 1.0) } else { DEFAULT_MAX_RATIO.max(lo) };
    let r = if ratio.is_finite() { ratio } else { DEFAULT_SPLIT_RATIO };
    r.clamp(lo, hi)
}