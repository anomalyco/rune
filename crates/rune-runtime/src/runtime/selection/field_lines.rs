//! A text field's visual lines in window points (`Runtime::text_line`, `Tx::text_line`), so an
//! app can align a gutter, per-line notes or rules with the field's own lines.
use super::*;

pub use rune_el::runtime::field_lines::{TextCaretGeometry, TextLine};


/// Whether the visual line starting at display byte `start` begins a model line. A line that
/// starts inside a drawn replacement (a pill, or the IME preedit) continues the one above, so
/// the visual lines a replacement covers read as one line and model line starts strictly
/// increase. So does the line that starts right after an insertion (a preedit over a collapsed
/// caret): its model byte is the same one the insertion began at.
fn heads(map: &crate::edit::DisplayMap, start: usize) -> bool {
    !map.spans().iter().any(|span| {
        (span.display.start < start && start < span.display.end)
            || (span.model.is_empty() && span.display.start < start && start == span.display.end)
    })
}

/// The first display byte of the visual line above (`!down`) or below (`down`) the one
/// starting at display byte `start`.
fn step(flow: TextFlow<'_>, len: usize, start: usize, down: bool) -> Option<usize> {
    if !down && start == 0 { return None; }
    let (b, _) = flow.move_line(start, down, None)?;
    let b = flow.line_edge(b.min(len), false).min(len);
    (if down { b > start } else { b < start }).then_some(b)
}

/// Maps an unturned window-point caret line `[x, y, w, h]` through `turn` (preserving the exact
/// rotated horizontal midpoint `x` so `text_offset_on_edge_line` inverts it losslessly).
fn transform_caret_rect(rect: [f32; 4], turn: Option<Turn>, s: f32) -> Option<[f32; 4]> {
    let Some(t) = turn else { return Some(rect) };
    if t.is_singular() || !(s.is_finite() && s > 0.0) { return None; }
    let [h00, h01, h02, h10, h11, h12, h20, h21, h22] = t.hom;
    let map = |x: f32, y: f32| -> Option<[f32; 2]> {
        let (px, py) = (x * s, y * s);
        let w = h20 * px + h21 * py + h22;
        if !(w.is_finite() && w > 1e-6) { return None; }
        let (wx, wy) = ((h00 * px + h01 * py + h02) / (w * s), (h10 * px + h11 * py + h12) / (w * s));
        (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
    };
    let [ux, uy, w_pt, h_pt] = rect;
    let [wx, wy] = map(ux, uy + h_pt * 0.5)?;
    let [_, wy0] = map(ux, uy)?;
    let [_, wy1] = map(ux, uy + h_pt)?;
    let out_h = (wy1 - wy0).abs().max(1.0);
    Some([wx, wy - out_h * 0.5, w_pt, out_h])
}

impl RuntimeCore {
    /// Caret line `[x, y, w, h]` in window points for text field `i` at `display_caret` /
    /// `affinity` (focused or not, including non-empty selections), applying presented scale and
    /// rotation transforms when present.
    pub(super) fn input_caret_rect_for(
        &self, nodes: Option<&[Node]>, i: usize, inp: &crate::el::InputSpec,
        spec: &crate::el::TextSpec, display_caret: usize, affinity: crate::text::Affinity,
    ) -> Option<[f32; 4]> {
        self.input_caret_rect_with(nodes, i, inp, spec, display_caret, affinity, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn input_caret_rect_with(
        &self, nodes: Option<&[Node]>, i: usize, inp: &crate::el::InputSpec,
        spec: &crate::el::TextSpec, display_caret: usize, affinity: crate::text::Affinity,
        prefer_drawn: bool,
    ) -> Option<[f32; 4]> {
        let style = inp.caret_style;
        let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
        let half = crate::runtime::paint::state::caret_center_offset_px(style, width_pt);
        let s = self.env.scale;
        let applied = nodes.is_none() && self.tree.built && self.paint.drawn.len() == self.tree.slot_cap();
        let turn = applied.then(|| self.turn_of(i)).flatten();
        let z = if applied {
            self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4)
        } else {
            1.0
        };
        let drawn_box = applied
            .then(|| {
                if turn.is_some()
                    && let Some(&(b, _)) = self.paint.unturned_drawn.get(i)
                {
                    Some(b)
                } else {
                    self.paint
                        .drawn
                        .get(i)
                        .copied()
                        .filter(|r| r[2] > 0.0 || r[3] > 0.0)
                        .map(|r| {
                            let r = self.offset_xywh_for_presented(i, r);
                            [r[0], r[1], r[0] + r[2], r[1] + r[3]]
                        })
                }
            })
            .flatten();
        if let Some(g) = inp.geometry.as_deref() {
            let content = spec.display_str(Some(inp));
            let [x, y, h] = crate::el::TextGeometryLine::caret_with_affinity(g, content, display_caret, affinity)
                .map(|(_, c)| c)
                .or_else(|| crate::el::TextGeometryLine::caret(g, content, display_caret))?;
            let lx = if half > 0.0 { (x - half).max(0.0) } else { x };
            if let Some(b) = drawn_box {
                return transform_caret_rect([b[0] + lx * z, b[1] + y * z, width_pt, h * z], turn, s);
            }
            let win = self.anchor_window_bounds(false);
            let (t, dy) = nodes.map_or_else(
                || (self.anchored_target_tree(i, win), self.stack_row_dy_in_tree(i)),
                |ns| (sticky::anchored_target(ns, self.geom(), &self.scroll.scrolls, &self.commit.virtuals, i, self.viewport, win), self.stack_row_dy(ns, i)),
            );
            return Some([t[0] + lx, t[1] + dy + y, width_pt, h]);
        }
        let n = nodes.map_or_else(|| self.tree.node(i), |ns| &ns[i]);
        let laid = n.text_layout()?;
        let redacted = spec.redacted || nodes.map_or_else(|| self.tree.node_is_secure(i), |ns| types::TreeState::node_is_secure_in(ns, i));
        let bb = self.edit.single_line_caret_box(&self.text, laid, inp, redacted, display_caret, affinity, width_pt * s);
        let h = if bb.y1 > bb.y0 { (bb.y1 - bb.y0) / s } else { spec.style.line_px() };
        let lx = if half > 0.0 { (bb.x0 / s - half).max(0.0) } else { bb.x0 / s };
        if let Some(b) = drawn_box && (prefer_drawn || turn.is_some() || (z - 1.0).abs() > 1e-5) {
            let flow = laid.view();
            let ins = self.node_inset(n);
            let [mut ox, oy] = links::origin(ins, spec, flow, b, s, z);
            if inp.single_line && (laid.single().is_some() || laid.custom().is_some()) {
                let prev = self.edit.single_line_scroll(&n.path);
                if inp.edit.focused {
                    let cw = (b[2] - b[0] - (ins[0] + ins[2]) * z).max(0.0);
                    ox -= single_line_offset(prev, inp, spec.display_str(Some(inp)), laid, redacted, &self.text, &self.edit, s, (cw / z) * s) * z / s;
                } else if self.input_shows_selection(i) {
                    ox -= prev * z;
                }
            }
            return transform_caret_rect([ox + lx * z, oy + (bb.y0 / s) * z, width_pt, h * z], turn, s);
        }
        let [x, y] = self.field_text_origin_opt(nodes, i, inp, spec, laid);
        Some([x + lx, y + bb.y0 / s, width_pt, h])
    }

    /// The visual line holding byte `byte` of the text field named `key` (a key or key path, as
    /// [`Runtime::find`] resolves it), focused or not, from the last layout. `None` when `key`
    /// is missing, exiting, not a text field, or secure. While an IME composes, the visual lines
    /// the composition covers read as one line.
    pub fn text_line(&self, key: &str, byte: usize) -> Option<TextLine> {
        let i = self.live_named(None, key)?;
        let n = self.tree.node(i);
        if n.is_secure() { return None; }
        let (inp, spec, laid) = (n.input.as_deref()?, n.text_spec()?, n.text_layout()?);
        let e = &inp.edit;
        // The drawn text's own map: concealed ranges, replacement pills and any IME preedit sit
        // between the model bytes the caller passes and the visual lines the layout holds.
        let map = e.display_map_cow();
        let flow = laid.view();
        let s = self.env.scale;
        let content = spec.display_str(Some(inp));
        let len = content.len();
        let d = map.model_to_display(byte.min(e.text.len())).min(len);
        let mut start = flow.line_edge(content.floor_char_boundary(d), false).min(len);
        while !heads(&map, start) && let Some(up) = step(flow, len, start, false) {
            start = up;
        }
        let mut last = start;
        let next = loop {
            match step(flow, len, last, true) {
                Some(b) if heads(&map, b) => break Some(b),
                Some(b) => last = b,
                None => break None,
            }
        };
        let mut prev = step(flow, len, start, false);
        while let Some(p) = prev.filter(|&p| !heads(&map, p)) {
            prev = step(flow, len, p, false);
        }
        let [x, y] = self.field_text_origin_in_tree(i, inp, spec, laid);
        let line_px = spec.style.line_px();
        let (top_y0, _) = flow.line_bounds(start, crate::text::Affinity::Downstream);
        let (bot_y0, bot_y1) = flow.line_bounds(last, crate::text::Affinity::Downstream);
        let y0 = top_y0 / s;
        let y1 = if bot_y1 > bot_y0 { bot_y1 / s } else { bot_y0 / s + line_px };
        // Line starts take a display boundary's leading model byte, so a concealed range at the
        // line's start reports the line's own first byte and not the bytes it hides.
        let model = |d: usize| map.display_to_model_start(d).min(e.text.len());
        Some(TextLine::from_parts([x, y + y0, text_width(flow.full_width()) / s, (y1 - y0).max(0.0)], model(start), prev.map(model), next.map(model)))
    }

    fn input_caret_display_index(
        inp: &crate::el::InputSpec,
        spec: &crate::el::TextSpec,
        live: Option<&crate::edit::TextEdit>,
    ) -> (usize, crate::text::Affinity) {
        let e = live.unwrap_or(&*inp.edit);
        let content = spec.display_str(Some(inp));
        let raw = if let Some(live) = live {
            if live.text == inp.edit.text && live.preedit() == inp.edit.preedit() {
                if live.preedit().is_some() {
                    caret_index(&inp.edit, content)
                } else {
                    let focus = inp.edit.text.floor_char_boundary(live.focus.min(inp.edit.text.len()));
                    inp.edit.display_index(focus).min(content.len())
                }
            } else {
                caret_index(live, content)
            }
        } else {
            caret_index(&inp.edit, content)
        };
        (content.floor_char_boundary(raw), e.affinity)
    }

    fn node_input_visual(
        &self,
        i: usize,
        live: Option<&crate::edit::TextEdit>,
    ) -> Option<crate::el::InputVisualSnapshot> {
        if self.subtree_exiting(i) || self.subtree_unmounted(i) {
            return None;
        }
        if std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .any(|k| self.tree.node(k).is_secure())
        {
            return None;
        }
        let n = self.tree.node(i);
        let (inp, spec) = (n.input.as_deref()?, n.text_spec()?);
        if live.is_some_and(crate::edit::TextEdit::is_secure) {
            return None;
        }
        let (caret, affinity) = Self::input_caret_display_index(inp, spec, live);
        let source = if let Some(g) = inp.geometry.as_deref() {
            let (line, total) = crate::el::TextGeometryLine::visual_line(g, spec.display_str(Some(inp)), caret, affinity)?;
            crate::el::InputVisualSource::Computed(line, total)
        } else {
            crate::el::InputVisualSource::Layout(std::rc::Rc::new(n.text_layout().cloned()?))
        };
        let caret_rect = self.input_caret_rect_with(None, i, inp, spec, caret, affinity, true);
        Some(crate::el::InputVisualSnapshot {
            path: n.path.to_string(),
            key: n.key.as_deref().map(str::to_owned),
            source,
            caret,
            affinity,
            caret_rect,
        })
    }

    /// Snapshot of the currently focused mounted non-secure text field for synchronous
    /// `Tx::input_visual_line`, `Tx::input_at_visual_edge`, and `Tx::input_caret` queries during
    /// key dispatch.
    #[doc(hidden)] pub fn focused_input_visual_for(
        &self,
        live: Option<&crate::edit::TextEdit>,
    ) -> Option<std::rc::Rc<crate::el::InputVisualSnapshot>> {
        let i = self.focused_index()?;
        self.node_input_visual(i, live).map(std::rc::Rc::new)
    }

    /// 0-based visual line `(line, total)` holding the caret of the text field named `key`
    /// (focused or not), accounting for soft wrapping, explicit newlines, IME preedit, and
    /// [`Affinity`](crate::text::Affinity). Returns `None` when `key` is empty, missing,
    /// exiting, unmounted, not a text field, secure, or not yet laid out.
    pub fn input_visual_line(&self, key: &str) -> Option<(usize, usize)> {
        let i = self.live_named(None, key)?;
        Some(self.node_input_visual(i, None)?.visual_line())
    }

    /// Whether the caret of the text field named `key` (focused or not) sits on its first (`top`)
    /// or last (`!top`) visual line. Returns `None` whenever [`Self::input_visual_line`] returns
    /// `None`.
    pub fn input_at_visual_edge(&self, key: &str, top: bool) -> Option<bool> {
        let i = self.live_named(None, key)?;
        Some(self.node_input_visual(i, None)?.at_visual_edge(top))
    }

    /// Caret line `[x, y, w, h]` in window points of the text field named `key` (focused or not,
    /// including non-empty selections at the active focus byte), matching [`Cx::caret`](crate::Cx::caret).
    /// Returns `None` when `key` is empty, missing, exiting, unmounted, not a text field, secure,
    /// or not yet laid out.
    pub fn input_caret(&self, key: &str) -> Option<[f32; 4]> {
        let i = self.live_named(None, key)?;
        self.node_input_visual(i, None)?.caret_rect
    }
}

/// One laid-out visual run of the currently focused non-secure `text_input`, with per-character
/// boxes in window points (after scroll and zoom). Used by iOS `UITextInput` geometry queries
/// (`firstRectForRange:`, `caretRectForPosition:`, `selectionRectsForRange:`,
/// `closestPositionToPoint:`, `characterRangeAtPoint:`).
#[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct FieldLine {
    /// Byte range in the focused field's drawn text covered by this visual run.
    #[doc(hidden)] pub range: std::ops::Range<usize>,
    /// Visual run box `[x, y, w, h]` in window points.
    #[doc(hidden)] pub rect: [f32; 4],
    /// UTF-8 byte lengths of each cluster covering `range` in logical order.
    #[doc(hidden)] pub lengths: Vec<u8>,
    /// Visual left x-offset of each cluster relative to `rect[0]` in window points.
    #[doc(hidden)] pub positions: Vec<f32>,
    /// Visual width of each cluster in window points.
    #[doc(hidden)] pub widths: Vec<f32>,
    /// Whether this run flows right-to-left.
    #[doc(hidden)] pub rtl: bool,
    /// True when this run continues the same visual line as the previous `FieldLine`.
    #[doc(hidden)] pub continues_line: bool,
}

/// Reuses `vec`'s buffer when it holds exactly `n` elements with no spare capacity; otherwise
/// copies only the first `n` elements into a tight `Vec` so retained snapshots keep no slack.
#[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
#[inline]
fn take_exact_prefix<T: Copy>(vec: Vec<T>, n: usize) -> Vec<T> {
    if vec.len() == n && vec.capacity() == n { vec } else { vec[..n].to_vec() }
}

#[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub fn field_line_from_run(run: crate::runtime::semantic::Line, zoom: f32) -> FieldLine {
    let rect = [
        run.rect[0] * zoom,
        run.rect[1] * zoom,
        run.rect[2] * zoom,
        run.rect[3] * zoom,
    ];
    let to_vis_left = |pos: f32, w: f32| -> f32 {
        let local = if run.rtl {
            (run.rect[2] - pos - w).max(0.0)
        } else {
            pos
        };
        local * zoom
    };

    if let Some(raw_offsets) = run.raw_offsets {
        // Normalize replaced-label runs back to raw drawn-text byte spans so every entry's
        // length sums to `run.range.len()`.
        let cap = run.lengths.len();
        let mut lengths = Vec::with_capacity(cap);
        let mut positions = Vec::with_capacity(cap);
        let mut widths = Vec::with_capacity(cap);
        let mut i = 0usize;
        while i < run.lengths.len() {
            let start_byte = raw_offsets.get(i).copied().unwrap_or(run.range.start);
            let mut j = i + 1;
            while j < run.lengths.len() && raw_offsets.get(j).copied() == Some(start_byte) {
                j += 1;
            }
            let end_byte = raw_offsets.get(j).copied().unwrap_or(run.range.end);
            let mut left = f32::INFINITY;
            let mut right = f32::NEG_INFINITY;
            for k in i..j {
                let vl = to_vis_left(run.positions[k], run.widths[k]);
                let vw = (run.widths[k] * zoom).max(0.0);
                left = left.min(vl);
                right = right.max(vl + vw);
            }
            if !left.is_finite() {
                left = 0.0;
                right = 0.0;
            }
            let mut cur = start_byte;
            let mut first = true;
            while cur < end_byte {
                let step = (end_byte - cur).min(255);
                lengths.push(step as u8);
                if first {
                    positions.push(left);
                    widths.push((right - left).max(0.0));
                    first = false;
                } else {
                    positions.push(right);
                    widths.push(0.0);
                }
                cur += step;
            }
            i = j;
        }
        return FieldLine {
            range: run.range,
            rect,
            lengths,
            positions,
            widths,
            rtl: run.rtl,
            continues_line: run.continues_line,
        };
    }

    let n = run.lengths.len().min(run.positions.len()).min(run.widths.len());
    let lengths = take_exact_prefix(run.lengths, n);
    let mut positions = take_exact_prefix(run.positions, n);
    let mut widths = take_exact_prefix(run.widths, n);
    for (pos, w) in positions.iter_mut().zip(widths.iter_mut()) {
        // Mirror RTL using the original unscaled, unclamped width before scaling and clamping `w`.
        let orig_w = *w;
        *pos = to_vis_left(*pos, orig_w);
        *w = (orig_w * zoom).max(0.0);
    }
    FieldLine {
        range: run.range,
        rect,
        lengths,
        positions,
        widths,
        rtl: run.rtl,
        continues_line: run.continues_line,
    }
}

impl RuntimeCore {
    /// Per-character visual lines of the currently focused non-secure `text_input`, in window
    /// points (after scrolling and zoom). Returns `None` when no field is focused or when the
    /// focused field is exiting, disabled, secure, or not yet laid out.
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn focused_field_lines(&self) -> Option<Vec<FieldLine>> {
        let i = self.focused_index()?;
        if self.subtree_exiting(i) || self.node_disabled(i) {
            return None;
        }
        let n = self.tree.node(i);
        if n.is_secure() {
            return None;
        }
        let (inp, spec) = (n.input.as_deref()?, n.text_spec()?);
        if !inp.edit.focused || inp.edit.is_secure() {
            return None;
        }
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.slot_cap();
        let rect = if valid { self.drawn_box(i) } else { self.node_target(i) };
        let z = if valid {
            self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4)
        } else {
            1.0
        };
        let zoom = self.host.zoom.k;
        let content = spec.display_str(Some(inp));
        if let Some(g) = inp.geometry.as_deref() {
            let runs = crate::runtime::semantic::hooks::text_geometry_lines(g, content, [rect[0], rect[1]], z);
            return Some(runs.into_iter().map(|r| field_line_from_run(r, zoom)).collect());
        }
        let laid = n.text_layout()?;
        let flow = laid.view();
        let s = self.env.scale;
        let [mut ox, oy] = links::origin(self.node_inset(n), spec, flow, rect, s, z);
        if inp.single_line {
            ox -= self.edit.single_line_scroll(&n.path) * z;
        }
        let runs = crate::runtime::semantic::hooks::text_lines(flow, content, &spec.cold.pills, s / z, [ox, oy]);
        let mut out: Vec<FieldLine> = runs.into_iter().map(|r| field_line_from_run(r, zoom)).collect();
        // When text ends with a newline, append a trailing empty line at `content.len()` so
        // caret/hit queries on the blank line below the break land on the right row.
        if content.ends_with('\n') && out.last().is_none_or(|l| !l.range.is_empty()) {
            let end = content.len();
            let bb = flow.caret(end, crate::text::Affinity::Downstream, 0.0);
            let x = (ox + (bb.x0 / s) * z) * zoom;
            let y = (oy + (bb.y0 / s) * z) * zoom;
            let h = if bb.y1 > bb.y0 {
                ((bb.y1 - bb.y0) / s) * z * zoom
            } else {
                spec.style.line_px() * z * zoom
            };
            out.push(FieldLine {
                range: end..end,
                rect: [x, y, 0.0, h],
                lengths: Vec::new(),
                positions: Vec::new(),
                widths: Vec::new(),
                rtl: false,
                continues_line: false,
            });
        }
        Some(out)
    }

    /// Window point `(x, y)` in field-local logical points from node `i`'s top-left, matching
    /// [`crate::el::TextGeometryLine`] coordinates.
    #[doc(hidden)] pub fn input_geometry_point(&self, i: usize, x: f32, y: f32) -> Option<[f32; 2]> {
        let _ = self.tree.get_node(i)?;
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.slot_cap();
        let (rect, ux, uy) = if valid { self.unturned_box_and_point(i, x, y) } else { (self.node_target(i), x, y) };
        let z = if valid { self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4) } else { 1.0 };
        Some([(ux - rect[0]) / z, (uy - rect[1]) / z])
    }

    /// Hit-tests window point `(x, y)` against text field `i`, preferring explicit
    /// `El::text_geometry` over `TextLayout`.
    #[doc(hidden)] pub fn input_hit_at(
        &self,
        i: usize,
        edit: &crate::edit::TextEdit,
        x: f32,
        y: f32,
        single: bool,
    ) -> Option<super::click::Hit> {
        let n = self.tree.get_node(i)?;
        let g = n.input.as_deref().and_then(|inp| inp.geometry.as_deref());
        resolve_input_hit(
            edit,
            g.zip(self.input_geometry_point(i, x, y)),
            n.text_layout().zip(self.input_text_point(i, x, y)),
            self.env.scale,
            single,
        )
    }
}

/// Hit-tests field-local logical point `(gx, gy)` against app-supplied
/// [`crate::el::TextGeometryLine`]s, returning `(display_byte, affinity, before_cluster_byte)`.
#[doc(hidden)] pub fn geometry_hit(
    lines: &[crate::el::TextGeometryLine],
    content: &str,
    gx: f32,
    gy: f32,
) -> Option<(usize, crate::text::Affinity, Option<usize>)> {
    if lines.is_empty() || !gx.is_finite() || !gy.is_finite() {
        return None;
    }
    let mut best_line: Option<&crate::el::TextGeometryLine> = None;
    let mut best_dy = f32::INFINITY;
    for l in lines {
        if !l.rect[1].is_finite() || !l.rect[3].is_finite() {
            continue;
        }
        let top = l.rect[1];
        let bot = top + l.rect[3].max(0.0);
        let dy = if gy < top { top - gy } else if gy > bot { gy - bot } else { 0.0 };
        if dy < best_dy {
            best_dy = dy;
            best_line = Some(l);
        }
    }
    let line = best_line?;
    if line.range.start > line.range.end
        || line.range.end > content.len()
        || !content.is_char_boundary(line.range.start)
        || !content.is_char_boundary(line.range.end)
        || line.carets.is_empty()
    {
        return None;
    }
    let slice = &content[line.range.clone()];
    let mut stops = Vec::with_capacity(line.carets.len().min(slice.len().saturating_add(1)));
    for (rel, _) in slice.char_indices() {
        stops.push(line.range.start + rel);
    }
    stops.push(line.range.end);
    let n = stops.len().min(line.carets.len());
    if n == 0 {
        return None;
    }
    let mut best_k = 0usize;
    let mut best_dx = f32::INFINITY;
    for (k, &cx) in line.carets[..n].iter().enumerate() {
        if !cx.is_finite() {
            continue;
        }
        let dx = (cx - gx).abs();
        if dx < best_dx {
            best_dx = dx;
            best_k = k;
        }
    }
    if !best_dx.is_finite() {
        return None;
    }
    let before = if n >= 2 {
        let mut cell = best_k.min(n - 2);
        for (k, w) in line.carets[..n].windows(2).enumerate() {
            let (a, b) = (w[0], w[1]);
            if a.is_finite() && b.is_finite() && gx >= a.min(b) && gx <= a.max(b) {
                cell = k;
                break;
            }
        }
        Some(stops[cell])
    } else {
        None
    };
    let side = if best_k + 1 == n && line.range.end < content.len() && !slice.ends_with('\n') {
        crate::text::Affinity::Upstream
    } else {
        crate::text::Affinity::Downstream
    };
    Some((stops[best_k], side, before))
}

/// Hit-tests field-local `(gx, gy)` against explicit `El::text_geometry` lines into a `Hit`.
#[doc(hidden)] pub fn hit_input_geometry(
    e: &crate::edit::TextEdit,
    lines: &[crate::el::TextGeometryLine],
    gx: f32,
    gy: f32,
) -> Option<super::click::Hit> {
    let content: std::borrow::Cow<'_, str> = if e.is_direct_display() {
        std::borrow::Cow::Borrowed(e.text.as_str())
    } else {
        std::borrow::Cow::Owned(e.display().0)
    };
    let (index, side, before) = geometry_hit(lines, &content, gx, gy)?;
    Some(super::click::Hit::from_display(e, index, side, before))
}

/// Strict glyph-box containment for explicit `El::text_geometry` lines, matching
/// [`crate::InputPress::glyph_offset`]: returns `Some(model_byte)` only when `(gx, gy)` lies
/// within an actual non-newline glyph cell, and `None` in blank space or outside line bounds.
#[doc(hidden)] pub fn geometry_glyph_offset(
    edit: &crate::edit::TextEdit,
    lines: &[crate::el::TextGeometryLine],
    gx: f32,
    gy: f32,
) -> Option<usize> {
    if edit.is_secure() || edit.text.is_empty() || lines.is_empty() || !gx.is_finite() || !gy.is_finite() {
        return None;
    }
    let content: std::borrow::Cow<'_, str> = if edit.is_direct_display() {
        std::borrow::Cow::Borrowed(edit.text.as_str())
    } else {
        std::borrow::Cow::Owned(edit.display().0)
    };
    if content.is_empty() {
        return None;
    }
    for line in lines {
        if !line.rect[1].is_finite() || !line.rect[3].is_finite() || line.rect[3] <= 0.0 {
            continue;
        }
        let top = line.rect[1];
        let bot = top + line.rect[3];
        if gy < top || gy > bot {
            continue;
        }
        if line.range.start >= line.range.end
            || line.range.end > content.len()
            || !content.is_char_boundary(line.range.start)
            || !content.is_char_boundary(line.range.end)
            || line.carets.len() < 2
        {
            continue;
        }
        let slice = &content[line.range.clone()];
        let mut stops = Vec::with_capacity(line.carets.len().min(slice.len().saturating_add(1)));
        for (rel, _) in slice.char_indices() {
            stops.push(line.range.start + rel);
        }
        stops.push(line.range.end);
        let n = stops.len().min(line.carets.len());
        if n < 2 {
            continue;
        }
        for (k, w) in line.carets[..n].windows(2).enumerate() {
            let (a, b) = (w[0], w[1]);
            if !a.is_finite() || !b.is_finite() {
                continue;
            }
            if gx >= a.min(b) && gx <= a.max(b) {
                let da = stops[k];
                if content[da..].starts_with(['\n', '\r']) {
                    return None;
                }
                return Some(edit.replacement_at_display(da).map_or_else(|| edit.model_index(da), |r| r.start));
            }
        }
    }
    None
}

/// Word under `(gx, gy)` in an `El::text_geometry` field when the point strictly hits a glyph
/// inside that non-whitespace word (leaving blank space beside the text as a caret).
#[doc(hidden)] pub fn geometry_word_hit(
    e: &crate::edit::TextEdit,
    lines: &[crate::el::TextGeometryLine],
    h: super::click::Hit,
    gx: f32,
    gy: f32,
) -> Option<(usize, usize)> {
    let glyph = geometry_glyph_offset(e, lines, gx, gy)?;
    let (wa, wb) = super::click::unit_at(e, h, super::selectable::Unit::Word);
    (wa < wb && glyph >= wa && glyph < wb && !e.text[wa..wb].trim().is_empty()).then_some((wa, wb))
}

/// Resolves an input pointer hit, preferring explicit `El::text_geometry` over `TextLayout`.
#[doc(hidden)] pub fn resolve_input_hit(
    e: &crate::edit::TextEdit,
    geom: Option<(&[crate::el::TextGeometryLine], [f32; 2])>,
    layout_pt: Option<(&crate::text::TextLayout, [f32; 2])>,
    s: f32,
    single: bool,
) -> Option<super::click::Hit> {
    if let Some((lines, [gx, gy])) = geom
        && let Some(h) = hit_input_geometry(e, lines, gx, gy)
    {
        return Some(h);
    }
    let (l, [tx, ty]) = layout_pt?;
    Some(super::click::hit(e, l.view(), tx, ty, s, single))
}

/// Non-owning, ABA-safe scalar identity of the layout and transform inputs that determine
/// [`RuntimeCore::focused_field_lines`] for a plain, non-secure, non-redacted multiline
/// `ParagraphLayout` field. Holds only `Copy` scalars (no `Rc`/`Arc` handles); callers pair it
/// with an exact snapshot of the field's display bytes to verify zero-collision byte equality.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct FieldLinesStamp {
    layout_stamp: (std::num::NonZeroU64, u64, u64, u32, u32, (u64, u64)),
    max_width_bits: Option<u32>,
    align: crate::text::Alignment,
    paragraphs_len: usize,
    waiting: bool,
    model_id: u64,
    content_rev: u64,
    content_len: usize,
    scale_bits: u32,
    drawn_scale_bits: u32,
    zoom_bits: u32,
    origin_bits: [u32; 2],
    line_px_bits: u32,
    ends_with_newline: bool,
    focus_gen: u64,
    composition_gen: u64,
}

impl FieldLinesStamp {
    #[doc(hidden)] #[inline] pub fn matches_layout(self, pl: &crate::text::ParagraphLayout) -> bool { pl.unredacted_geometry_stamp() == Some(self.layout_stamp) }
}
/// Result of [`RuntimeCore::focused_field_lines_with_reuse`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum FocusedFieldLines {
    /// No eligible focused non-secure field or layout is present.
    None,
    /// Caller's previously built lines for the matching stamp and display bytes remain exact.
    Reused(FieldLinesStamp),
    /// Freshly built lines plus an optional `(stamp, display_bytes)` snapshot for future reuse.
    Fresh { lines: Vec<FieldLine>, reuse: Option<(FieldLinesStamp, Box<[u8]>)> },
}

impl RuntimeCore {
    pub(super) fn focused_field_lines_candidate(&self) -> Option<super::field_lines_lazy::Candidate<'_>> {
        let i = self.focused_index()?;
        if self.subtree_exiting(i) || self.node_disabled(i) { return None; }
        let n = self.tree.get_node(i)?;
        if n.is_secure() { return None; }
        let (inp, spec) = (n.input.as_deref()?, n.text_spec()?);
        if !inp.edit.focused || inp.edit.is_secure() || inp.single_line || inp.geometry.is_some()
            || spec.redacted || !spec.is_input_plain_content() || !inp.edit.is_direct_display()
            || !spec.cold.pills.is_empty() || !spec.cold.inline_boxes.is_empty()
            || !spec.cold.line_widgets.is_empty() || !spec.cold.span_boxes.is_empty()
        {
            return None;
        }
        let laid = n.text_layout()?;
        let crate::text::TextLayout::Paragraphs(pl) = laid else { return None; };
        let layout_stamp = pl.unredacted_geometry_stamp()?;
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.slot_cap();
        let rect = if valid { self.drawn_box(i) } else { self.node_target(i) };
        let z = if valid { self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4) } else { 1.0 };
        let (s, zoom, line_px) = (self.env.scale, self.host.zoom.k, spec.style.line_px());
        let [ox, oy] = links::origin(self.node_inset(n), spec, laid.view(), rect, s, z);
        if !(s.is_finite() && z.is_finite() && zoom.is_finite() && ox.is_finite() && oy.is_finite() && line_px.is_finite()) {
            return None;
        }
        let content = spec.display_str(Some(inp));
        let stamp = FieldLinesStamp {
            layout_stamp, max_width_bits: pl.max_width().map(f32::to_bits), align: pl.align(),
            paragraphs_len: pl.paragraphs.len(), waiting: pl.waiting(),
            model_id: inp.edit.model_id(), content_rev: inp.edit.content_revision(),
            content_len: content.len(), scale_bits: s.to_bits(), drawn_scale_bits: z.to_bits(),
            zoom_bits: zoom.to_bits(), origin_bits: [ox.to_bits(), oy.to_bits()],
            line_px_bits: line_px.to_bits(), ends_with_newline: content.ends_with('\n'),
            focus_gen: self.kbd.focus_gen, composition_gen: self.edit.composition_gen,
        };
        Some(super::field_lines_lazy::Candidate { stamp, content, layout: pl, origin: [ox, oy], scale: s, drawn_scale: z, zoom, line_px })
    }

    /// Like [`Self::focused_field_lines`], returning [`FocusedFieldLines::Reused`] without
    /// walking or rebuilding `Vec<FieldLine>` when `previous` matches both the current verified
    /// [`FieldLinesStamp`] and the exact live display bytes. Deferred (`waiting()`) layouts remain
    /// eligible because every clone, fill, eviction, split, splice, or fallback rebuild bumps
    /// `ParagraphLayout::id()`.
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn focused_field_lines_with_reuse(
        &self,
        previous: Option<(FieldLinesStamp, &[u8])>,
    ) -> FocusedFieldLines {
        let candidate = self.focused_field_lines_candidate();
        if let (Some((prev_stamp, prev_bytes)), Some(c)) = (previous, candidate.as_ref())
            && prev_stamp == c.stamp
            && prev_bytes == c.content.as_bytes()
        {
            return FocusedFieldLines::Reused(c.stamp);
        }
        match self.focused_field_lines() {
            Some(lines) => {
                let reuse = candidate.map(|c| (c.stamp, Box::<[u8]>::from(c.content.as_bytes())));
                FocusedFieldLines::Fresh { lines, reuse }
            }
            None => FocusedFieldLines::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_run(
        range: std::ops::Range<usize>,
        rect: [f32; 4],
        lengths: Vec<u8>,
        positions: Vec<f32>,
        widths: Vec<f32>,
        raw_offsets: Option<Vec<usize>>,
        rtl: bool,
    ) -> crate::runtime::semantic::Line {
        crate::runtime::semantic::Line {
            range,
            text: None,
            raw_offsets,
            rect,
            lengths,
            positions,
            widths,
            word_starts: Vec::new(),
            rtl,
            continues_line: false,
            spelling_error: false,
            highlighted: false,
            lang: None,
        }
    }

    fn bits(xs: &[f32]) -> Vec<u32> {
        xs.iter().map(|v| v.to_bits()).collect()
    }

    #[test]
    fn field_line_from_run_reuses_exact_capacity_and_trims_excess() {
        let lengths = [1u8, 2, 1, 3].to_vec();
        let positions = [0.0f32, 6.5, 19.25, 25.0].to_vec();
        let widths = [6.5f32, 12.75, 5.75, 14.0].to_vec();
        assert_eq!((lengths.capacity(), positions.capacity(), widths.capacity()), (4, 4, 4));
        let ptrs = (lengths.as_ptr(), positions.as_ptr(), widths.as_ptr());
        let out = field_line_from_run(
            make_run(0..7, [1.0, 2.0, 80.0, 14.0], lengths, positions, widths, None, false),
            1.333,
        );
        assert_eq!((out.lengths.as_ptr(), out.positions.as_ptr(), out.widths.as_ptr()), ptrs);
        assert_eq!((out.lengths.len(), out.positions.len(), out.widths.len()), (4, 4, 4));
        assert_eq!((out.lengths.capacity(), out.positions.capacity(), out.widths.capacity()), (4, 4, 4));

        // Mixed: exact `lengths` reuses; spare `positions` (len == n < cap) and longer `widths` copy tightly.
        let l_exact = [1u8, 1, 1].to_vec();
        let l_ptr = l_exact.as_ptr();
        let mut p_spare = Vec::with_capacity(10);
        p_spare.extend_from_slice(&[0.0, 5.0, 10.0]);
        let w_long = [5.0f32, 5.0, 5.0, 5.0, 5.0].to_vec();
        let out = field_line_from_run(
            make_run(0..3, [0.0, 0.0, 50.0, 12.0], l_exact, p_spare, w_long, None, false),
            1.0,
        );
        assert_eq!(out.lengths.as_ptr(), l_ptr);
        assert_eq!((out.lengths.len(), out.positions.len(), out.widths.len()), (3, 3, 3));
        assert_eq!((out.lengths.capacity(), out.positions.capacity(), out.widths.capacity()), (3, 3, 3));

        // Empty and unequal-to-empty runs return empty zero-capacity vectors without retaining slack.
        for (l, p, w) in [
            (Vec::new(), Vec::new(), Vec::new()),
            (Vec::with_capacity(8), Vec::with_capacity(8), Vec::with_capacity(8)),
            (vec![1u8], Vec::new(), vec![4.0f32]),
        ] {
            let empty = field_line_from_run(make_run(0..0, [0.0; 4], l, p, w, None, false), 1.25);
            assert_eq!((empty.lengths.len(), empty.positions.len(), empty.widths.len()), (0, 0, 0));
            assert_eq!((empty.lengths.capacity(), empty.positions.capacity(), empty.widths.capacity()), (0, 0, 0));
        }
    }

    #[test]
    fn field_line_from_run_rtl_uses_original_width_and_matches_float_bits() {
        let rect = [3.1f32, 7.2, 42.3, 15.4];
        let src_l = [1u8, 2, 1, 1, 3];
        let src_p = [0.1f32, 7.3, 19.2, 35.0, 41.5];
        let src_w = [7.2f32, 11.9, -2.5, 4.0, 3.0]; // includes negative width and past-right-edge cluster
        for zoom in [1.0f32, 1.25, 1.333, 2.0] {
            for rtl in [false, true] {
                let want_rect = [rect[0] * zoom, rect[1] * zoom, rect[2] * zoom, rect[3] * zoom];
                let want_p: Vec<f32> = src_p.iter().zip(&src_w).map(|(&p, &w)| {
                    (if rtl { (rect[2] - p - w).max(0.0) } else { p }) * zoom
                }).collect();
                let want_w: Vec<f32> = src_w.iter().map(|&w| (w * zoom).max(0.0)).collect();
                for spare in [0usize, 6] {
                    let (mut l, mut p, mut w) = (Vec::with_capacity(5 + spare), Vec::with_capacity(5 + spare), Vec::with_capacity(5 + spare));
                    l.extend_from_slice(&src_l);
                    p.extend_from_slice(&src_p);
                    w.extend_from_slice(&src_w);
                    let got = field_line_from_run(make_run(0..8, rect, l, p, w, None, rtl), zoom);
                    assert_eq!(got.lengths, src_l);
                    assert_eq!(bits(&got.rect), bits(&want_rect));
                    assert_eq!(bits(&got.positions), bits(&want_p), "zoom={zoom} rtl={rtl} spare={spare}");
                    assert_eq!(bits(&got.widths), bits(&want_w), "zoom={zoom} rtl={rtl} spare={spare}");
                    assert_eq!((got.lengths.capacity(), got.positions.capacity(), got.widths.capacity()), (5, 5, 5));
                }
            }
        }
    }

    #[test]
    fn field_line_from_run_raw_offsets_path_is_unchanged() {
        let run = |rtl| make_run(
            0..5, [10.0, 20.0, 100.0, 16.0], vec![1, 1, 3], vec![0.0, 6.0, 12.0],
            vec![6.0, 4.0, 8.0], Some(vec![0, 0, 2, 5]), rtl,
        );
        let ltr = field_line_from_run(run(false), 1.25);
        assert_eq!(ltr.lengths, vec![2, 3]);
        assert_eq!(bits(&ltr.positions), bits(&[0.0, 15.0]));
        assert_eq!(bits(&ltr.widths), bits(&[12.5, 10.0]));

        let rtl = field_line_from_run(run(true), 1.25);
        assert_eq!(rtl.lengths, vec![2, 3]);
        assert_eq!(bits(&rtl.positions), bits(&[112.5, 100.0]));
        assert_eq!(bits(&rtl.widths), bits(&[12.5, 10.0]));

        let long = field_line_from_run(
            make_run(0..265, [0.0, 0.0, 40.0, 12.0], vec![1], vec![2.0], vec![8.0], Some(vec![0, 265]), false),
            1.0,
        );
        assert_eq!(long.lengths, vec![255, 10]);
        assert_eq!(bits(&long.positions), bits(&[2.0, 10.0]));
        assert_eq!(bits(&long.widths), bits(&[8.0, 0.0]));
    }
}
