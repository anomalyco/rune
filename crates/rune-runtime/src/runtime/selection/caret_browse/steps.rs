//! Mounted horizontal, vertical, line-edge, page, and selection-collapse step helpers for
//! `El::caret_browsing(true)`, delegating to `virtual_nav` when a move crosses into an
//! unmounted virtual row.

use super::{StepOut, horiz_dist, pill_ranges, snap_out_of_pill};
use crate::edit::{CaretArrow, CaretLanding, CaretMove};
use crate::runtime::RuntimeCore;
use crate::runtime::selectable::virtual_selection::EndRef;
use crate::text::{EditFlowRef, TextLayout};

#[doc(hidden)] pub fn para_start(s: &str, at: usize) -> usize {
    let at = s.floor_char_boundary(at.min(s.len()));
    s[..at].rfind('\n').map_or(0, |k| k + 1)
}

#[doc(hidden)] pub fn para_end(s: &str, at: usize) -> usize {
    let at = s.floor_char_boundary(at.min(s.len()));
    match s[at..].find('\n') {
        Some(k) => {
            let nl = at + k;
            if nl > at && s.as_bytes()[nl - 1] == b'\r' { nl - 1 } else { nl }
        }
        None => s.len(),
    }
}

fn after_line_break(s: &str, end: usize) -> Option<usize> {
    let b = s.as_bytes();
    if b.get(end) == Some(&b'\r') && b.get(end + 1) == Some(&b'\n') {
        Some(end + 2)
    } else if b.get(end) == Some(&b'\n') {
        Some(end + 1)
    } else {
        None
    }
}

impl RuntimeCore {

    /// Plain Left/Right collapse of a non-empty selection to its start or end edge.
    #[doc(hidden)] pub fn collapse_caret_selection(
        &self,
        host: usize,
        anchor_end: EndRef,
        focus_node: usize,
        focus_byte: usize,
        right: bool,
    ) -> StepOut {
        let Some(sel) = self.edit.selectable.phase.selection() else {
            return StepOut::Mounted(focus_node, focus_byte, crate::text::Affinity::Downstream);
        };
        if anchor_end == EndRef::Mounted(focus_node) {
            let content = self.content_of(focus_node);
            let a = content.floor_char_boundary(sel.anchor.min(focus_byte).min(content.len()));
            let b = content.floor_char_boundary(sel.anchor.max(focus_byte).min(content.len()));
            let n = self.tree.node(focus_node);
            let flow = n.text_layout().map(TextLayout::view);
            let to = match (flow.as_ref(), n.elided) {
                (Some(l), Some(e)) => {
                    let da = e.range(a, a).0;
                    let db = e.range(b, b).0;
                    let df = e.range(focus_byte, focus_byte).0;
                    e.content(crate::edit::collapse_edge(Some(EditFlowRef(l)), da, db, df, right)).min(content.len())
                }
                (l, None) => crate::edit::collapse_edge(l.map(|f| EditFlowRef(f)), a, b, focus_byte, right),
                (None, Some(_)) => if right { b } else { a },
            };
            return StepOut::Mounted(focus_node, to, crate::text::Affinity::Downstream);
        }
        let anchor_first = self.tree_order(anchor_end) < self.tree_order(EndRef::Mounted(focus_node));
        let forward = right == (self.tree.node(host).flow() == crate::el::Flow::Ltr);
        let pick_focus = forward == anchor_first;
        if pick_focus {
            StepOut::Mounted(focus_node, focus_byte, crate::text::Affinity::Downstream)
        } else {
            match anchor_end {
                EndRef::Mounted(ai) => {
                    let content = self.content_of(ai);
                    StepOut::Mounted(ai, content.floor_char_boundary(sel.anchor.min(content.len())), crate::text::Affinity::Downstream)
                }
                EndRef::Offscreen(vi, ti) => {
                    if let Some(target) = self.virtual_offscreen_collapse_target(host, vi, ti, sel.anchor) {
                        StepOut::Seek(target)
                    } else {
                        StepOut::Mounted(focus_node, if forward { self.content_of(focus_node).len() } else { 0 }, crate::text::Affinity::Downstream)
                    }
                }
            }
        }
    }

    /// One horizontal character or word step, crossing mounted or unmounted sibling texts at boundaries.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn step_horizontal(
        &self,
        host: usize,
        texts: &[usize],
        focus_pos: usize,
        focus_byte: usize,
        affinity: crate::text::Affinity,
        right: bool,
        word: bool,
        shift: bool,
    ) -> StepOut {
        let i = texts[focus_pos];
        let n = self.tree.node(i);
        let Some(spec) = n.text() else {
            return StepOut::Mounted(i, focus_byte, affinity);
        };
        let content = spec.content_str();
        let pills = pill_ranges(spec);

        if let Some(laid) = n.text_layout() {
            let flow = laid.view();
            let flow_ref = EditFlowRef(&flow);
            let arrow = match (right, word) {
                (false, false) => CaretArrow::Left,
                (true, false) => CaretArrow::Right,
                (false, true) => CaretArrow::WordLeft,
                (true, true) => CaretArrow::WordRight,
            };
            let drawn = n.elided.map_or(focus_byte, |e| e.range(focus_byte, focus_byte).0);
            if let Some((landing, dir)) = crate::edit::visual_in(flow_ref, drawn, affinity, arrow, false) {
                match landing {
                    CaretLanding::At(mut j, mut side) => {
                        if word && self.kbd.key_platform != crate::KeyPlatform::Mac {
                            let step = if right { CaretArrow::Right } else { CaretArrow::Left };
                            while crate::edit::space_ahead(flow_ref, j, side, right)
                                && let Some((CaretLanding::At(k, s), _)) = crate::edit::visual_in(flow_ref, j, side, step, false)
                            {
                                (j, side) = (k, s);
                            }
                        }
                        let byte = n.elided.map_or(j, |e| e.content(j)).min(content.len());
                        let forward = byte > focus_byte;
                        let byte = snap_out_of_pill(&pills, byte, forward);
                        return StepOut::Mounted(i, byte, side);
                    }
                    CaretLanding::Edge => {
                        let forward = right == (dir == crate::el::Flow::Ltr);
                        return self.step_logical(host, texts, focus_pos, focus_byte, forward, word, shift, &pills);
                    }
                }
            }
        }

        self.step_logical(host, texts, focus_pos, focus_byte, right, word, shift, &pills)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_logical(
        &self,
        host: usize,
        texts: &[usize],
        focus_pos: usize,
        focus_byte: usize,
        forward: bool,
        word: bool,
        shift: bool,
        pills: &[(usize, usize)],
    ) -> StepOut {
        let i = texts[focus_pos];
        let content = self.content_of(i);
        if forward {
            if focus_byte < content.len() {
                let next = if word {
                    crate::edit::next_word_in_on(content, focus_byte, pills, self.kbd.key_platform)
                } else {
                    crate::edit::next_char(content, focus_byte)
                };
                let next = snap_out_of_pill(pills, next, true);
                return StepOut::Mounted(i, next, crate::text::Affinity::Downstream);
            }
            let next_same_row = texts.get(focus_pos + 1).copied().is_some_and(|n| self.same_virtual_row(i, n));
            if !next_same_row {
                let mov = if word { CaretMove::WordRight } else { CaretMove::Right };
                if let Some(target) = self.virtual_boundary_target(host, texts, focus_pos, i, mov, shift, None) {
                    return StepOut::Seek(target);
                }
            }
            if focus_pos + 1 < texts.len() {
                let next_node = texts[focus_pos + 1];
                let next_byte = if word && self.kbd.key_platform == crate::KeyPlatform::Mac
                    && let Some(next_spec) = self.tree.node(next_node).text()
                {
                    let next_pills = pill_ranges(next_spec);
                    crate::edit::next_word_in_on(next_spec.content_str(), 0, &next_pills, self.kbd.key_platform)
                } else {
                    0
                };
                return StepOut::Mounted(next_node, next_byte, crate::text::Affinity::Downstream);
            }
            return StepOut::Mounted(i, content.len(), crate::text::Affinity::Downstream);
        }
        if focus_byte > 0 {
            let prev = if word {
                crate::edit::prev_word_in(content, focus_byte, pills)
            } else {
                crate::edit::prev_char(content, focus_byte)
            };
            let prev = snap_out_of_pill(pills, prev, false);
            return StepOut::Mounted(i, prev, crate::text::Affinity::Downstream);
        }
        let prev_same_row = focus_pos.checked_sub(1).and_then(|p| texts.get(p).copied()).is_some_and(|p| self.same_virtual_row(i, p));
        if !prev_same_row {
            let mov = if word { CaretMove::WordLeft } else { CaretMove::Left };
            if let Some(target) = self.virtual_boundary_target(host, texts, focus_pos, i, mov, shift, None) {
                return StepOut::Seek(target);
            }
        }
        if focus_pos > 0 {
            let prev_node = texts[focus_pos - 1];
            let Some(prev_spec) = self.tree.node(prev_node).text() else {
                return StepOut::Mounted(prev_node, 0, crate::text::Affinity::Downstream);
            };
            let prev_len = prev_spec.content_str().len();
            let prev_byte = if word {
                let prev_pills = pill_ranges(prev_spec);
                crate::edit::prev_word_in(prev_spec.content_str(), prev_len, &prev_pills)
            } else {
                prev_len
            };
            return StepOut::Mounted(prev_node, prev_byte, crate::text::Affinity::Downstream);
        }
        StepOut::Mounted(i, 0, crate::text::Affinity::Downstream)
    }

    /// Visual line start or end inside `i`, preserving soft-wrapped end affinity.
    #[doc(hidden)] pub fn step_line_edge(&self, i: usize, byte: usize, affinity: crate::text::Affinity, end: bool) -> (usize, crate::text::Affinity) {
        let n = self.tree.node(i);
        let content = self.content_of(i);
        let byte = content.floor_char_boundary(byte.min(content.len()));
        if let Some(pt) = n.text_spec().and_then(crate::el::TextSpec::positioned) {
            return (pt.line_edge(byte, end), crate::text::Affinity::Downstream);
        }
        if let Some(laid) = n.text_layout() {
            let drawn = n.elided.map_or(byte, |e| e.range(byte, byte).0);
            let (edge, aff) = laid.view().line_edge_with_affinity(drawn, affinity, end);
            let mapped = n.elided.map_or(edge, |e| e.content(edge)).min(content.len());
            return (content.floor_char_boundary(mapped), aff);
        }
        let edge = if end {
            content[byte..].find('\n').map_or(content.len(), |k| byte + k)
        } else {
            content[..byte].rfind('\n').map_or(0, |k| k + 1)
        };
        (edge, crate::text::Affinity::Downstream)
    }

    /// Groups `texts` into vertical bands (so side-by-side table cells share a band) and finds the
    /// nearest text in the band strictly below (`down`) or above (`!down`) `cur_node`.
    fn adjacent_band_text(&self, texts: &[usize], cur_pos: usize, down: bool, goal_x: f32) -> Option<usize> {
        let cur = texts[cur_pos];
        let cur_r = self.node_target(cur);
        let mut candidates: Vec<(usize, [f32; 4])> = texts
            .iter()
            .copied()
            .filter(|&j| j != cur)
            .filter_map(|j| {
                let r = self.node_target(j);
                let ok = if down { r[1] >= cur_r[3] - 1.0 } else { r[3] <= cur_r[1] + 1.0 };
                ok.then_some((j, r))
            })
            .collect();
        if candidates.is_empty() {
            return if down {
                texts.get(cur_pos + 1).copied()
            } else {
                cur_pos.checked_sub(1).and_then(|p| texts.get(p).copied())
            };
        }
        let band_edge = if down {
            candidates.iter().map(|(_, r)| r[1]).fold(f32::INFINITY, f32::min)
        } else {
            candidates.iter().map(|(_, r)| r[3]).fold(f32::NEG_INFINITY, f32::max)
        };
        candidates.retain(|(_, r)| if down { r[1] < band_edge + 2.0 } else { r[3] > band_edge - 2.0 });
        candidates
            .into_iter()
            .min_by(|a, b| horiz_dist(a.1[0], a.1[2], goal_x).total_cmp(&horiz_dist(b.1[0], b.1[2], goal_x)))
            .map(|(j, _)| j)
    }

    /// One visual line Up or Down with sticky `goal_x`, crossing mounted or unmounted sibling texts.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn step_vertical(
        &mut self,
        host: usize,
        texts: &[usize],
        focus_pos: usize,
        focus_byte: usize,
        affinity: crate::text::Affinity,
        down: bool,
        shift: bool,
        goal_x: f32,
    ) -> StepOut {
        let i = texts[focus_pos];
        self.ensure_text_layout(i);
        let n = self.tree.node(i);
        let content = self.content_of(i);
        if let Some(pt) = n.text_spec().and_then(crate::el::TextSpec::positioned) {
            let tf = super::super::positioned::PositionedTransform::from_window_box(self.node_inset(n), pt, self.node_target(i), 1.0);
            let gx = (tf.sx > 1e-6).then(|| (goal_x - tf.ox) / tf.sx);
            if let Some((next_byte, _)) = pt.move_line_strict(focus_byte, down, gx) {
                return StepOut::Mounted(i, next_byte, crate::text::Affinity::Downstream);
            }
        }
        if let (Some(laid), Some([ox, _])) = (n.text_layout(), self.text_unscrolled_origin(i)) {
            let s = self.env.scale;
            let drawn = n.elided.map_or(focus_byte, |e| e.range(focus_byte, focus_byte).0);
            if let Some((next_drawn, next_aff, _)) = laid.view().move_line_strict(drawn, affinity, down, Some((goal_x - ox) * s)) {
                let mapped = n.elided.map_or(next_drawn, |e| e.content(next_drawn)).min(content.len());
                let byte = content.floor_char_boundary(mapped);
                let pills = n.text_spec().map(pill_ranges).unwrap_or_default();
                return StepOut::Mounted(i, snap_out_of_pill(&pills, byte, down), next_aff);
            }
        }
        let adj = self.adjacent_band_text(texts, focus_pos, down, goal_x);
        let adj_same_row = adj.is_some_and(|a| self.same_virtual_row(i, a));
        if !adj_same_row {
            let mov = if down { CaretMove::Down } else { CaretMove::Up };
            if let Some(target) = self.virtual_boundary_target(host, texts, focus_pos, i, mov, shift, Some(goal_x)) {
                return StepOut::Seek(target);
            }
        }
        let content_len = content.len();
        if let Some(adj) = adj {
            self.ensure_text_layout(adj);
            let (byte, aff) = self.edge_hit_unscrolled(adj, goal_x, down);
            let pills = self.tree.node(adj).text_spec().map(pill_ranges).unwrap_or_default();
            return StepOut::Mounted(adj, snap_out_of_pill(&pills, byte, down), aff);
        }
        StepOut::Mounted(i, if down { content_len } else { 0 }, crate::text::Affinity::Downstream)
    }

    /// Paragraph jump (`Option+Up/Down` on macOS, `Ctrl+Up/Down` elsewhere) within the focused
    /// text node and across mounted or unmounted sibling texts.
    #[doc(hidden)] pub fn step_paragraph(
        &self,
        host: usize,
        texts: &[usize],
        focus_pos: usize,
        focus_byte: usize,
        down: bool,
        shift: bool,
    ) -> StepOut {
        let i = texts[focus_pos];
        let n = self.tree.node(i);
        let content = self.content_of(i);
        let macos = self.kbd.key_platform == crate::KeyPlatform::Mac;
        let pills = n.text_spec().map(pill_ranges).unwrap_or_default();

        if down {
            let end = para_end(content, focus_byte);
            if macos && focus_byte < end {
                return StepOut::Mounted(i, snap_out_of_pill(&pills, end, true), crate::text::Affinity::Downstream);
            }
            if let Some(next_start) = after_line_break(content, end) {
                let target = if macos { para_end(content, next_start) } else { next_start };
                return StepOut::Mounted(i, snap_out_of_pill(&pills, target, true), crate::text::Affinity::Downstream);
            }
            let next_same_row = texts.get(focus_pos + 1).copied().is_some_and(|m| self.same_virtual_row(i, m));
            if !next_same_row
                && let Some(target) = self.virtual_boundary_target(host, texts, focus_pos, i, CaretMove::ParagraphDown, shift, None)
            {
                return StepOut::Seek(target);
            }
            if focus_pos + 1 < texts.len() {
                let next_node = texts[focus_pos + 1];
                let next_content = self.content_of(next_node);
                let next_pills = self.tree.node(next_node).text_spec().map(pill_ranges).unwrap_or_default();
                let next_byte = if macos { para_end(next_content, 0) } else { 0 };
                return StepOut::Mounted(next_node, snap_out_of_pill(&next_pills, next_byte, true), crate::text::Affinity::Downstream);
            }
            return StepOut::Mounted(i, content.len(), crate::text::Affinity::Downstream);
        }

        let start = para_start(content, focus_byte);
        if focus_byte > start {
            return StepOut::Mounted(i, snap_out_of_pill(&pills, start, false), crate::text::Affinity::Downstream);
        }
        if start > 0 {
            let prev = if start >= 2 && content.as_bytes()[start - 2] == b'\r' { start - 2 } else { start - 1 };
            let target = para_start(content, prev);
            return StepOut::Mounted(i, snap_out_of_pill(&pills, target, false), crate::text::Affinity::Downstream);
        }
        let prev_same_row = focus_pos
            .checked_sub(1)
            .and_then(|p| texts.get(p).copied())
            .is_some_and(|p| self.same_virtual_row(i, p));
        if !prev_same_row
            && let Some(target) = self.virtual_boundary_target(host, texts, focus_pos, i, CaretMove::ParagraphUp, shift, None)
        {
            return StepOut::Seek(target);
        }
        if focus_pos > 0 {
            let prev_node = texts[focus_pos - 1];
            let prev_content = self.content_of(prev_node);
            let prev_pills = self.tree.node(prev_node).text_spec().map(pill_ranges).unwrap_or_default();
            let prev_byte = para_start(prev_content, prev_content.len());
            return StepOut::Mounted(prev_node, snap_out_of_pill(&prev_pills, prev_byte, false), crate::text::Affinity::Downstream);
        }
        StepOut::Mounted(i, 0, crate::text::Affinity::Downstream)
    }

    /// Viewport-height PageUp or PageDown step with sticky `goal_x` across mounted texts.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn step_page(
        &mut self,
        host: usize,
        texts: &[usize],
        focus_pos: usize,
        focus_byte: usize,
        affinity: crate::text::Affinity,
        down: bool,
        shift: bool,
        goal_x: f32,
    ) -> StepOut {
        let i = texts[focus_pos];
        self.ensure_text_layout(i);
        let page_h = std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .find(|&p| self.tree.node(p).scroll.is_some() && self.tree.node(p).scroll_axes.has(false))
            .map(|v| { let vt = self.node_target(v); (vt[3] - vt[1]).max(1.0) });
        let last_text = texts.last().copied().unwrap_or(texts[0]);
        let Some(page_h) = page_h else {
            return if down {
                StepOut::Mounted(last_text, self.content_of(last_text).len(), crate::text::Affinity::Downstream)
            } else {
                StepOut::Mounted(texts[0], 0, crate::text::Affinity::Downstream)
            };
        };
        let cur_y = self
            .caret_unscrolled_pos(i, focus_byte, affinity)
            .map_or_else(|| { let it = self.node_target(i); (it[1] + it[3]) * 0.5 }, |p| p[1]);
        let target_y = cur_y + if down { page_h } else { -page_h };

        let cmp_x = |&a: &usize, &b: &usize| {
            let (ra, rb) = (self.node_target(a), self.node_target(b));
            horiz_dist(ra[0], ra[2], goal_x).total_cmp(&horiz_dist(rb[0], rb[2], goal_x))
        };
        let chosen = if let Some(hit) = texts
            .iter()
            .copied()
            .filter(|&j| {
                let r = self.node_target(j);
                target_y >= r[1] && target_y <= r[3]
            })
            .min_by(cmp_x)
        {
            hit
        } else if down {
            if let Some(first_below) = texts.iter().copied().find(|&j| self.node_target(j)[1] > target_y) {
                let top = self.node_target(first_below)[1];
                texts
                    .iter()
                    .copied()
                    .filter(|&j| {
                        let y = self.node_target(j)[1];
                        y > target_y && y < top + 2.0
                    })
                    .min_by(cmp_x)
                    .unwrap_or(first_below)
            } else {
                last_text
            }
        } else if let Some(last_above) = texts.iter().rev().copied().find(|&j| self.node_target(j)[3] < target_y) {
            let bottom = self.node_target(last_above)[3];
            texts
                .iter()
                .copied()
                .filter(|&j| {
                    let y = self.node_target(j)[3];
                    y < target_y && y > bottom - 2.0
                })
                .min_by(cmp_x)
                .unwrap_or(last_above)
        } else {
            texts[0]
        };

        self.ensure_text_layout(chosen);
        let r = self.node_target(chosen);
        let (byte, aff) = if target_y < r[1] {
            self.edge_hit_unscrolled(chosen, goal_x, true)
        } else if target_y > r[3] {
            self.edge_hit_unscrolled(chosen, goal_x, false)
        } else {
            self.hit_unscrolled(chosen, goal_x, target_y)
        };
        let pills = self.tree.node(chosen).text_spec().map(pill_ranges).unwrap_or_default();
        let byte = snap_out_of_pill(&pills, byte, down);
        if chosen == i && byte == focus_byte {
            return self.step_vertical(host, texts, focus_pos, focus_byte, affinity, down, shift, goal_x);
        }
        StepOut::Mounted(chosen, byte, aff)
    }
}
