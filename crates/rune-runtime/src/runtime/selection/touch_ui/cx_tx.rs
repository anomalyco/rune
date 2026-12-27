//! In-tree view and handler bridge for touch text-selection handles:
//! [`Cx::touch_selection_snapshot`] and [`Tx::touch_handle_grab`] / [`Tx::touch_handle_drag`] /
//! [`Tx::touch_handle_release`].
//!
//! Coordinates stay strictly in logical view points (`zoom = 1.0`, matching [`Cx::window_layout`],
//! [`Cx::selection_rects`], [`Cx::field_selection_rects`], and
//! [`Drag::window_point`](crate::Drag::window_point)) so in-tree handle overlays placed inside a
//! zoomed view (`Cx::zoom`) align without `zoom^2` drift.

use super::*;
use crate::runtime::commit::inline::is_elided_inline_child;
use crate::runtime::input::focus::set::fallback::find_node_at_path;
use crate::runtime::layout_read::SelectedRange;
use crate::runtime::selectable::virtual_selection::{OrderStep, TreeOrder, VirtualEnd};
use crate::runtime::selection::positioned::PositionedTransform;


#[doc(hidden)] pub use rune_el::runtime::touch_ui::{TOUCH_SELECTION, TouchHandleOp, touch_selection_moved};

fn node_disabled_in(nodes: &[Node], i: usize) -> bool {
    std::iter::successors(Some(i), |&p| nodes[p].parent()).any(|k| nodes[k].a11y.disabled)
}

fn node_read_only_in(nodes: &[Node], i: usize) -> bool {
    let next = |&p: &usize| {
        let parent = nodes[p].parent()?;
        if nodes[parent].text().is_some_and(|t| !t.cold.line_widgets.is_empty()) {
            nodes[parent].parent()
        } else {
            Some(parent)
        }
    };
    nodes[i].input.as_deref().is_some_and(|inp| inp.read_only)
        || std::iter::successors(Some(i), next)
            .any(|k| nodes[k].a11y.more.as_ref().is_some_and(|m| m.read_only()))
}

fn node_hidden_in(nodes: &[Node], geom: types::NodeGeom<'_>, i: usize) -> bool {
    let mut cur = Some(i);
    let mut layer_opacity = 1.0_f32;
    while let Some(j) = cur {
        if is_elided_inline_child(nodes, geom, j) {
            return true;
        }
        let n = &nodes[j];
        if n.hidden() || n.vis.opacity <= 0.001 || n.vis.layer_opacity <= 0.001 {
            return true;
        }
        layer_opacity *= n.vis.layer_opacity;
        if layer_opacity <= 0.001 {
            return true;
        }
        cur = n.parent();
    }
    false
}



impl RuntimeCore {
    /// Clipped handle anchors and toolbar content rect for the active field or selectable text
    /// computed directly from `nodes` in logical view points (`zoom = 1.0`).
    ///
    /// Pass `ranges: Some(&measured.selection)` during Pass 1 / Pass 2 settle measurements (where
    /// `self.tree.nodes` may hold moved stubs) and `None` when querying `self.tree.nodes`.
    #[doc(hidden)] pub fn touch_selection_snapshot_in_tree(
        &self,
        ranges: Option<&[SelectedRange]>,
    ) -> Option<TouchSelectionSnapshot> {
        self.touch_selection_snapshot_opt(None, ranges)
    }

    #[doc(hidden)] pub fn touch_selection_snapshot_in(
        &self,
        nodes: &[Node],
        ranges: Option<&[SelectedRange]>,
    ) -> Option<TouchSelectionSnapshot> {
        self.touch_selection_snapshot_opt(self.normalize_slice_nodes(nodes), ranges)
    }

    fn touch_selection_snapshot_opt(
        &self,
        nodes: Option<&[Node]>,
        ranges: Option<&[SelectedRange]>,
    ) -> Option<TouchSelectionSnapshot> {
        if let Some(snap) = self.field_touch_selection_snapshot_opt(nodes) {
            return Some(snap);
        }
        self.selectable_touch_selection_snapshot_opt(nodes, ranges)
    }

    /// Once a frame (or after programmatic scroll requests): whether a live
    /// [`Cx::touch_selection_snapshot`] read moved since the view last saw it.
    #[doc(hidden)] pub fn touch_selection_read_moved(&self) -> bool {
        let seen = &self.commit.layout_seen.rects;
        !seen.is_empty()
            && seen.contains_key(TOUCH_SELECTION)
            && touch_selection_moved(
                seen.touch_selection.as_deref(),
                self.touch_selection_snapshot_in_tree(None).as_ref(),
            )
    }

    /// Applies queued in-tree [`Tx::touch_handle_grab`] / [`Tx::touch_handle_drag`] /
    /// [`Tx::touch_handle_release`] operations in call order.
    #[doc(hidden)] pub fn apply_touch_handle_ops(
        &mut self,
        app: &mut dyn AppDriver,
        ops: Vec<TouchHandleOp>,
    ) {
        for op in ops {
            match op {
                TouchHandleOp::Grab(handle, x, y) => {
                    self.touch_handle_grab_view(handle, x, y);
                }
                TouchHandleOp::Drag(x, y) => {
                    self.touch_handle_drag_view(app, x, y);
                }
                TouchHandleOp::Release => {
                    let was_caret = matches!(
                        &self.edit.handle_drag,
                        HandleDrag::Field(f) if f.1 == Handle::Caret
                    );
                    self.touch_handle_release();
                    if was_caret {
                        self.commit.dirty = true;
                    }
                }
            }
        }
    }

    fn node_box_opt(&self, nodes: Option<&[Node]>, i: usize) -> [f32; 4] {
        let [x, y, w, h] = nodes.map_or_else(|| self.placed_tree(i, true), |ns| self.placed(ns, i, true));
        [x, y, x + w, y + h]
    }

    fn node_visible_clip_opt(&self, nodes: Option<&[Node]>, i: usize, extra: Option<[f32; 4]>) -> [f32; 4] {
        let node_at = |idx| nodes.map_or_else(|| self.tree.node(idx), |ns| &ns[idx]);
        let mut clip = [0.0, 0.0, self.viewport.0, self.viewport.1];
        let start = node_at(i);
        let mut cur = start.parent().filter(|_| start.above.is_none());
        while let Some(a) = cur {
            let n = node_at(a);
            if n.scroll.is_some() || n.collapsing() || n.vis.clip_radius.is_some() {
                clip = intersect(clip, self.node_box_opt(nodes, a));
            } else if n.vis.clip.is_some() {
                clip = n.child_clip_axes().intersect(clip, self.node_box_opt(nodes, a));
            }
            cur = n.parent().filter(|_| n.above.is_none());
        }
        if let Some(r) = extra {
            clip = intersect(clip, r);
        }
        clip
    }

    fn field_touch_selection_snapshot_opt(&self, nodes: Option<&[Node]>) -> Option<TouchSelectionSnapshot> {
        let i = match nodes {
            None => self.focused_index().filter(|&i| !self.subtree_exiting(i))?,
            Some(ns) => self.kbd
                .focus
                .path()
                .and_then(|p| {
                    ns.iter().position(|n| {
                        n.path == p && n.input.as_deref().is_some_and(|inp| inp.edit.focused)
                    })
                })
                .or_else(|| {
                    ns.iter()
                        .position(|n| n.input.as_deref().is_some_and(|inp| inp.edit.focused))
                })?,
        };
        if nodes.map_or_else(|| self.node_disabled(i), |ns| node_disabled_in(ns, i)) {
            return None;
        }
        let n = nodes.map_or_else(|| self.tree.node(i), |ns| &ns[i]);
        let (inp, spec, laid) = (n.input.as_deref()?, n.text_spec()?, n.text_layout()?);
        let (a, b) = field_touch_range(&inp.edit)?;
        let read_only = nodes.map_or_else(|| self.is_node_read_only(i), |ns| node_read_only_in(ns, i));
        let secure = inp.edit.is_secure()
            || nodes.map_or_else(|| self.tree.node_is_secure(i), |ns| crate::runtime::types::TreeState::node_is_secure_in(ns, i));
        if a == b && read_only {
            return None;
        }
        let rect = self.node_box_opt(nodes, i);
        let s = self.env.scale;
        let flow = laid.view();
        let [mut ox, oy] = links::origin(self.node_inset(n), spec, flow, rect, s, 1.0);
        if inp.single_line {
            ox -= self.edit.single_line_scroll(&n.path);
        }
        let clip = self.node_visible_clip_opt(nodes, i, Some(rect));
        let anchor_at = |byte: usize, affinity: crate::text::Affinity| -> HandleAnchor {
            let bb = flow.caret(byte, affinity, 0.0);
            let x = ox + bb.x0 / s;
            let top = oy + bb.y0 / s;
            let bottom = if bb.y1 > bb.y0 {
                oy + bb.y1 / s
            } else {
                top + spec.style.line_px()
            };
            let visible = Self::anchor_visible(x, top, bottom, clip);
            HandleAnchor { x, top, bottom, visible }
        };
        let can_select_all = field_can_select_all(&inp.edit);
        if a == b {
            let byte = caret_index(&inp.edit, spec.display_str(Some(inp)));
            let start = anchor_at(byte, inp.edit.affinity);
            let content_rect = if start.visible {
                [start.x, start.top, start.x, start.bottom]
            } else {
                [0.0; 4]
            };
            return Some(TouchSelectionSnapshot {
                kind: TouchSelectionKind::FieldCaret,
                start,
                end: None,
                content_rect,
                editable: true,
                can_copy: false,
                can_select_all,
                revision: self.edit.touch_selection_rev,
            });
        }
        let (da, db) = inp.edit.display_selection_range(a, b);
        let start = anchor_at(da, crate::text::Affinity::Downstream);
        let end = anchor_at(db, crate::text::Affinity::Upstream);
        let mut content: Option<[f32; 4]> = None;
        for (bb, _) in flow.range_boxes(da, db, true) {
            let r = [
                ox + bb.x0 / s,
                oy + bb.y0 / s,
                ox + bb.x1 / s,
                oy + bb.y1 / s,
            ];
            content = union_rect(content, intersect(r, clip));
        }
        let content_rect = content.unwrap_or_else(|| Self::handles_fallback_rect(start, Some(end)));
        Some(TouchSelectionSnapshot {
            kind: TouchSelectionKind::FieldRange,
            start,
            end: Some(end),
            content_rect,
            editable: !read_only,
            can_copy: !secure,
            can_select_all,
            revision: self.edit.touch_selection_rev,
        })
    }

    fn selectable_touch_selection_snapshot_opt(
        &self,
        nodes: Option<&[Node]>,
        ranges: Option<&[SelectedRange]>,
    ) -> Option<TouchSelectionSnapshot> {
        if self.is_selection_ui_hidden() || self.pointer.touch_in_select_drag() {
            return None;
        }
        let sel = self.edit.selectable.phase.selection()?;
        let (start, end, content) = match ranges {
            None => {
                let h = self.selection_holder_end()?;
                let f = self.focus_holder_end(h)?;
                let ((se, sb), (ee, eb)) = if h == f {
                    let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
                    if a >= b {
                        return None;
                    }
                    ((h, a), (h, b))
                } else if self.tree_order(h) < self.tree_order(f) {
                    ((h, sel.anchor), (f, sel.focus))
                } else {
                    ((f, sel.focus), (h, sel.anchor))
                };
                let to_idx = |e: EndRef| match e {
                    EndRef::Mounted(i) => Some(i),
                    EndRef::Offscreen(..) => None,
                };
                let start = to_idx(se).map_or(HandleAnchor::hidden(), |i| {
                    self.selectable_end_anchor_opt(nodes, i, sb, crate::text::Affinity::Downstream)
                });
                let end = to_idx(ee).map_or(HandleAnchor::hidden(), |i| {
                    self.selectable_end_anchor_opt(nodes, i, eb, crate::text::Affinity::Upstream)
                });
                let mut content: Option<[f32; 4]> = None;
                for (i, a, b) in self.selection_ranges() {
                    let clip = self.node_visible_clip_opt(nodes, i, None);
                    self.for_each_selectable_box_opt(nodes, i, a, b, |r| {
                        content = union_rect(content, intersect(r, clip));
                    });
                }
                (start, end, content)
            }
            Some(ranges) => {
                let ((si, sb), (ei, eb)) = match &sel.far {
                    None => {
                        let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
                        if a >= b {
                            return None;
                        }
                        let (j, _) = self.resolve_end_opt(nodes, &sel.path, sel.anchor_end.as_ref())?;
                        ((j, a), (j, b))
                    }
                    Some(far) => {
                        let (ai, a_ord) = self.resolve_end_opt(nodes, &sel.path, sel.anchor_end.as_ref())?;
                        let (fi, f_ord) = self.resolve_end_opt(nodes, &far.path, far.end.as_ref())?;
                        match a_ord.cmp(&f_ord) {
                            std::cmp::Ordering::Equal => {
                                let (sa, sb) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
                                if sa >= sb {
                                    return None;
                                }
                                ((ai, sa), (ai, sb))
                            }
                            std::cmp::Ordering::Less => ((ai, sel.anchor), (fi, sel.focus)),
                            std::cmp::Ordering::Greater => ((fi, sel.focus), (ai, sel.anchor)),
                        }
                    }
                };
                let start = si.map_or(HandleAnchor::hidden(), |i| {
                    self.selectable_end_anchor_opt(nodes, i, sb, crate::text::Affinity::Downstream)
                });
                let end = ei.map_or(HandleAnchor::hidden(), |i| {
                    self.selectable_end_anchor_opt(nodes, i, eb, crate::text::Affinity::Upstream)
                });
                let mut content: Option<[f32; 4]> = None;
                for (path, a, b) in ranges {
                    let found = nodes.map_or_else(|| self.find_path_in_tree(path), |ns| find_node_at_path(&self.tree, ns, path));
                    if let Some(j) = found {
                        let clip = self.node_visible_clip_opt(nodes, j, None);
                        self.for_each_selectable_box_opt(nodes, j, *a, *b, |r| {
                            content = union_rect(content, intersect(r, clip));
                        });
                    }
                }
                (start, end, content)
            }
        };
        let content_rect = content.unwrap_or_else(|| Self::handles_fallback_rect(start, Some(end)));
        Some(TouchSelectionSnapshot {
            kind: TouchSelectionKind::SelectableRange,
            start,
            end: Some(end),
            content_rect,
            editable: false,
            can_copy: true,
            can_select_all: false,
            revision: self.edit.touch_selection_rev,
        })
    }

    /// Resolves a selectable endpoint against `nodes` and computes its canonical `TreeOrder`
    /// (matching `RuntimeCore::tree_order`) so start/end orientation stays exact even when one end
    /// is offscreen and the mounted end sits at byte `0` or `len` with no nonempty `SelectedRange`.
    fn resolve_end_opt(
        &self,
        nodes: Option<&[Node]>,
        path: &str,
        v_end: Option<&VirtualEnd>,
    ) -> Option<(Option<usize>, TreeOrder)> {
        let find_path = |p: &str| nodes.map_or_else(|| self.find_path_in_tree(p), |ns| find_node_at_path(&self.tree, ns, p));
        let rank_of = |s: usize| if nodes.is_some() { s } else { self.tree_order_rank(s) };
        let build_ord = |start: usize, a: OrderStep, b: Option<OrderStep>| match nodes {
            None => self.build_tree_order_in_tree(start, a, b),
            Some(ns) => self.build_tree_order_in(ns, start, a, b),
        };
        if let Some(end) = v_end
            && let Some(v) = self.commit.virtuals.get(&end.list_path)
        {
            let row_idx = v.index_of(&end.row_key)?;
            let full = end.full_path();
            if let Some(i) = find_path(&full) {
                return Some((Some(i), build_ord(i, OrderStep::node(rank_of(i)), None)));
            }
            let list_node = find_path(&end.list_path)?;
            let order_in_row = v
                .selection
                .pins
                .texts()
                .iter()
                .find(|t| t.row_key == end.row_key && t.rel_path == end.rel_path)
                .map_or(0, |t| t.order_in_row);
            let ord = build_ord(
                list_node,
                OrderStep::virtual_row(rank_of(list_node), row_idx),
                Some(OrderStep::offscreen_leaf(order_in_row)),
            );
            return Some((None, ord));
        }
        if let Some(i) = find_path(path) {
            return Some((Some(i), build_ord(i, OrderStep::node(rank_of(i)), None)));
        }
        for (list_path, v) in &self.commit.virtuals {
            if let Some(t) = v.selection.pins.texts().iter().find(|t| t.path == path) {
                let list_node = find_path(list_path)?;
                let row_idx = v.index_of(&t.row_key).unwrap_or(t.row_index);
                let ord = build_ord(
                    list_node,
                    OrderStep::virtual_row(rank_of(list_node), row_idx),
                    Some(OrderStep::offscreen_leaf(t.order_in_row)),
                );
                return Some((None, ord));
            }
        }
        None
    }

    fn selectable_end_anchor_opt(
        &self,
        nodes: Option<&[Node]>,
        i: usize,
        byte: usize,
        affinity: crate::text::Affinity,
    ) -> HandleAnchor {
        if nodes.map_or_else(|| self.is_text_hidden(i), |ns| node_hidden_in(ns, self.geom(), i)) {
            return HandleAnchor::hidden();
        }
        let n = nodes.map_or_else(|| self.tree.node(i), |ns| &ns[i]);
        let Some(spec) = n.text_spec() else {
            return HandleAnchor::hidden();
        };
        let rect = self.node_box_opt(nodes, i);
        if rect[2] <= rect[0] || rect[3] <= rect[1] {
            return HandleAnchor::hidden();
        }
        let clip = self.node_visible_clip_opt(nodes, i, None);
        if let Some(pt) = spec.positioned() {
            let tf = PositionedTransform::from_window_box(self.node_inset(n), pt, rect, 1.0);
            let Some(c) = pt.caret(byte.min(pt.len())) else {
                return HandleAnchor::hidden();
            };
            let x = tf.ox + c[0] * tf.sx;
            let top = tf.oy + c[1] * tf.sy;
            let bottom = top + (c[3] * tf.sy).max(1.0);
            let visible = Self::anchor_visible(x, top, bottom, clip);
            return HandleAnchor { x, top, bottom, visible };
        }
        let Some(laid) = n.text_layout() else {
            return HandleAnchor::hidden();
        };
        let flow = laid.view();
        let s = self.env.scale;
        let [ox, oy] = links::origin(self.node_inset(n), spec, flow, rect, s, 1.0);
        let clamped = byte.min(spec.display_str(n.input.as_deref()).len());
        let drawn_byte = n.elided.map_or(clamped, |e| e.range(clamped, clamped).0);
        let bb = flow.caret(drawn_byte, affinity, 0.0);
        let x = ox + bb.x0 / s;
        let top = oy + bb.y0 / s;
        let bottom = if bb.y1 > bb.y0 {
            oy + bb.y1 / s
        } else {
            top + spec.style.line_px()
        };
        let visible = Self::anchor_visible(x, top, bottom, clip);
        HandleAnchor { x, top, bottom, visible }
    }

    fn for_each_selectable_box_opt(
        &self,
        nodes: Option<&[Node]>,
        i: usize,
        a: usize,
        b: usize,
        mut f: impl FnMut([f32; 4]),
    ) {
        let n = nodes.map_or_else(|| self.tree.node(i), |ns| &ns[i]);
        let Some(spec) = n.text_spec() else { return };
        let rect = self.node_box_opt(nodes, i);
        if let Some(pt) = spec.positioned() {
            let len = pt.len();
            let (a, b) = (a.min(len), b.min(len));
            if a >= b {
                return;
            }
            let tf = PositionedTransform::from_window_box(self.node_inset(n), pt, rect, 1.0);
            pt.for_each_range_box(a, b, |r| {
                let [x, y, w, h] = tf.rect_xywh(r);
                f([x, y, x + w, y + h]);
            });
            return;
        }
        let Some(laid) = n.text_layout() else { return };
        let flow = laid.view();
        let len = spec.display_str(n.input.as_deref()).len();
        let (a, b) = (a.min(len), b.min(len));
        if a >= b {
            return;
        }
        let (a, b) = n.elided.map_or((a, b), |e| e.range(a, b));
        let s = self.env.scale;
        let [ox, oy] = links::origin(self.node_inset(n), spec, flow, rect, s, 1.0);
        for (bb, _) in flow.range_boxes(a, b, true) {
            f([
                ox + bb.x0 / s,
                oy + bb.y0 / s,
                ox + bb.x1 / s,
                oy + bb.y1 / s,
            ]);
        }
    }
}
