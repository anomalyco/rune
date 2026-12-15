//! Subtree text hit-testing (`Runtime::text_at_in`, `Tx::text_at_in`) and edge-line column
//! hit-testing (`Runtime::text_offset_on_edge_line`, `Tx::text_offset_on_edge_line`).
use super::*;

/// A text element or text field matched by [`Runtime::text_at_in`] or
/// [`Tx::text_at_in`](crate::Tx::text_at_in), with its presented geometry and resolved UTF-8
/// byte offset.
#[derive(Clone, Debug, PartialEq)]
pub struct TextHit {
    path: String,
    key: Option<String>,
    rect: [f32; 4],
    local: [f32; 2],
    offset: usize,
}

impl TextHit {
    /// Its path in the element tree (as [`ElementInfo::path`]).
    pub fn path(&self) -> &str { &self.path }

    /// Its key ([`El::key`]), if it has one.
    pub fn key(&self) -> Option<&str> { self.key.as_deref() }

    /// Its drawn rect `[x, y, w, h]` in window points as of the last frame.
    pub fn rect(&self) -> [f32; 4] { self.rect }

    /// The queried point in this element's own layout points (from its top-left as drawn,
    /// divided by its drawn scale, following scrolling, [`El::scale`], and [`El::rotate`]).
    pub fn local(&self) -> [f32; 2] { self.local }

    /// The resolved UTF-8 byte offset inside the element's text (`TextEdit::text` for inputs,
    /// content string for read-only text).
    pub fn offset(&self) -> usize { self.offset }
}

impl RuntimeCore {
    fn is_text_hit_eligible(&self, i: usize) -> bool {
        let Some(n) = self.tree.nodes.get(i) else { return false };
        if self.subtree_exiting(i)
            || self.subtree_unmounted(i)
            || !self.allowed(i)
            || n.is_secure()
            || self.tree.node_is_secure(i)
            || self.paint.drawn.get(i).is_none()
            || !self.paint.inh_scratch.get(i).is_some_and(|h| h.opacity > 0.0)
        {
            return false;
        }
        if let Some(inp) = n.input.as_deref() {
            return !inp.edit.is_secure()
                && (inp.geometry.as_deref().is_some_and(|g| !g.is_empty())
                    || n.text_layout().is_some());
        }
        !n.selection_off()
            && n.text().is_some_and(|spec| {
                !spec.redacted
                    && !spec.has_text_path()
                    && (n.text_layout().is_some() || spec.positioned().is_some())
            })
    }

    fn hit_offset_at(&self, i: usize, x: f32, y: f32) -> Option<usize> {
        let n = self.tree.nodes.get(i)?;
        if let Some(inp) = n.input.as_deref() {
            return self.input_hit_at(i, &inp.edit, x, y, inp.single_line).map(|h| h.caret);
        }
        self.text_index_at(i, x, y)
    }

    fn text_hit_model_len(&self, i: usize) -> usize {
        let n = &self.tree.nodes[i];
        if let Some(inp) = n.input.as_deref() {
            return inp.edit.text.len();
        }
        n.text().map_or(0, |t| t.content.len())
    }

    fn build_text_hit(&self, i: usize, x: f32, y: f32, offset: usize) -> TextHit {
        let n = &self.tree.nodes[i];
        let rect = self.offset_xywh_for_presented(
            i,
            self.paint.drawn.get(i).copied().unwrap_or_else(|| self.target_rect_in_window(i)),
        );
        TextHit {
            path: n.path.to_string(),
            key: n.key.as_deref().map(str::to_owned),
            rect,
            local: self.to_local(i, x, y),
            offset,
        }
    }

    fn edge_win_mid_y(&self, i: usize, base_rect: [f32; 4], unturned_mid_y: f32) -> f32 {
        if let Some(t) = self.turn_of(i) {
            let s = self.env.scale;
            let cx = (base_rect[0] + base_rect[2]) * 0.5;
            let b = t.bbox([cx * s, unturned_mid_y * s, cx * s, unturned_mid_y * s]);
            let y = (b[1] + b[3]) * 0.5 / s;
            if y.is_finite() {
                return y;
            }
        }
        unturned_mid_y
    }

    /// Hit-tests window point `(x, y)` in points against live, drawn, non-secure text elements
    /// and text fields inside the subtree rooted at `within` (a key or key path).
    ///
    /// Checks direct hits in reverse paint order (`El::raise` / `El::paint_order` respected),
    /// skipping inert, exiting, unmounted, zero-opacity, secure, redacted, `El::text_path`, and
    /// `El::selection_enabled(false)` read-only text elements. When `nearest` is `true` and no
    /// eligible text contains `(x, y)`, falls back to the nearest visible (unclipped) text band
    /// in reading order. Returns `None` when `x` or `y` is non-finite or `within` is empty,
    /// missing, exiting, or unmounted.
    pub fn text_at_in(&self, within: &str, x: f32, y: f32, nearest: bool) -> Option<TextHit> {
        if !x.is_finite() || !y.is_finite() || within.is_empty() {
            return None;
        }
        let scope = self.live_named(None, within)?;
        let order = self.paint.layer_paint_order();
        let count = if order.is_empty() { self.tree.nodes.len() } else { order.len() };
        let at = |k: usize| if order.is_empty() { k } else { order[k] as usize };
        for i in (0..count).rev().map(at) {
            if self.tree.is_descendant(i, scope)
                && self.is_text_hit_eligible(i)
                && self.node_contains(i, x, y)
                && let Some(offset) = self.hit_offset_at(i, x, y)
            {
                return Some(self.build_text_hit(i, x, y, offset));
            }
        }
        if !nearest {
            return None;
        }
        let mut boxes: Vec<(usize, [f32; 4])> = (0..self.tree.nodes.len())
            .filter(|&j| self.tree.is_descendant(j, scope) && self.is_text_hit_eligible(j))
            .filter_map(|j| Some((j, self.shown_box(j)?)))
            .collect();
        if boxes.is_empty() {
            return None;
        }
        boxes.sort_unstable_by(|a, b| a.1[1].total_cmp(&b.1[1]).then_with(|| a.0.cmp(&b.0)));
        let bands = selection::selectable::group_bands(&boxes);
        if let Some(j) = selection::selectable::pick_band_text(&boxes, &bands, None, x, y) {
            let offset = self.hit_offset_at(j, x, y)?;
            return Some(self.build_text_hit(j, x, y, offset));
        }
        let first_in = |b: &(f32, f32, usize, usize)| boxes[b.2..b.3].iter().map(|t| t.0).min();
        let last_in = |b: &(f32, f32, usize, usize)| boxes[b.2..b.3].iter().map(|t| t.0).max();
        let above = bands.iter().rev().find(|b| b.1 <= y);
        let below = bands.iter().find(|b| b.0 > y);
        let (j, offset) = match (above, below) {
            (None, Some(b)) => (first_in(b)?, 0),
            (Some(a), None) => {
                let j = last_in(a)?;
                (j, self.text_hit_model_len(j))
            }
            (Some(a), Some(b)) => {
                if (y - a.1) <= (b.0 - y) {
                    let j = last_in(a)?;
                    (j, self.text_hit_model_len(j))
                } else {
                    (first_in(b)?, 0)
                }
            }
            (None, None) => return None,
        };
        Some(self.build_text_hit(j, x, y, offset))
    }

    /// Hit-tests window horizontal coordinate `x` (in points) on the first (`top == true`) or
    /// last (`top == false`) visual line of the mounted, non-exiting, non-secure text or text
    /// field named `key`, preserving `El::scale`, `El::rotate`, scroll offsets, and single-line
    /// horizontal scroll.
    ///
    /// Supports `El::text_geometry`, standard `TextLayout` (both editable inputs and read-only
    /// text), and `PositionedText`. Returns `None` when `x` is non-finite or `key` is empty,
    /// missing, exiting, unmounted, secure, redacted, or has no laid-out text.
    pub fn text_offset_on_edge_line(&self, key: &str, top: bool, x: f32) -> Option<usize> {
        if !x.is_finite() {
            return None;
        }
        let i = self.live_named(None, key)?;
        let n = &self.tree.nodes[i];
        if n.is_secure() || self.tree.node_is_secure(i) {
            return None;
        }
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.nodes.len();
        if valid && self.turn_of(i).is_some_and(Turn::is_singular) {
            return None;
        }
        let z = if valid {
            self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4)
        } else {
            1.0
        };
        let base_rect = if valid {
            if self.turn_of(i).is_some()
                && let Some(&(b, _)) = self.paint.unturned_drawn.get(i)
            {
                b
            } else {
                self.drawn_box(i)
            }
        } else {
            n.target
        };
        if let Some(inp) = n.input.as_deref()
            && let Some(g) = inp.geometry.as_deref().filter(|g| !g.is_empty())
        {
            let line = if top { g.first()? } else { g.last()? };
            if !line.rect[1].is_finite() || !line.rect[3].is_finite() {
                return None;
            }
            let local_mid_y = line.rect[1] + line.rect[3].max(0.0) * 0.5;
            let win_mid_y = self.edge_win_mid_y(i, base_rect, base_rect[1] + local_mid_y * z);
            let [gx, _] = self.input_geometry_point(i, x, win_mid_y)?;
            return selection::field_lines::hit_input_geometry(
                &inp.edit,
                std::slice::from_ref(line),
                gx,
                local_mid_y,
            )
            .map(|h| h.caret);
        }
        let spec = n.text()?;
        if spec.redacted || (n.input.is_none() && spec.has_text_path()) {
            return None;
        }
        let ins = self.tree.tables.node_inset(n);
        if let Some(pt) = spec.positioned() {
            let tf_base = selection::positioned::PositionedTransform::from_window_box(ins, pt, base_rect, z);
            let unturned_mid_y = pt
                .caret(if top { 0 } else { spec.content.len() })
                .map_or((base_rect[1] + base_rect[3]) * 0.5, |[_, cy, _, ch]| {
                    tf_base.oy + (cy + ch * 0.5) * tf_base.sy
                });
            let win_mid_y = self.edge_win_mid_y(i, base_rect, unturned_mid_y);
            let (rect, ux, uy) = if valid {
                self.unturned_box_and_point(i, x, win_mid_y)
            } else {
                (n.target, x, win_mid_y)
            };
            let tf = selection::positioned::PositionedTransform::from_window_box(ins, pt, rect, z);
            let [sx, _] = tf.to_source(ux, uy)?;
            return Some(pt.edge_line_hit(sx, top));
        }
        let flow = n.text_layout()?.view();
        let s = self.env.scale;
        let content = spec.display_str(n.input.as_deref());
        let drawn_len = n.elided.map_or(content.len(), |e| e.drawn_len(content.len()));
        let (edge_byte, edge_aff) = if top {
            (0, Affinity::Downstream)
        } else if content.is_empty() || content.ends_with('\n') {
            (drawn_len, Affinity::Downstream)
        } else {
            (drawn_len, Affinity::Upstream)
        };
        let (y0, y1) = flow.line_bounds(edge_byte, edge_aff);
        let mid_y_px = if y1 > y0 {
            (y0 + y1) * 0.5
        } else {
            y0 + spec.style.line_px() * s * 0.5
        };
        let mid_y_pt = mid_y_px / s;
        let [_, oy] = links::origin(ins, spec, flow, base_rect, s, z);
        let win_mid_y = self.edge_win_mid_y(i, base_rect, oy + mid_y_pt * z);
        if let Some(inp) = n.input.as_deref() {
            let [tx, _] = self.input_text_point(i, x, win_mid_y)?;
            return Some(selection::click::hit(&inp.edit, flow, tx, mid_y_pt, s, inp.single_line).caret);
        }
        let (rect, ux, _) = if valid {
            self.unturned_box_and_point(i, x, win_mid_y)
        } else {
            (n.target, x, win_mid_y)
        };
        let [ox, _] = links::origin(ins, spec, flow, rect, s, z);
        let at = flow.hit((ux - ox) * (s / z), mid_y_px).index;
        let byte = n.elided.map_or(at, |e| e.content(at)).min(spec.content.len());
        Some(spec.content.floor_char_boundary(byte))
    }
}

#[cfg(test)]
#[path = "text_hit_tests.rs"]
mod tests;
