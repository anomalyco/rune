//! Single-source-of-truth geometry accessors reading `LayoutStore::boxes` plus sparse
//! per-tree overrides for anchored/inline/exiting/hidden nodes.

use super::*;
use crate::el::Flow;
use rune_layout::BoxLayout;

#[inline(always)]
fn box_to_rect(b: &BoxLayout) -> MRect {
    MRect::new(b.x, b.y, b.w, b.h)
}

#[inline]
fn lookup_hidden_box(hidden: &[(NodeId, BoxLayout)], id: NodeId) -> BoxLayout {
    hidden
        .binary_search_by_key(&id.0, |&(k, _)| k.0)
        .map_or(BoxLayout::ZERO, |i| hidden[i].1)
}

/// Bitwise equality for two parent-space rects (0 ULP, distinguishes `-0.0` / `NaN` bits).
#[inline(always)]
#[doc(hidden)]
pub fn rect_bits_eq(a: MRect, b: MRect) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
}

/// Bitwise equality for two `[left, top, right, bottom]` inset arrays.
#[inline(always)]
#[doc(hidden)]
pub fn inset_bits_eq(a: [f32; 4], b: [f32; 4]) -> bool {
    a.map(f32::to_bits) == b.map(f32::to_bits)
}

/// Borrowed read-only view over node parent-space `local` rects and resolved `inset`s.
///
/// `LayoutStore::boxes` always stays raw, un-mirrored solver output; RTL parent mirroring,
/// RTL inset swapping, `deferred_offscreen` zeroing, and sparse overrides (`above`, `span_y_of`,
/// `El::inline`, exiting, hidden) are resolved on read so cached solver slots never double-mirror.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct NodeGeom<'a> {
    #[doc(hidden)]
    pub layout: &'a LayoutEngine,
    #[doc(hidden)]
    pub overrides: Option<&'a HashMap<NodeId, MRect>>,
    #[doc(hidden)]
    pub exiting: Option<&'a HashMap<NodeId, BoxLayout>>,
    #[doc(hidden)]
    pub hidden: &'a [(NodeId, BoxLayout)],
    #[doc(hidden)]
    pub origins: &'a [[f32; 2]],
    #[doc(hidden)]
    pub prev: bool,
}

impl<'a> NodeGeom<'a> {
    #[inline(always)]
    #[doc(hidden)]
    pub const fn curr(
        layout: &'a LayoutEngine,
        overrides: &'a HashMap<NodeId, MRect>,
        exiting: &'a HashMap<NodeId, BoxLayout>,
        hidden: &'a [(NodeId, BoxLayout)],
        origins: &'a [[f32; 2]],
    ) -> Self {
        Self { layout, overrides: Some(overrides), exiting: Some(exiting), hidden, origins, prev: false }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub const fn prev(
        layout: &'a LayoutEngine,
        overrides: &'a HashMap<NodeId, MRect>,
        exiting: &'a HashMap<NodeId, BoxLayout>,
        hidden: &'a [(NodeId, BoxLayout)],
        origins: &'a [[f32; 2]],
    ) -> Self {
        Self { layout, overrides: Some(overrides), exiting: Some(exiting), hidden, origins, prev: true }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub const fn from_layout(layout: &'a LayoutEngine) -> Self {
        Self { layout, overrides: None, exiting: None, hidden: &[], origins: &[], prev: false }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub const fn with_overrides(
        layout: &'a LayoutEngine,
        overrides: &'a HashMap<NodeId, MRect>,
    ) -> Self {
        Self { layout, overrides: Some(overrides), exiting: None, hidden: &[], origins: &[], prev: false }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub const fn with_origins(self, origins: &'a [[f32; 2]]) -> Self {
        Self { origins, ..self }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn with_exiting(self, exiting: &'a HashMap<NodeId, BoxLayout>) -> Self {
        Self { exiting: Some(exiting), ..self }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn raw_box(self, n: &Node) -> BoxLayout {
        if self.prev {
            if !self.layout.is_box_written(n.taffy) {
                self.layout.try_box_layout(n.taffy)
            } else if let Some(b) = self.layout.retired_box(n.id.0) {
                b
            } else {
                self.layout.prev_box_layout(n.taffy)
            }
        } else {
            self.layout.try_box_layout(n.taffy)
        }
    }

    /// Resolved padding + border inset `[left, top, right, bottom]` in logical points.
    #[inline(always)]
    #[doc(hidden)]
    pub fn inset(self, n: &Node) -> [f32; 4] {
        if n.deferred_offscreen() {
            return [0.0; 4];
        }
        let gf = n.geom_flags.0;
        if gf & (NodeGeomFlags::ZERO_BOX | NodeGeomFlags::EXITING | NodeGeomFlags::HIDDEN_BOX | NodeGeomFlags::ZERO_INSET) != 0
        {
            return self.inset_cold(n, gf);
        }
        let mut ins = self.raw_box(n).inset;
        if n.flow() == Flow::Rtl {
            ins.swap(0, 2);
        }
        ins
    }

    #[cold]
    #[inline(never)]
    fn inset_cold(self, n: &Node, gf: u8) -> [f32; 4] {
        if gf & (NodeGeomFlags::ZERO_BOX | NodeGeomFlags::ZERO_INSET) != 0 {
            return [0.0; 4];
        }
        if gf & NodeGeomFlags::EXITING != 0 {
            return self.exiting.and_then(|m| m.get(&n.id)).map_or([0.0; 4], |b| b.inset);
        }
        lookup_hidden_box(self.hidden, n.id).inset
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn has_zero_inset(self, n: &Node) -> bool {
        inset_bits_eq(self.inset(n), [0.0; 4])
    }

    /// Parent-independent resolved `(w, h)` in logical points.
    #[inline(always)]
    #[doc(hidden)]
    pub fn size(self, n: &Node) -> (f32, f32) {
        if n.deferred_offscreen() {
            return (0.0, 0.0);
        }
        if !n.geom_flags.has_non_raw_size() {
            let b = self.raw_box(n);
            return (b.w, b.h);
        }
        self.size_cold(n)
    }

    #[cold]
    #[inline(never)]
    fn size_cold(self, n: &Node) -> (f32, f32) {
        let gf = n.geom_flags.0;
        if gf & NodeGeomFlags::ZERO_BOX != 0 {
            return (0.0, 0.0);
        }
        if gf & NodeGeomFlags::EXITING != 0 {
            return self.exiting.and_then(|m| m.get(&n.id)).map_or((0.0, 0.0), |b| (b.w, b.h));
        }
        if gf & NodeGeomFlags::HIDDEN_BOX != 0 {
            let b = lookup_hidden_box(self.hidden, n.id);
            return (b.w, b.h);
        }
        self.overrides.and_then(|m| m.get(&n.id)).map_or((0.0, 0.0), |r| (r.w, r.h))
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn w(self, n: &Node) -> f32 {
        self.size(n).0
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn h(self, n: &Node) -> f32 {
        self.size(n).1
    }

    /// Resolved parent-space `MRect` when the caller already has `parent`.
    #[inline(always)]
    #[doc(hidden)]
    pub fn local_with_parent(self, n: &Node, parent: Option<&Node>) -> MRect {
        if n.deferred_offscreen() {
            return MRect::ZERO;
        }
        let gf = n.geom_flags.0;
        if gf == 0 {
            let b = self.raw_box(n);
            return MRect::new(b.x, b.y, b.w, b.h);
        }
        self.local_cold(n, parent, gf)
    }

    #[cold]
    #[inline(never)]
    fn local_cold(self, n: &Node, parent: Option<&Node>, gf: u8) -> MRect {
        if gf & NodeGeomFlags::ZERO_BOX != 0 {
            return MRect::ZERO;
        }
        if gf & NodeGeomFlags::EXITING != 0 {
            return self.exiting.and_then(|m| m.get(&n.id)).map_or(MRect::ZERO, box_to_rect);
        }
        if gf & NodeGeomFlags::HIDDEN_BOX != 0 {
            return box_to_rect(&lookup_hidden_box(self.hidden, n.id));
        }
        if gf & NodeGeomFlags::HAS_LOCAL_OVERRIDE != 0 {
            return self.overrides.and_then(|m| m.get(&n.id)).copied().unwrap_or(MRect::ZERO);
        }
        let b = self.raw_box(n);
        let x = if gf & NodeGeomFlags::RTL_MIRRORED_PARENT != 0
            && let Some(p) = parent
        {
            self.w(p) - b.x - b.w
        } else {
            b.x
        };
        MRect::new(x, b.y, b.w, b.h)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn local(self, nodes: &[Node], i: usize) -> MRect {
        self.local_of(nodes, &nodes[i])
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn local_of(self, nodes: &[Node], n: &Node) -> MRect {
        if n.deferred_offscreen() {
            return MRect::ZERO;
        }
        let gf = n.geom_flags.0;
        if gf == 0 {
            return box_to_rect(&self.raw_box(n));
        }
        let parent = if gf & NodeGeomFlags::RTL_MIRRORED_PARENT != 0 {
            n.parent().and_then(|p| nodes.get(p))
        } else {
            None
        };
        self.local_cold(n, parent, gf)
    }

    /// Resolved parent-space `MRect` for `slot` in a pre-commit [`OldTreeView`], consulting
    /// `old.old_override(id)` and `old.old_node(parent)` instead of post-commit tree state.
    #[inline]
    #[doc(hidden)]
    pub fn local_old(self, old: &OldTreeView<'_>, slot: NodeSlot) -> MRect {
        let Some(n) = old.old_node(slot) else { return MRect::ZERO };
        self.local_of_old(old, n)
    }

    #[inline]
    #[doc(hidden)]
    pub fn local_of_old(self, old: &OldTreeView<'_>, n: &Node) -> MRect {
        if n.deferred_offscreen() {
            return MRect::ZERO;
        }
        let gf = n.geom_flags.0;
        if gf == 0 {
            return box_to_rect(&self.raw_box(n));
        }
        if gf & NodeGeomFlags::ZERO_BOX != 0 {
            return MRect::ZERO;
        }
        if gf & NodeGeomFlags::EXITING != 0 {
            return self.exiting.and_then(|m| m.get(&n.id)).map_or(MRect::ZERO, box_to_rect);
        }
        if gf & NodeGeomFlags::HIDDEN_BOX != 0 {
            return box_to_rect(&lookup_hidden_box(self.hidden, n.id));
        }
        if gf & NodeGeomFlags::HAS_LOCAL_OVERRIDE != 0 {
            return old.old_override(n.id).unwrap_or(MRect::ZERO);
        }
        let b = self.raw_box(n);
        let x = if gf & NodeGeomFlags::RTL_MIRRORED_PARENT != 0
            && let Some(p) = n.parent().and_then(|pi| old.old_node(pi))
        {
            self.w_old(old, p) - b.x - b.w
        } else {
            b.x
        };
        MRect::new(x, b.y, b.w, b.h)
    }

    /// Resolved `(w, h)` for a node in a pre-commit [`OldTreeView`].
    #[inline]
    #[doc(hidden)]
    pub fn size_old(self, old: &OldTreeView<'_>, n: &Node) -> (f32, f32) {
        if n.deferred_offscreen() {
            return (0.0, 0.0);
        }
        if !n.geom_flags.has_non_raw_size() {
            let b = self.raw_box(n);
            return (b.w, b.h);
        }
        let gf = n.geom_flags.0;
        if gf & NodeGeomFlags::ZERO_BOX != 0 {
            return (0.0, 0.0);
        }
        if gf & NodeGeomFlags::EXITING != 0 {
            return self.exiting.and_then(|m| m.get(&n.id)).map_or((0.0, 0.0), |b| (b.w, b.h));
        }
        if gf & NodeGeomFlags::HIDDEN_BOX != 0 {
            let b = lookup_hidden_box(self.hidden, n.id);
            return (b.w, b.h);
        }
        old.old_override(n.id).map_or((0.0, 0.0), |r| (r.w, r.h))
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn w_old(self, old: &OldTreeView<'_>, n: &Node) -> f32 {
        self.size_old(old, n).0
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn h_old(self, old: &OldTreeView<'_>, n: &Node) -> f32 {
        self.size_old(old, n).1
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn target_old(self, old: &OldTreeView<'_>, slot: NodeSlot) -> [f32; 4] {
        let Some(n) = old.old_node(slot) else { return [0.0; 4] };
        if n.geom_flags.is_zero_target() || n.deferred_offscreen() {
            return [0.0; 4];
        }
        let o = old.old_origin(slot);
        let (w, h) = self.size_old(old, n);
        [o[0], o[1], o[0] + w, o[1] + h]
    }

    /// Resolved parent-space `MRect` for live `slot` in `tree`.
    #[inline(always)]
    #[doc(hidden)]
    pub fn local_tree(self, tree: &TreeState, slot: NodeSlot) -> MRect {
        self.local(tree.slots_slice(), slot)
    }

    /// Resolved root-space target `[x0, y0, x1, y1]` for live `slot` in `tree`.
    #[inline(always)]
    #[doc(hidden)]
    pub fn target_tree(self, tree: &TreeState, slot: NodeSlot) -> [f32; 4] {
        self.target_of(tree.node(slot), self.origin(slot))
    }

    /// Root-space `[x0, y0]` origin for node index `i` (`[0.0, 0.0]` when absent).
    #[inline(always)]
    #[doc(hidden)]
    pub fn origin(self, i: usize) -> [f32; 2] {
        self.origins.get(i).copied().unwrap_or([0.0, 0.0])
    }

    /// Reconstructs `n`'s root-space target `[x0, y0, x1, y1]` from `origin` and resolved size.
    #[inline(always)]
    #[doc(hidden)]
    pub fn target_of(self, n: &Node, origin: [f32; 2]) -> [f32; 4] {
        if n.deferred_offscreen() {
            return [origin[0], origin[1], origin[0], origin[1]];
        }
        if n.geom_flags.is_zero_target() {
            return [0.0; 4];
        }
        let (w, h) = self.size(n);
        [origin[0], origin[1], origin[0] + w, origin[1] + h]
    }

    /// Reconstructs node `i`'s root-space target `[x0, y0, x1, y1]` in logical points.
    #[inline(always)]
    #[doc(hidden)]
    pub fn target(self, nodes: &[Node], i: usize) -> [f32; 4] {
        self.target_of(&nodes[i], self.origin(i))
    }

}

/// Records an explicit parent-space `local` override on `n` (leaving `LayoutStore::boxes` raw).
#[inline]
#[doc(hidden)]
pub fn set_local_override(overrides: &mut HashMap<NodeId, MRect>, n: &mut Node, rect: MRect) {
    overrides.insert(n.id, rect);
    n.geom_flags.set(NodeGeomFlags::HAS_LOCAL_OVERRIDE, true);
    n.geom_flags.set(NodeGeomFlags::ZERO_BOX, false);
    n.geom_flags.set(NodeGeomFlags::RTL_MIRRORED_PARENT, false);
    n.geom_flags.set(NodeGeomFlags::HIDDEN_BOX, false);
    n.geom_flags.set(NodeGeomFlags::ZERO_TARGET, false);
}

/// Forces `n`'s root-space `target` to `[0.0; 4]` while leaving its resolved `local` intact.
#[inline(always)]
#[doc(hidden)]
pub fn set_zero_target(n: &mut Node, origin: &mut [f32; 2]) {
    *origin = [0.0, 0.0];
    n.geom_flags.set(NodeGeomFlags::ZERO_TARGET, true);
}

/// Marks `n` as placed directly from `LayoutStore::boxes[n.taffy]` (optionally RTL-mirrored).
#[inline(always)]
#[doc(hidden)]
pub fn set_placed_geom(
    overrides: &mut HashMap<NodeId, MRect>,
    n: &mut Node,
    rtl_mirrored_parent: bool,
) {
    if n.geom_flags.has_local_override() {
        overrides.remove(&n.id);
    }
    n.geom_flags = if rtl_mirrored_parent {
        NodeGeomFlags(NodeGeomFlags::RTL_MIRRORED_PARENT)
    } else {
        NodeGeomFlags::EMPTY
    };
}

/// Marks `n` as explicitly zero-sized/zero-inset without mutating `LayoutStore::boxes`.
#[inline(always)]
#[doc(hidden)]
pub fn set_zero_geom(overrides: &mut HashMap<NodeId, MRect>, n: &mut Node) {
    if n.geom_flags.has_local_override() {
        overrides.remove(&n.id);
    }
    n.geom_flags = NodeGeomFlags::ZERO;
}

/// Copies `old`'s `geom_flags` (and sparse `local_overrides` entry if set) into `dst` / `dst_ov`.
#[inline]
#[doc(hidden)]
pub fn copy_geom_from(
    dst_ov: &mut HashMap<NodeId, MRect>,
    src_ov: &HashMap<NodeId, MRect>,
    dst: &mut Node,
    old: &Node,
) {
    if old.geom_flags.has_local_override() {
        if let Some(&r) = src_ov.get(&old.id) {
            dst_ov.insert(dst.id, r);
        } else {
            dst_ov.remove(&dst.id);
        }
    } else if dst.geom_flags.has_local_override() {
        dst_ov.remove(&dst.id);
    }
    dst.geom_flags = old.geom_flags;
}

/// Updates `n`'s local override when `n` already owns its own `overrides` slot, or restores a saved one.
#[inline]
#[doc(hidden)]
pub fn save_and_override_local(
    overrides: &mut HashMap<NodeId, MRect>,
    n: &mut Node,
    rect: MRect,
) -> (NodeGeomFlags, Option<MRect>) {
    let saved_flags = n.geom_flags;
    let saved_ov = overrides.insert(n.id, rect);
    n.geom_flags = NodeGeomFlags(NodeGeomFlags::HAS_LOCAL_OVERRIDE);
    (saved_flags, saved_ov)
}

#[inline]
#[doc(hidden)]
pub fn restore_local_override(
    overrides: &mut HashMap<NodeId, MRect>,
    n: &mut Node,
    saved: (NodeGeomFlags, Option<MRect>),
) {
    match saved.1 {
        Some(r) => {
            overrides.insert(n.id, r);
        }
        None => {
            overrides.remove(&n.id);
        }
    }
    n.geom_flags = saved.0;
}

impl TreeState {
    #[inline(always)]
    #[doc(hidden)]
    pub fn geom<'a>(&'a self, layout: &'a LayoutEngine) -> NodeGeom<'a> {
        NodeGeom::curr(layout, &self.local_overrides, &self.exiting_boxes, &self.hidden_boxes, &self.root_origins)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn prev_geom<'a>(&'a self, layout: &'a LayoutEngine) -> NodeGeom<'a> {
        NodeGeom::prev(layout, &self.local_overrides, &self.exiting_boxes, &self.hidden_boxes, &self.root_origins)
    }

    /// Drops `exiting_boxes` entries for nodes removed by `prune_exited` or resurrected.
    #[doc(hidden)]
    pub fn prune_exiting_boxes(&mut self) {
        if self.exiting_boxes.is_empty() {
            return;
        }
        let mut exiting_boxes = std::mem::take(&mut self.exiting_boxes);
        let slots = self.slots_slice();
        let alive = self.alive_bits();
        let node_index = &self.node_index;
        exiting_boxes.retain(|id, _| {
            node_index
                .get(id)
                .filter(|&i| i < slots.len() && alive.get(i >> 6).is_some_and(|&w| (w >> (i & 63)) & 1 != 0))
                .is_some_and(|i| slots[i].geom_flags.is_exiting())
        });
        self.exiting_boxes = exiting_boxes;
    }
}

impl RuntimeCore {
    /// Current node geometry view backed by `self.commit.layout` and `self.tree`'s sparse maps.
    #[inline(always)]
    #[doc(hidden)]
    pub fn geom(&self) -> NodeGeom<'_> {
        self.tree.geom(&self.commit.layout)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_local(&self, i: usize) -> MRect {
        self.node_local_of(self.tree.node(i))
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_local_of(&self, n: &Node) -> MRect {
        let parent = if n.geom_flags.0 & NodeGeomFlags::RTL_MIRRORED_PARENT != 0 {
            n.parent().and_then(|p| self.tree.get_node(p))
        } else {
            None
        };
        self.geom().local_with_parent(n, parent)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_size(&self, n: &Node) -> (f32, f32) {
        self.geom().size(n)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_w(&self, n: &Node) -> f32 {
        self.geom().w(n)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_h(&self, n: &Node) -> f32 {
        self.geom().h(n)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_inset(&self, n: &Node) -> [f32; 4] {
        self.geom().inset(n)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_target(&self, i: usize) -> [f32; 4] {
        let g = self.geom();
        g.target_of(self.tree.node(i), g.origin(i))
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_origin(&self, i: usize) -> [f32; 2] {
        self.geom().origin(i)
    }
}

impl Measurement<'_> {
    #[inline(always)]
    #[doc(hidden)]
    pub fn prev_geom<'b>(&'b self, layout: &'b LayoutEngine) -> NodeGeom<'b> {
        self.tree.prev_geom(layout)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn curr_geom<'b>(&'b self, layout: &'b LayoutEngine) -> NodeGeom<'b> {
        NodeGeom::curr(layout, &self.tree.local_overrides, &self.tree.exiting_boxes, &[], &self.tree.root_origins)
    }
}

impl Measured {
    #[inline(always)]
    #[doc(hidden)]
    pub fn geom<'a>(&'a self, tree: &'a TreeState) -> NodeGeom<'a> {
        NodeGeom::with_overrides(&self.layout, &tree.local_overrides).with_origins(&tree.root_origins)
    }
}

impl<S: 'static> Runtime<S> {
    #[inline(always)]
    #[doc(hidden)]
    pub fn geom(&self) -> NodeGeom<'_> {
        self.core().geom()
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_local(&self, i: usize) -> MRect {
        self.core().node_local(i)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_local_of(&self, n: &Node) -> MRect {
        self.core().node_local_of(n)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_size(&self, n: &Node) -> (f32, f32) {
        self.core().node_size(n)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_inset(&self, n: &Node) -> [f32; 4] {
        self.core().node_inset(n)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_target(&self, i: usize) -> [f32; 4] {
        self.core().node_target(i)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn node_origin(&self, i: usize) -> [f32; 2] {
        self.core().node_origin(i)
    }
}
