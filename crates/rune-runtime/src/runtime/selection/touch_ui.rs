//! Touch text-selection UI bridge: caret/handle geometry (clipped to scroll viewports and the
//! window), handle grab/drag/release for focused text fields and `El::selectable` text (including
//! `El::selection_group`), and re-opening a text toolbar for the live selection.
//!
//! Each dragged handle stops short of the opposite end so a range selection never inverts or
//! collapses to empty; holding a handle at a viewport's top or bottom edge drives the runtime's
//! shared `edge_scroll` machine.
#![cfg_attr(not(any(target_os = "android", target_os = "ios", test)), allow(dead_code))]

#[doc(hidden)] pub mod cx_tx;
#[doc(hidden)] pub mod drag;

use super::*;
use super::selectable::virtual_selection::EndRef;
use crate::runtime::turn::Turn;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use cx_tx::{TouchHandleOp, touch_selection_moved};
#[doc(hidden)] pub use drag::HandleDrag;

pub use rune_el::runtime::touch_ui::{TouchHandleAnchor, TouchSelectionHandle, TouchSelectionKind, TouchSelectionSnapshot};
#[doc(hidden)] pub use rune_el::runtime::touch_ui::{Handle, HandleAnchor};


/// Effective `(start, end)` range for touch-selection UI on a focused field.
///
/// While an IME composition is open (such as Android's `setComposingRegion` over a tapped word),
/// `TextEdit::range()` holds the underlying span being replaced rather than the visible caret.
/// When the composition's cursor is collapsed (or omitted, meaning at the end of the preedit),
/// returns a collapsed range so callers report `FieldCaret` at `caret_index`. Returns `None` when
/// the input method selects a non-empty subrange of the composition.
fn field_touch_range(edit: &crate::edit::TextEdit) -> Option<(usize, usize)> {
    if !edit.focused {
        return None;
    }
    match edit.preedit() {
        Some((_, Some((ca, cb)))) if ca != cb => None,
        Some(_) => Some((0, 0)),
        None => Some(edit.range()),
    }
}

#[inline]
fn field_can_select_all(edit: &crate::edit::TextEdit) -> bool {
    !edit.text.is_empty() || edit.preedit().is_some_and(|(p, _)| !p.is_empty())
}

fn union_rect(acc: Option<[f32; 4]>, r: [f32; 4]) -> Option<[f32; 4]> {
    if r[2] <= r[0] || r[3] <= r[1] {
        return acc;
    }
    Some(match acc {
        None => r,
        Some(a) => [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])],
    })
}

fn scale_rect(r: [f32; 4], k: f32) -> [f32; 4] {
    [r[0] * k, r[1] * k, r[2] * k, r[3] * k]
}

/// Maps an unturned view-point caret segment `(x, top, h)` through `turn` into `[x, top, bottom]`,
/// preserving the exact transformed midpoint so `input_geometry_point` inverts it losslessly
/// (mirroring `field_lines::transform_caret_rect`).
fn turn_caret_segment(x: f32, top: f32, h: f32, turn: Option<Turn>, s: f32) -> Option<[f32; 3]> {
    let Some(t) = turn else { return Some([x, top, top + h]) };
    if t.is_singular() || !(s.is_finite() && s > 0.0) {
        return None;
    }
    let [h00, h01, h02, h10, h11, h12, h20, h21, h22] = t.hom;
    let map = |ux: f32, uy: f32| -> Option<[f32; 2]> {
        let (px, py) = (ux * s, uy * s);
        let w = h20 * px + h21 * py + h22;
        if !(w.is_finite() && w > 1e-6) {
            return None;
        }
        let (wx, wy) = (
            (h00 * px + h01 * py + h02) / (w * s),
            (h10 * px + h11 * py + h12) / (w * s),
        );
        (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
    };
    let [wx, wy] = map(x, top + h * 0.5)?;
    let [_, wy0] = map(x, top)?;
    let [_, wy1] = map(x, top + h)?;
    let out_h = (wy1 - wy0).abs().max(1.0);
    Some([wx, wy - out_h * 0.5, wy + out_h * 0.5])
}

impl RuntimeCore {
    /// Clipped handle anchors and toolbar content rect for the active field or selectable text,
    /// in window points (after zoom). Returns `None` when nothing has a touch-selectable caret or
    /// range.
    #[doc(hidden)] pub fn touch_selection_snapshot(&self) -> Option<TouchSelectionSnapshot> {
        if let Some(snap) = self.field_touch_selection_snapshot(true) {
            return Some(snap);
        }
        self.selectable_touch_selection_snapshot(true)
    }

    /// Like [`Self::touch_selection_snapshot`], omitting `content_rect` (always `[0.0; 4]`) so
    /// callers that only sync handle anchors skip full-range `range_boxes` walks.
    #[doc(hidden)] pub fn touch_selection_handles(&self) -> Option<TouchSelectionSnapshot> {
        if let Some(snap) = self.field_touch_selection_snapshot(false) {
            return Some(snap);
        }
        self.selectable_touch_selection_snapshot(false)
    }

    /// Returns `(kind, revision)` matching [`Self::touch_selection_snapshot`] without running
    /// caret or `range_boxes` queries for standard text layouts.
    #[doc(hidden)] pub fn touch_selection_kind_and_rev(&self) -> Option<(TouchSelectionKind, u64)> {
        if let Some(kind_rev) = self.field_touch_selection_kind_and_rev() {
            return Some(kind_rev);
        }
        self.selectable_touch_selection_kind_and_rev()
    }

    fn field_touch_selection_kind_and_rev(&self) -> Option<(TouchSelectionKind, u64)> {
        let i = self.focused_index()?;
        if self.subtree_exiting(i) || !self.allowed(i) || self.node_disabled(i) {
            return None;
        }
        let n = self.tree.node(i);
        let inp = n.input.as_deref()?;
        n.text_spec()?;
        let (a, b) = field_touch_range(&inp.edit)?;
        if a == b && self.is_node_read_only(i) {
            return None;
        }
        if inp.geometry.is_some() {
            return self.field_touch_selection_snapshot(false).map(|s| (s.kind, s.revision));
        }
        n.text_layout()?;
        let kind = if a == b {
            TouchSelectionKind::FieldCaret
        } else {
            TouchSelectionKind::FieldRange
        };
        Some((kind, self.edit.touch_selection_rev))
    }

    fn field_touch_selection_snapshot(&self, include_content_rect: bool) -> Option<TouchSelectionSnapshot> {
        let i = self.focused_index()?;
        if self.subtree_exiting(i) || !self.allowed(i) || self.node_disabled(i) {
            return None;
        }
        let n = self.tree.node(i);
        let (inp, spec) = (n.input.as_deref()?, n.text_spec()?);
        let (a, b) = field_touch_range(&inp.edit)?;
        let read_only = self.is_node_read_only(i);
        let secure = inp.edit.is_secure() || n.is_secure() || self.tree.node_is_secure(i);
        if a == b && read_only {
            return None;
        }
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.slot_cap();
        let rect = if valid { self.drawn_box(i) } else { self.node_target(i) };
        let z = if valid { self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4) } else { 1.0 };
        let clip = self.node_visible_clip(i, Some(rect));
        let zoom = self.host.zoom.k;
        if let Some(g) = inp.geometry.as_deref() {
            let (base_rect, turn) = if valid
                && let Some(t) = self.turn_of(i)
                && let Some(&(ub, _)) = self.paint.unturned_drawn.get(i)
            {
                (ub, Some(t))
            } else {
                (rect, None)
            };
            return self.geometry_field_touch_snapshot(
                g, inp, spec, (a, b), base_rect, z, turn, clip, zoom, read_only, secure,
                include_content_rect,
            );
        }
        let laid = n.text_layout()?;
        let s = self.env.scale;
        let flow = laid.view();
        let [mut ox, oy] = links::origin(self.node_inset(n), spec, flow, rect, s, z);
        if inp.single_line {
            ox -= self.edit.single_line_scroll(&n.path) * z;
        }
        let anchor_at = |byte: usize, affinity: crate::text::Affinity| -> HandleAnchor {
            let bb = flow.caret(byte, affinity, 0.0);
            let x = ox + (bb.x0 / s) * z;
            let top = oy + (bb.y0 / s) * z;
            let bottom = if bb.y1 > bb.y0 {
                oy + (bb.y1 / s) * z
            } else {
                top + spec.style.line_px() * z
            };
            let visible = Self::anchor_visible(x, top, bottom, clip);
            HandleAnchor { x: x * zoom, top: top * zoom, bottom: bottom * zoom, visible }
        };
        let can_select_all = field_can_select_all(&inp.edit);
        if a == b {
            let byte = caret_index(&inp.edit, spec.display_str(Some(inp)));
            let start = anchor_at(byte, inp.edit.affinity);
            let content_rect = if include_content_rect && start.visible {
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
        let content_rect = if include_content_rect {
            let mut content: Option<[f32; 4]> = None;
            if clip[0] < clip[2] && clip[1] < clip[3] {
                for (bb, _) in flow.range_boxes(da, db, true) {
                    let r = [
                        ox + (bb.x0 / s) * z,
                        oy + (bb.y0 / s) * z,
                        ox + (bb.x1 / s) * z,
                        oy + (bb.y1 / s) * z,
                    ];
                    content = union_rect(content, intersect(r, clip));
                }
            }
            content
                .map(|r| scale_rect(r, zoom))
                .unwrap_or_else(|| Self::handles_fallback_rect(start, Some(end)))
        } else {
            [0.0; 4]
        };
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

    #[allow(clippy::too_many_arguments)]
    fn geometry_field_touch_snapshot(
        &self,
        g: &[crate::el::TextGeometryLine],
        inp: &crate::el::InputSpec,
        spec: &crate::el::TextSpec,
        (a, b): (usize, usize),
        rect: [f32; 4],
        z: f32,
        turn: Option<Turn>,
        clip: [f32; 4],
        zoom: f32,
        read_only: bool,
        secure: bool,
        include_content_rect: bool,
    ) -> Option<TouchSelectionSnapshot> {
        use crate::el::TextGeometryLine;
        use crate::text::Affinity;

        let s = self.env.scale;
        if turn.is_some_and(|t| t.is_singular() || !(s.is_finite() && s > 0.0)) {
            return None;
        }
        let content = spec.display_str(Some(inp));
        let len = content.len();
        let line_h = spec.style.line_px();
        let to_anchor = |[gx, gy, gh]: [f32; 3]| -> HandleAnchor {
            let h = if gh > 0.0 { gh } else { line_h } * z;
            let Some([x, top, bottom]) =
                turn_caret_segment(rect[0] + gx * z, rect[1] + gy * z, h, turn, s)
            else {
                return HandleAnchor::hidden();
            };
            let visible = Self::anchor_visible(x, top, bottom, clip);
            HandleAnchor { x: x * zoom, top: top * zoom, bottom: bottom * zoom, visible }
        };
        let can_select_all = field_can_select_all(&inp.edit);
        if a == b {
            let byte = caret_index(&inp.edit, content).min(len);
            let c = TextGeometryLine::caret_with_affinity(g, content, byte, inp.edit.affinity)
                .map(|(_, c)| c)
                .or_else(|| TextGeometryLine::caret(g, content, byte))?;
            let start = to_anchor(c);
            let content_rect = if include_content_rect && start.visible {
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
        let (raw_a, raw_b) = inp.edit.display_selection_range(a, b);
        let (da, db) = (raw_a.min(raw_b).min(len), raw_a.max(raw_b).min(len));
        let start_c = TextGeometryLine::caret_with_affinity(g, content, da, Affinity::Downstream)
            .map(|(_, c)| c)
            .or_else(|| TextGeometryLine::caret(g, content, da))?;
        let end_c = if db > da {
            TextGeometryLine::caret_with_affinity(g, content, db, Affinity::Upstream)
                .map(|(_, c)| c)
                .or_else(|| TextGeometryLine::caret_end(g, content, db))?
        } else {
            start_c
        };
        let start = to_anchor(start_c);
        let end = to_anchor(end_c);
        let content_rect = if include_content_rect {
            let mut content_box: Option<[f32; 4]> = None;
            if da < db && clip[0] < clip[2] && clip[1] < clip[3] {
                for l in g {
                    let lo = da.max(l.range.start);
                    let hi = db.min(l.range.end);
                    if lo >= hi || l.range.start > l.range.end || l.range.end > len {
                        continue;
                    }
                    let one = std::slice::from_ref(l);
                    let (Some(a_c), Some(b_c)) = (
                        TextGeometryLine::caret(one, content, lo),
                        TextGeometryLine::caret_end(one, content, hi),
                    ) else {
                        continue;
                    };
                    let x0 = rect[0] + a_c[0].min(b_c[0]) * z;
                    let x1 = rect[0] + a_c[0].max(b_c[0]) * z;
                    let top = rect[1] + a_c[1] * z;
                    let bot = top + if a_c[2] > 0.0 { a_c[2] } else { line_h } * z;
                    if x1 <= x0 || bot <= top {
                        continue;
                    }
                    let r = match turn {
                        Some(t) => t.bbox([x0, top, x1, bot].map(|v| v * s)).map(|v| v / s),
                        None => [x0, top, x1, bot],
                    };
                    if r.iter().all(|v| v.is_finite()) {
                        content_box = union_rect(content_box, intersect(r, clip));
                    }
                }
            }
            content_box
                .map(|r| scale_rect(r, zoom))
                .unwrap_or_else(|| Self::handles_fallback_rect(start, Some(end)))
        } else {
            [0.0; 4]
        };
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

    fn selectable_touch_selection_kind_and_rev(&self) -> Option<(TouchSelectionKind, u64)> {
        if self.is_selection_ui_hidden() || self.pointer.touch_in_select_drag() {
            return None;
        }
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        let sel = self.edit.selectable.phase.selection()?;
        if h == f && sel.anchor == sel.focus {
            return None;
        }
        Some((TouchSelectionKind::SelectableRange, self.edit.touch_selection_rev))
    }

    fn selectable_touch_selection_snapshot(&self, include_content_rect: bool) -> Option<TouchSelectionSnapshot> {
        if self.is_selection_ui_hidden() || self.pointer.touch_in_select_drag() { return None; }
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        let sel = self.edit.selectable.phase.selection()?;
        let ((start_end, start_byte), (end_end, end_byte)) = if h == f {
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
        let start = self.selectable_end_anchor(start_end, start_byte, crate::text::Affinity::Downstream);
        let end = self.selectable_end_anchor(end_end, end_byte, crate::text::Affinity::Upstream);
        let content_rect = if include_content_rect {
            let zoom = self.host.zoom.k;
            let mut content: Option<[f32; 4]> = None;
            for (i, a, b) in self.selection_ranges() {
                let clip = self.node_visible_clip(i, None);
                if clip[0] >= clip[2] || clip[1] >= clip[3] {
                    continue;
                }
                self.for_each_selectable_box(i, a, b, |r| {
                    content = union_rect(content, intersect(r, clip));
                });
            }
            content
                .map(|r| scale_rect(r, zoom))
                .unwrap_or_else(|| Self::handles_fallback_rect(start, Some(end)))
        } else {
            [0.0; 4]
        };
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

    fn selectable_end_anchor(&self, end: EndRef, byte: usize, affinity: crate::text::Affinity) -> HandleAnchor {
        let EndRef::Mounted(i) = end else {
            return HandleAnchor::hidden();
        };
        if self.is_text_hidden(i) {
            return HandleAnchor::hidden();
        }
        let n = self.tree.node(i);
        let Some(spec) = n.text_spec() else {
            return HandleAnchor::hidden();
        };
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.slot_cap();
        if valid && self.paint.drawn.get(i).is_none_or(|d| d[2] <= 0.0 || d[3] <= 0.0) {
            return HandleAnchor::hidden();
        }
        let rect = if valid { self.drawn_box(i) } else { self.node_target(i) };
        let z = if valid { self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4) } else { 1.0 };
        let clip = self.node_visible_clip(i, None);
        let zoom = self.host.zoom.k;
        if let Some(pt) = spec.positioned() {
            let tf = super::positioned::PositionedTransform::from_window_box(self.node_inset(n), pt, rect, z);
            let Some(c) = pt.caret(byte.min(pt.len())) else {
                return HandleAnchor::hidden();
            };
            let x = tf.ox + c[0] * tf.sx;
            let top = tf.oy + c[1] * tf.sy;
            let bottom = top + (c[3] * tf.sy).max(1.0);
            let visible = Self::anchor_visible(x, top, bottom, clip);
            return HandleAnchor { x: x * zoom, top: top * zoom, bottom: bottom * zoom, visible };
        }
        let Some(laid) = n.text_layout() else {
            return HandleAnchor::hidden();
        };
        let flow = laid.view();
        let s = self.env.scale;
        let [ox, oy] = links::origin(self.node_inset(n), spec, flow, rect, s, z);
        let clamped = byte.min(spec.display_str(n.input.as_deref()).len());
        let drawn_byte = n.elided.map_or(clamped, |e| e.range(clamped, clamped).0);
        let bb = flow.caret(drawn_byte, affinity, 0.0);
        let x = ox + (bb.x0 / s) * z;
        let top = oy + (bb.y0 / s) * z;
        let bottom = if bb.y1 > bb.y0 {
            oy + (bb.y1 / s) * z
        } else {
            top + spec.style.line_px() * z
        };
        let visible = Self::anchor_visible(x, top, bottom, clip);
        HandleAnchor { x: x * zoom, top: top * zoom, bottom: bottom * zoom, visible }
    }

    fn for_each_selectable_box(&self, i: usize, a: usize, b: usize, mut f: impl FnMut([f32; 4])) {
        let n = self.tree.node(i);
        let Some(spec) = n.text_spec() else { return };
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.slot_cap();
        let rect = if valid { self.drawn_box(i) } else { self.node_target(i) };
        let z = if valid { self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4) } else { 1.0 };
        if let Some(pt) = spec.positioned() {
            let len = pt.len();
            let (a, b) = (a.min(len), b.min(len));
            if a >= b { return; }
            let tf = super::positioned::PositionedTransform::from_window_box(self.node_inset(n), pt, rect, z);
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
        if a >= b { return; }
        let (a, b) = n.elided.map_or((a, b), |e| e.range(a, b));
        let s = self.env.scale;
        let [ox, oy] = links::origin(self.node_inset(n), spec, flow, rect, s, z);
        for (bb, _) in flow.range_boxes(a, b, true) {
            f([
                ox + (bb.x0 / s) * z,
                oy + (bb.y0 / s) * z,
                ox + (bb.x1 / s) * z,
                oy + (bb.y1 / s) * z,
            ]);
        }
    }

    #[doc(hidden)] pub fn node_visible_clip(&self, i: usize, extra: Option<[f32; 4]>) -> [f32; 4] {
        let viewport = [0.0, 0.0, self.viewport.0, self.viewport.1];
        let mut clip = if self.tree.built && self.paint.inh_scratch.len() == self.tree.slot_cap() {
            intersect(self.presented_clip_for(i, self.screen_clip_of_parent(Some(i)).map(|v| v / self.env.scale), true), viewport)
        } else {
            viewport
        };
        if let Some(r) = extra {
            clip = intersect(clip, r);
        }
        clip
    }

    #[inline]
    fn anchor_visible(x: f32, top: f32, bottom: f32, clip: [f32; 4]) -> bool {
        clip[0] < clip[2]
            && clip[1] < clip[3]
            && x >= clip[0] - 1.0
            && x <= clip[2] + 1.0
            && bottom > clip[1] + 1.0
            && top < clip[3] - 1.0
    }

    fn handles_fallback_rect(start: HandleAnchor, end: Option<HandleAnchor>) -> [f32; 4] {
        let mut acc: Option<[f32; 4]> = None;
        for h in [Some(start), end].into_iter().flatten() {
            if h.visible {
                acc = Some(match acc {
                    None => [h.x, h.top, h.x, h.bottom],
                    Some(a) => [a[0].min(h.x), a[1].min(h.top), a[2].max(h.x), a[3].max(h.bottom)],
                });
            }
        }
        acc.unwrap_or([0.0; 4])
    }

    /// Visible clipped bounding box `[x, y, w, h]` of the active `El::selectable` selection in
    /// logical view points, falling back to `[fallback.0, fallback.1, 0.0, 0.0]` when no
    /// selection range is visible.
    #[doc(hidden)] pub fn selection_anchor_rect(&self, fallback: (f32, f32)) -> [f32; 4] {
        let mut content: Option<[f32; 4]> = None;
        for (i, a, b) in self.selection_ranges() {
            let clip = self.node_visible_clip(i, None);
            self.for_each_selectable_box(i, a, b, |r| {
                content = union_rect(content, intersect(r, clip));
            });
        }
        match content {
            Some([x0, y0, x1, y1]) if x1 > x0 && y1 > y0 => [x0, y0, x1 - x0, y1 - y0],
            _ => [fallback.0, fallback.1, 0.0, 0.0],
        }
    }

    /// Queues a fresh native text menu (`text_menu: true`) for the currently focused field or
    /// non-empty `El::selectable` selection without moving the caret or selection. Used when
    /// reopening the Android floating `ActionMode` or iOS edit menu after a handle drag, Select
    /// All, or tapping the caret handle.
    #[doc(hidden)] pub fn open_selection_text_menu(&mut self, app: &mut dyn AppDriver) -> bool {
        let rect = self.selection_anchor_rect((0.0, 0.0));
        let anchor = if rect[2] > 0.0 || rect[3] > 0.0 {
            (rect[0], rect[1])
        } else {
            (0.0, 0.0)
        };
        self.open_selection_text_menu_at(app, anchor)
    }

    /// Like [`Self::open_selection_text_menu`], anchoring the queued pop-up at view point `anchor`
    /// (used by web touch selection handles so the Copy/field menu opens beside the selection).
    #[doc(hidden)] pub fn open_selection_text_menu_at(&mut self, app: &mut dyn AppDriver, anchor: (f32, f32)) -> bool {
        if self.front_is_text_menu() {
            // Can't fail: a front menu is open (no `NotOpen`) and a cancel picks no item.
            self.resolve_popup(app, None).ok();
        } else {
            self.dismiss_front_text_menu();
        }
        if let Some(i) = self.focused_index()
            && !self.subtree_exiting(i)
            && !self.node_disabled(i)
            && let Some(access) = self.tree.node(i).input.as_deref().and_then(|inp| inp.access.clone())
        {
            let preedit_state = match access(app.states()) {
                Some(e) => match e.preedit() {
                    None => Some(None),
                    Some((_, Some((ca, cb)))) if ca != cb => None,
                    Some((p, cur)) => {
                        let start = e.range().0;
                        let p_len = p.len();
                        let ca = cur.map_or(p_len, |(c, _)| p.floor_char_boundary(c.min(p_len)));
                        Some(Some((start, p_len, ca)))
                    }
                },
                None => None,
            };
            if let Some(preedit_caret) = preedit_state {
                if self.tree.node(i).input.as_deref().is_some_and(|inp| inp.field_menu_disabled) {
                    return false;
                }
                if let Some((start, p_len, ca)) = preedit_caret {
                    let mut one = self.transaction(app);
                    one.commit = one.commit.instant();
                    self.finish_ime_before_edit(app, &mut one);
                    self.latch_requests(app, &mut one);
                    crate::runtime::merge(&mut self.frame.pending, one);
                    let Some(e) = access(app.states()) else {
                        return false;
                    };
                    if e.preedit().is_some() {
                        return false;
                    }
                    if ca < p_len && e.anchor == e.focus && e.focus == start + p_len {
                        let at = e.text.floor_char_boundary(start + ca);
                        e.set_caret(at);
                    }
                    self.commit.dirty = true;
                }
                let path = self.tree.node(i).path.clone();
                let Some((menu, field)) = self.build_field_menu(app, i, path.to_string(), anchor, None) else {
                    return false;
                };
                self.host.popups.push_back(crate::popup_menu::Request {
                    menu,
                    anchor: crate::PopupAnchor::Point(anchor.0, anchor.1),
                    on_pick: Box::new(|_, _, _| {}),
                    field: Some(Box::new(field)),
                    text_menu: true,
                });
                return true;
            }
        }
        if self.copy_content(app).is_none() {
            return false;
        }
        matches!(
            self.queue_selection_copy_menu(app, None, anchor.0, anchor.1),
            menu::SelectionMenuOutcome::Queued
        )
    }
}
