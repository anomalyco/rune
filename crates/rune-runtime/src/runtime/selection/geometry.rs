//! Wrap-aware caret and byte-range geometry queries for `text_input` elements
//! (`Runtime::text_caret_geometry`, `Runtime::text_range_rects`, and their `Tx` counterparts).

use std::ops::Range;

use super::*;
use crate::TextCaretGeometry;

impl RuntimeCore {
    /// Resolves text field `i`'s unturned window-space border box, unturned pointer `(ux, uy)`,
    /// and drawn scale `z`.
    ///
    /// When an intervening same-frame commit clears `tree.built` before the next paint pass,
    /// reuses the field's last-painted slot so scroll offsets (including active `SpatialNode`
    /// offsets), scale, rotation, and live transforms stay aligned with what was pressed.
    /// Falls back to the scrolled, sticky- and anchor-adjusted layout box when no valid
    /// painted slot remains.
    pub(super) fn input_box_and_point(&self, i: usize, x: f32, y: f32) -> ([f32; 4], f32, f32, f32) {
        let drawn_len = self.paint.drawn.len();
        if self.tree.built && drawn_len == self.tree.slot_cap() {
            let (rect, ux, uy) = self.unturned_box_and_point(i, x, y);
            let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
            return (rect, ux, uy, z);
        }
        if drawn_len > 0
            && !self.tree.built_compacted()
            && drawn_len == self.tree.built_slot_cap()
            && let Some(bi) = self.tree.built_slot_of_id(i, self.tree.node(i).id)
            && self.built_slot_has_drawn_box(bi)
        {
            let (rect, ux, uy) = self.unturned_box_and_point(bi, x, y);
            let z = self.paint.drawn_scale.get(bi).copied().unwrap_or(1.0).max(1e-4);
            return (rect, ux, uy, z);
        }
        let win = self.anchor_window_bounds(false);
        let mut rect = self.anchored_target_tree(i, win);
        let dy = self.stack_row_dy_in_tree(i) + self.root_y_offset();
        rect[1] += dy;
        rect[3] += dy;
        (rect, x, y, 1.0)
    }

    /// Whether `unturned_box_and_point(bi, ..)` can read last-painted buffers for built slot `bi`
    /// without indexing `self.tree` at `bi` (which may hold a different node after a commit).
    fn built_slot_has_drawn_box(&self, bi: usize) -> bool {
        if self.turn_of(bi).is_some() && self.paint.unturned_drawn.get(bi).is_some() {
            return true;
        }
        let has_rect = self.paint.drawn.get(bi).is_some_and(|d| d[2] > 0.0 || d[3] > 0.0);
        if !has_rect {
            return false;
        }
        !self.paint.spatial.is_active()
            || self.paint.spatial.cur_sid_of(bi) != 0
            || self.paint.seen().get(bi).copied().unwrap_or(false)
    }

    fn queryable_text_field(
        &self,
        key: &str,
    ) -> Option<(usize, &crate::el::InputSpec, &crate::el::TextSpec, &crate::text::TextLayout)> {
        let i = self.live_named(None, key)?;
        if self.subtree_exiting(i) || self.subtree_unmounted(i) {
            return None;
        }
        if std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .any(|k| self.tree.node(k).is_secure())
        {
            return None;
        }
        let n = self.tree.node(i);
        let (inp, spec, laid) = (n.input.as_deref()?, n.text_spec()?, n.text_layout()?);
        if inp.edit.is_secure() || spec.redacted || inp.geometry.is_some() {
            return None;
        }
        Some((i, inp, spec, laid))
    }

    /// Wrap-aware caret box and visual-row byte bounds for model byte `byte` with `affinity` in
    /// the text field named `key` (focused or not), in unclipped window points after scrolling.
    ///
    /// Returns `None` when `key` is missing, exiting, unmounted, not a text field, secure, uses
    /// `El::text_geometry`, or has not been laid out yet.
    pub fn text_caret_geometry(
        &self,
        key: &str,
        byte: usize,
        affinity: crate::text::Affinity,
    ) -> Option<TextCaretGeometry> {
        let (i, inp, spec, laid) = self.queryable_text_field(key)?;
        let e = &inp.edit;
        let map = e.display_map_cow();
        let content = spec.display_str(Some(inp));
        let len = content.len();
        let model_byte = e.text.floor_char_boundary(byte.min(e.text.len()));
        let d = content.floor_char_boundary(map.model_to_display(model_byte).min(len));
        let rect = self.input_caret_rect_for(None, i, inp, spec, d, affinity)?;
        let flow = laid.view();
        let (ds, _) = flow.line_edge_with_affinity(d, affinity, false);
        let (de, _) = flow.line_edge_with_affinity(d, affinity, true);
        let row_start = map.display_to_model_start(ds.min(len)).min(e.text.len());
        let row_end = map.display_to_model_start(de.min(len)).min(e.text.len()).max(row_start);
        Some(TextCaretGeometry::from_parts(rect, row_start, row_end))
    }

    /// Unclipped window-point boxes `[x, y, w, h]` (one per visual row, in reading order, after
    /// scrolling) covering model byte `range` of the text field named `key`, focused or not.
    ///
    /// Returns an empty `Vec` for empty or reversed ranges, concealed-only ranges, missing or
    /// secure fields, or fields using `El::text_geometry`.
    pub fn text_range_rects(&self, key: &str, range: Range<usize>) -> Vec<[f32; 4]> {
        if range.start >= range.end {
            return Vec::new();
        }
        let Some((i, inp, spec, laid)) = self.queryable_text_field(key) else {
            return Vec::new();
        };
        let e = &inp.edit;
        let a = e.text.floor_char_boundary(range.start.min(e.text.len()));
        let b = e.text.floor_char_boundary(range.end.min(e.text.len()));
        if a >= b {
            return Vec::new();
        }
        let map = e.display_map_cow();
        let content = spec.display_str(Some(inp));
        let len = content.len();
        let da = content.floor_char_boundary(map.model_to_display(a).min(len));
        let db = content.floor_char_boundary(map.model_to_display_end(b).min(len));
        if da >= db {
            return Vec::new();
        }
        let s = self.env.scale;
        if !(s.is_finite() && s > 0.0) {
            return Vec::new();
        }
        let [ox, oy] = self.field_text_origin_in_tree(i, inp, spec, laid);
        laid.view()
            .range_boxes(da, db, true)
            .into_iter()
            .filter(|(bb, _)| bb.x1 > bb.x0 && bb.y1 > bb.y0)
            .map(|(bb, _)| [ox + bb.x0 / s, oy + bb.y0 / s, (bb.x1 - bb.x0) / s, (bb.y1 - bb.y0) / s])
            .collect()
    }
}
