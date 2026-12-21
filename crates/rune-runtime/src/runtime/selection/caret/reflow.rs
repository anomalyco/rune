//! Preserves a visible focused `text_input` caret across width-changing reflows (window resize,
//! sidebar/splitter resize, `El::live_width`, and `El::scroll_anchor` viewports) without
//! hijacking scroll when the user manually scrolled the caret offscreen.

use super::CaretFollowCheck;
use crate::runtime::{
    AppDriver, Commit, CommitWhy, NodeId, RuntimeCore, ScrollKeyAnchor, ScrollReveal, Tx, XMotion,
    caret_index, element_path, scroll_edge, scroll_touch, scrolled_delta_f64,
    single_line_offset, sticky, text_height, text_width, text_x_flow,
};

const WIDTH_EPS: f32 = 1e-3;
const OFFSET_EPS: f64 = 1e-6;
const VISIBLE_MIN_OVERLAP: f64 = 0.5;

#[derive(Clone, Copy)]
struct PreReflowViewport {
    id: NodeId,
    old_content_w: f32,
    old_scroll_y: f64,
    was_pinned: bool,
    /// Caret top minus this viewport's visible top, computed in `f64` to avoid `f32`
    /// cancellation on multi-MB notes (`> 240,000 pt`).
    anchor_dy_f64: f64,
    /// For outer vertical viewports enclosing an inner Y-scroller: `(child_id, child_top - vp_top)`.
    child_scroller_top_f64: Option<(NodeId, f64)>,
}

/// Pre-reflow snapshot of a visible focused `text_input` caret and its enclosing scroll viewports.
#[doc(hidden)] pub struct PreReflowCaret {
    check: CaretFollowCheck,
    old_field_content_w: f32,
    viewports: Vec<PreReflowViewport>,
    /// Enclosing viewports targeted by a same-frame `Tx::scroll_into_view` / `Tx::scroll_center`
    /// request captured before `finish_scroll_requests` drains `scroll_to`.
    blocked_reveals: Vec<NodeId>,
}

#[inline]
fn path_matches_selector(path: &str, selector: &str) -> bool {
    !selector.is_empty()
        && (path == selector
            || path.strip_suffix(selector).is_some_and(|head| head.ends_with('/'))
            || element_path::keyed_suffix_matches(path, selector))
}

impl RuntimeCore {
    /// Captures the visible focused `text_input` caret before a frame commit lays out, skipping
    /// out-of-frame commits, virtual-window remounts, edits already owned by `caret_follow`, and
    /// carets clipped out of any enclosing scroll viewport.
    #[doc(hidden)] pub fn capture_reflow_caret(&mut self, _tx: &Tx) {
        if self.frame.active_frame_id() == 0 || self.commit.watch.cause == CommitWhy::VIRTUAL {
            return;
        }
        self.capture_reflow_caret_inner();
    }

    /// Captures the visible focused `text_input` caret before an in-place `El::live_width` /
    /// `El::live_height` relayout patches node widths.
    #[doc(hidden)] pub fn capture_reflow_caret_live(&mut self) {
        self.capture_reflow_caret_inner();
    }

    fn capture_reflow_caret_inner(&mut self) {
        if !self.tree.built
            || self.edit.caret_follow
            || self.edit.reflow_caret.is_some()
            || self.scroll.scrolls.is_empty()
        {
            return;
        }
        let Some(i) = self.focused_index() else { return };
        let Some(n) = self.tree.get_node(i) else { return };
        if self.subtree_exiting(i) || self.is_text_hidden(i) {
            return;
        }
        let Some(inp) = n.input.as_deref().filter(|inp| inp.edit.focused) else {
            return;
        };
        let mut caret_box: Option<[f64; 4]> = None;
        let mut viewports = Vec::new();
        let mut cur = Some(i);
        let mut inner_y: Option<usize> = None;
        let (mut clip_x0, mut clip_y0, mut clip_x1, mut clip_y1) =
            (f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY);
        while let Some(v) = cur.and_then(|p| {
            self.tree.node(p).parent().filter(|_| self.tree.node(p).above.is_none())
        }) {
            cur = Some(v);
            let vn = self.tree.node(v);
            if vn.scroll.is_none() { continue; }
            let Some(st) = self.scroll.scrolls.get(&vn.id) else { continue };
            let caret = if let Some(c) = caret_box {
                c
            } else {
                let Some(c) = self.caret_rect_f64(i) else { return };
                caret_box = Some(c);
                c
            };
            let [vx0, vy0, vx1, vy1] = self.viewport_visible_rect_f64(v);
            clip_x0 = clip_x0.max(vx0);
            clip_y0 = clip_y0.max(vy0);
            clip_x1 = clip_x1.min(vx1);
            clip_y1 = clip_y1.min(vy1);
            if clip_x1 <= clip_x0 || clip_y1 <= clip_y0 {
                return;
            }
            let x_vis = if caret[2] > 0.0 {
                ((caret[0] + caret[2]).min(clip_x1) - caret[0].max(clip_x0))
                    > (caret[2] * 0.25).min(VISIBLE_MIN_OVERLAP)
            } else {
                caret[0] >= clip_x0 && caret[0] <= clip_x1
            };
            let y_vis = if caret[3] > 0.0 {
                ((caret[1] + caret[3]).min(clip_y1) - caret[1].max(clip_y0))
                    > (caret[3] * 0.25).min(VISIBLE_MIN_OVERLAP)
            } else {
                caret[1] >= clip_y0 && caret[1] <= clip_y1
            };
            if !x_vis || !y_vis {
                return;
            }
            let child_scroller_top_f64 = inner_y.map(|child| {
                let csd = scrolled_delta_f64(&self.tree.nodes, &self.scroll.scrolls, &self.commit.virtuals, child);
                let ctop = f64::from(self.node_target(child)[1]) + csd[1];
                (self.tree.node(child).id, ctop - vy0)
            });
            if vn.scroll_axes.y() && inner_y.is_none() {
                inner_y = Some(v);
            }
            viewports.push(PreReflowViewport {
                id: vn.id,
                old_content_w: self.node_content_width(v),
                old_scroll_y: st.offset,
                was_pinned: st.pinned(),
                anchor_dy_f64: caret[1] - vy0,
                child_scroller_top_f64,
            });
        }
        if viewports.is_empty() { return; }
        let check = CaretFollowCheck::new(n.path.to_string(), &inp.edit);
        let old_field_content_w = self.node_content_width(i);
        self.edit.reflow_caret = Some(PreReflowCaret { check, old_field_content_w, viewports, blocked_reveals: Vec::new() });
    }

    /// Records any captured reflow viewports targeted by same-frame `Tx::scroll_into_view` /
    /// `Tx::scroll_center` reveals before `finish_scroll_requests` drains them into `reveal_row`.
    #[doc(hidden)] pub fn note_reflow_scroll_reveals(&mut self, reveals: &[ScrollReveal]) {
        let Some(snap) = self.edit.reflow_caret.as_ref() else { return };
        let mut blocked = Vec::new();
        for vp in &snap.viewports {
            let Some(&v) = self.tree.node_index.get(&vp.id) else { continue };
            let vp_path = self.tree.node(v).path.as_str();
            if reveals.iter().any(|r| self.reveal_targets_viewport(v, vp_path, r.scope.as_deref(), &r.key)) {
                blocked.push(vp.id);
            }
        }
        if !blocked.is_empty() && let Some(snap) = self.edit.reflow_caret.as_mut() {
            snap.blocked_reveals.extend(blocked);
        }
    }

    /// Completes edit-driven `follow_caret` or width-reflow caret restoration inside
    /// `finish_scroll_requests`.
    #[doc(hidden)] pub fn finish_caret_scroll(
        &mut self,
        app: &mut dyn AppDriver,
        follow: bool,
        tx: Option<&Tx>,
    ) {
        if follow {
            self.edit.reflow_caret = None;
            if tx.is_none() { self.drop_caret_scroll_holds(); }
            self.step_scroll(0.0);
            self.follow_caret(app);
        } else if self.edit.reflow_caret.is_some() {
            self.restore_reflow_caret(app, tx);
            if tx.is_some() { self.step_scroll(0.0); }
        } else if tx.is_some() {
            self.step_scroll(0.0);
        }
    }

    /// Restores enclosing scroll viewports after a width-changing reflow so a focused caret that
    /// was visible before layout stays visible after layout settles.
    #[doc(hidden)] pub fn restore_reflow_caret(&mut self, app: &mut dyn AppDriver, tx: Option<&Tx>) {
        let Some(snap) = self.edit.reflow_caret.take() else { return };
        if self.edit.caret_follow { return; }
        if self.focused_index().is_none()
            && self.kbd.focus.path() == Some(snap.check.path.as_str())
            && let Some(vi) = self.commit.virtual_inputs.get(snap.check.path.as_str())
        {
            if snap.check.changed(snap.check.path.as_str(), &vi.edit) { return; }
            let any_vp_w_changed = snap.viewports.iter().any(|vp| {
                self.tree.node_index.get(&vp.id).is_some_and(|&v| {
                    (self.node_content_width(v) - vp.old_content_w).abs() > WIDTH_EPS
                })
            });
            if !any_vp_w_changed { return; }
            let blocked_virtual = snap.viewports.iter().any(|vp| {
                snap.blocked_reveals.contains(&vp.id)
                    || self.tree.node_index.get(&vp.id).is_some_and(|&v| {
                        let vp_path = &self.tree.node(v).path;
                        self.viewport_has_blocking_request(vp.id, vp_path)
                            || self.tx_targets_viewport_axis(tx, v, false)
                            || self.axis_owned_by_motion(vp.id, false)
                    })
            });
            if blocked_virtual { return; }
            self.reveal_row(app, &ScrollReveal::into_view(None, snap.check.path.clone()), true, &[]);
            for vp in &snap.viewports {
                if let Some(&v) = self.tree.node_index.get(&vp.id) {
                    self.scroll.cancel_viewport(&self.tree.built_ids, &self.tree.node(v).path, Some(vp.id));
                }
            }
            self.step_scroll(0.0);
        }

        let Some(i) = self.focused_index() else { return };
        let Some(n) = self.tree.get_node(i) else { return };
        if self.subtree_exiting(i) || self.is_text_hidden(i) || n.path.as_str() != snap.check.path.as_str() {
            return;
        }
        let Some(inp) = n.input.as_deref().filter(|inp| inp.edit.focused) else { return };
        if snap.check.changed(n.path.as_str(), &inp.edit) { return; }

        let field_w_changed = (self.node_content_width(i) - snap.old_field_content_w).abs() > WIDTH_EPS;
        let any_w_changed = field_w_changed
            || snap.viewports.iter().any(|vp| {
                self.tree.node_index.get(&vp.id).is_some_and(|&v| {
                    (self.node_content_width(v) - vp.old_content_w).abs() > WIDTH_EPS
                })
            });
        if !any_w_changed { return; }

        self.step_scroll(0.0);

        let Some(mut caret) = self.caret_rect_f64(i) else { return };
        let (mut any_moved, mut y_moved, mut caret_dirty) = (false, false, false);

        // Vertical pass: innermost-outward.
        for vp in &snap.viewports {
            let Some(&v) = self.tree.node_index.get(&vp.id) else { continue };
            if !self.tree.node(v).scroll_axes.y() { continue; }
            let vp_w_changed = (self.node_content_width(v) - vp.old_content_w).abs() > WIDTH_EPS;
            if !field_w_changed && !vp_w_changed { continue; }
            let vp_path = self.tree.node(v).path.clone();
            if snap.blocked_reveals.contains(&vp.id)
                || self.viewport_has_blocking_request(vp.id, &vp_path)
                || self.tx_targets_viewport_axis(tx, v, false)
                || self.axis_owned_by_motion(vp.id, false)
            {
                continue;
            }
            if self.scroll.requests.owns(&vp_path) || self.scroll.scoped_anchors_skipped {
                self.scroll.cancel_viewport(&self.tree.built_ids, &vp_path, Some(vp.id));
            }
            if caret_dirty {
                let Some(next) = self.caret_rect_f64(i) else { break };
                caret = next;
                caret_dirty = false;
            }
            let [_, vy0, _, vy1] = self.viewport_visible_rect_f64(v);
            let view_h = (vy1 - vy0).max(0.0);
            let margin = f64::from(self.tree.node(v).scroll_edges.margin);
            let stick = self.tree.node(v).scroll.is_some_and(|s| s.stick_bottom);
            let Some((cur_y, max_y)) = self.scroll.scrolls.get(&vp.id).map(|st| (st.offset, st.max)) else {
                continue;
            };
            let caret_rel_y = caret[1] - vy0;
            let target = if vp.was_pinned && stick && caret_rel_y >= 0.0 && caret_rel_y + caret[3] <= view_h {
                cur_y
            } else if vp.old_scroll_y > 0.5 {
                let raw = if let Some((child_id, old_child_top)) = vp.child_scroller_top_f64
                    && let Some(&ci) = self.tree.node_index.get(&child_id)
                {
                    let csd = scrolled_delta_f64(&self.tree.nodes, &self.scroll.scrolls, &self.commit.virtuals, ci);
                    let new_child_top = f64::from(self.node_target(ci)[1]) + csd[1] - vy0;
                    (cur_y + (new_child_top - old_child_top)).clamp(0.0, max_y)
                } else {
                    (cur_y + (caret_rel_y - vp.anchor_dy_f64)).clamp(0.0, max_y)
                };
                let after_rel_y = caret_rel_y - (raw - cur_y);
                if after_rel_y < 0.0 || after_rel_y + caret[3] > view_h {
                    let delta = scroll_edge::reveal(0.0, after_rel_y, caret[3], view_h, margin);
                    (raw + delta).clamp(0.0, max_y)
                } else {
                    raw
                }
            } else {
                let at_zero = cur_y + caret_rel_y;
                if at_zero < 0.0 || at_zero + caret[3] > view_h {
                    scroll_edge::reveal(0.0, at_zero, caret[3], view_h, margin).clamp(0.0, max_y)
                } else {
                    0.0
                }
            };
            if let Some(st) = self.scroll.scrolls.get_mut(&vp.id) {
                let before = st.offset;
                let detached_end = !vp.was_pinned && stick && target >= st.max - 0.5;
                if (target - before).abs() > OFFSET_EPS {
                    st.drop_slack_away_from_end(target);
                    st.offset = target;
                    st.note_anchor_shift(target - before);
                    if detached_end {
                        st.land(false);
                        st.let_down = true;
                    } else {
                        st.land(stick);
                    }
                    st.moved();
                    st.note_source(crate::ScrollSource::Programmatic);
                    any_moved = true;
                    y_moved = true;
                    caret_dirty = true;
                } else if detached_end {
                    st.unpin();
                    st.let_down = true;
                }
            }
        }

        // Horizontal pass: innermost-outward (`scroll_x` / `scroll_xy`, `Flow::Rtl`-aware).
        for vp in &snap.viewports {
            let Some(&v) = self.tree.node_index.get(&vp.id) else { continue };
            if !self.tree.node(v).scroll_axes.x() { continue; }
            let vp_w_changed = (self.node_content_width(v) - vp.old_content_w).abs() > WIDTH_EPS;
            if !field_w_changed && !vp_w_changed { continue; }
            let vp_path = self.tree.node(v).path.clone();
            if snap.blocked_reveals.contains(&vp.id)
                || self.viewport_has_blocking_request(vp.id, &vp_path)
                || self.tx_targets_viewport_axis(tx, v, true)
                || self.axis_owned_by_motion(vp.id, true)
            {
                continue;
            }
            if caret_dirty {
                let Some(next) = self.caret_rect_f64(i) else { break };
                caret = next;
                caret_dirty = false;
            }
            let [vx0, _, vx1, _] = self.viewport_visible_rect_f64(v);
            let view_w = (vx1 - vx0).max(0.0);
            let at = caret[0] - vx0;
            if at >= 0.0 && at + caret[2] <= view_w { continue; }
            let margin = f64::from(self.tree.node(v).scroll_edges.margin);
            let delta = scroll_edge::reveal(0.0, at, caret[2], view_w, margin);
            if delta == 0.0 { continue; }
            if let Some(st) = self.scroll.scrolls.get_mut(&vp.id) {
                let before = st.x.offset;
                let target = (before + st.x.toward(-delta)).clamp(0.0, st.x.max);
                if (target - before).abs() > OFFSET_EPS {
                    st.x.offset = target;
                    st.x.motion = XMotion::Rest;
                    st.moved();
                    st.note_source(crate::ScrollSource::Programmatic);
                    any_moved = true;
                    caret_dirty = true;
                }
            }
        }

        if any_moved {
            if y_moved {
                for _ in 0..2 {
                    if !self.virtual_window_changed() { break; }
                    self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
                    self.step_scroll(0.0);
                }
            }
            self.materialize_eager_scroll_culls();
            self.invalidate_pose_for_programmatic_scroll();
        }
    }

    #[inline]
    fn node_content_width(&self, i: usize) -> f32 {
        let n = self.tree.node(i);
        let ins = self.node_inset(n);
        (self.node_w(n) - ins[0] - ins[2]).max(0.0)
    }

    fn viewport_visible_rect_f64(&self, v: usize) -> [f64; 4] {
        let vt = self.node_target(v);
        let sd = scrolled_delta_f64(&self.tree.nodes, &self.scroll.scrolls, &self.commit.virtuals, v);
        let x0 = f64::from(vt[0]) + sd[0];
        let x1 = x0 + f64::from(vt[2] - vt[0]);
        let raw_y0 = f64::from(vt[1]) + sd[1];
        let raw_y1 = raw_y0 + f64::from(vt[3] - vt[1]);
        let (y0, y1) = self.clip_visible_y(raw_y0, raw_y1);
        [x0, y0, x1, y1]
    }

    /// Focused field's caret `[x, y, w, h]` in window points computed in `f64` so large scroll
    /// offsets and deep paragraph offsets cancel without `f32` precision loss.
    fn caret_rect_f64(&self, i: usize) -> Option<[f64; 4]> {
        let n = self.tree.node(i);
        let inp = n.input.as_deref().filter(|inp| inp.edit.focused)?;
        let spec = n.text()?;
        let has_above = std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .any(|p| self.tree.node(p).above.is_some());
        let scaled_or_turned = self.turn_of(i).is_some()
            || self.paint.drawn_scale.get(i).is_some_and(|&z| (z - 1.0).abs() > 1e-5);
        if inp.geometry.is_some() || has_above || scaled_or_turned {
            return self.caret_rect(&self.tree.nodes, i).map(|r| r.map(f64::from));
        }
        let laid = n.text_layout()?;
        let display_caret = caret_index(&inp.edit, spec.display_str(Some(inp)));
        let style = inp.caret_style;
        let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
        let half = crate::runtime::paint::state::caret_center_offset_px(style, width_pt);
        let s_f32 = self.env.scale;
        let s = f64::from(s_f32);
        let redacted = spec.redacted || self.tree.node_is_secure(i);
        let bb = self.edit.single_line_caret_box(&self.text, laid, inp, redacted, display_caret, inp.edit.affinity, width_pt * s_f32);
        let h = if bb.y1 > bb.y0 { f64::from(bb.y1 - bb.y0) / s } else { f64::from(spec.style.line_px()) };
        let lx = if half > 0.0 { (f64::from(bb.x0) / s - f64::from(half)).max(0.0) } else { f64::from(bb.x0) / s };
        let sd = scrolled_delta_f64(&self.tree.nodes, &self.scroll.scrolls, &self.commit.virtuals, i);
        let [st_dx, st_dy] = if self.tree.has_sticky {
            sticky::target_shift(&self.tree.nodes, self.geom(), &self.scroll.scrolls, &self.commit.virtuals, i)
        } else {
            [0.0, 0.0]
        };
        let stack_dy = f64::from(self.stack_row_dy(&self.tree.nodes, i));
        let ins = self.node_inset(n);
        let raw = self.node_target(i);
        let (local_x0, local_x1) = (ins[0], (raw[2] - raw[0]) - ins[2]);
        let layout = laid.view();
        let tw = text_width(layout.full_width()) / s_f32;
        let mut rel_x = f64::from(text_x_flow(spec, local_x0, local_x1, tw, layout, 1.0 / s_f32));
        if inp.single_line && (laid.single().is_some() || laid.custom().is_some()) {
            let prev = self.edit.single_line_scroll(&n.path);
            let off = single_line_offset(prev, inp, spec.display_str(Some(inp)), laid, redacted, &self.text, &self.edit, s_f32, (local_x1 - local_x0) * s_f32);
            rel_x -= f64::from(off) / s;
        }
        let local_h = f64::from(self.node_h(n)) - f64::from(ins[1]) - f64::from(ins[3]);
        let th = f64::from(text_height(spec, layout, s_f32)) / s;
        let extra_y = (local_h - th).max(0.0);
        let align_dy = match spec.cold.align_y {
            crate::Align::Start => 0.0,
            crate::Align::Center => extra_y * 0.5,
            crate::Align::End => extra_y,
        };
        let cx = f64::from(raw[0]) + sd[0] + f64::from(st_dx) + rel_x + lx;
        let cy = f64::from(raw[1]) + sd[1] + f64::from(st_dy) + stack_dy + f64::from(ins[1]) + align_dy + f64::from(bb.y0) / s;
        Some([cx, cy, f64::from(width_pt), h])
    }

    fn viewport_has_blocking_request(&self, vp_id: NodeId, vp_path: &str) -> bool {
        self.scroll.requests.keeps().any(|k| k.explicit && k.viewport == vp_path)
            || self.scroll.requests.reveals().any(|r| r.viewport == vp_path)
            || self.scroll.requests.glide_reveal_viewport() == Some(vp_id)
            || self.scroll.requests.glide_reveal().viewport() == Some(vp_path)
    }

    fn axis_owned_by_motion(&self, vp_id: NodeId, horizontal: bool) -> bool {
        if scroll_touch::TouchScroll::hold_for(self.pointer.touch_scroll(), vp_id, horizontal)
            != scroll_touch::TouchHold::None
        {
            return true;
        }
        let Some(st) = self.scroll.scrolls.get(&vp_id) else { return false };
        if horizontal {
            st.x.coast().abs() > 1.0
                || st.coast_elastic[0]
                || matches!(st.x.motion, XMotion::Glide { .. })
                || matches!(st.x.motion, XMotion::Wheel(c) if !c.done())
        } else {
            st.coast().abs() > 1.0
                || st.coast_elastic[1]
                || st.glide().is_some()
                || st.mode.wheel().is_some_and(|c| !c.done())
        }
    }

    fn reveal_targets_viewport(&self, v: usize, vp_path: &str, scope: Option<&str>, key: &str) -> bool {
        if scope.is_some_and(|sc| path_matches_selector(vp_path, sc)) {
            return true;
        }
        if path_matches_selector(vp_path, key) || self.scroll_viewport(key) == Some(v) {
            return true;
        }
        let in_v = |idx: usize| self.tree.contains_descendant(v, idx);
        if self.live_named(scope, key).is_some_and(in_v) {
            return true;
        }
        if key.rmatch_indices('/').any(|(at, _)| {
            self.live_named(Some(&key[..at]), &key[at + 1..]).is_some_and(in_v)
                || self.live_named(scope, &key[..at]).is_some_and(in_v)
        }) {
            return true;
        }
        self.commit.virtuals.iter().any(|(list_path, vl)| {
            vl.scroll_path == vp_path
                && element_path::in_scope(list_path, scope)
                && (vl.index_of(key).is_some()
                    || key.rmatch_indices('/').any(|(at, _)| {
                        vl.index_of(&key[..at]).is_some() || vl.index_of(&key[at + 1..]).is_some()
                    }))
        })
    }

    fn key_targets_viewport(&self, v: usize, vp_path: &str, key: &str, horizontal: bool) -> bool {
        if path_matches_selector(vp_path, key) { return true; }
        if !horizontal && self.scroll_viewport(key) == Some(v) { return true; }
        if let Some(idx) = self.live_named(None, key)
            && self.tree.contains_descendant(v, idx)
        {
            return true;
        }
        false
    }

    fn tx_targets_viewport_axis(&self, tx: Option<&Tx>, v: usize, horizontal: bool) -> bool {
        let Some(cold) = tx.and_then(Tx::cold) else { return false };
        let vp_path = self.tree.node(v).path.as_str();
        if horizontal {
            cold.scroll_offsets.iter().any(|r| {
                r.x.is_some()
                    && (self.key_targets_viewport(v, vp_path, &r.key, true)
                        || (r.anchor != ScrollKeyAnchor::None
                            && self.commit.virtuals.values().any(|vl| vl.horizontal && vl.scroll_path == vp_path)))
            }) || cold.scroll_flings.iter().any(|(k, [vx, _], _)| {
                vx.is_finite() && *vx != 0.0 && self.key_targets_viewport(v, vp_path, k, true)
            })
        } else {
            cold.scroll_bottom.iter().any(|(k, _)| self.key_targets_viewport(v, vp_path, k, false))
                || cold.scroll_pages.iter().any(|(k, _, _)| self.key_targets_viewport(v, vp_path, k, false))
                || cold.scroll_offsets.iter().any(|r| {
                    r.y.is_some()
                        && (self.key_targets_viewport(v, vp_path, &r.key, false)
                            || (r.anchor != ScrollKeyAnchor::None
                                && self.commit.virtuals.values().any(|vl| !vl.horizontal && vl.scroll_path == vp_path)))
                })
                || cold.scroll_flings.iter().any(|(k, [_, vy], _)| {
                    vy.is_finite() && *vy != 0.0 && self.key_targets_viewport(v, vp_path, k, false)
                })
        }
    }

    /// After an edit (or focus gain with `El::reveal_caret_on_focus(true)`), scrolls the focused
    /// field's enclosing scroll viewports on each axis just far enough to show the caret line, as
    /// a browser does for a textarea, leaving each viewport's `El::scroll_margin` like CSS
    /// `scroll-padding`.
    #[doc(hidden)] pub fn follow_caret(&mut self, app: &mut dyn AppDriver) {
        if self.focused_index().is_none()
            && let Some(path) = self.kbd.focus.owned().filter(|p| self.commit.virtual_inputs.contains_key(p))
        {
            self.reveal_row(app, &ScrollReveal::into_view(None, path), true, &[]);
            self.step_scroll(0.0);
        }
        if self.tree.has_released_text_layouts
            && let Some((fi, _, _)) = self.caret_browse_focus_in(&self.tree.nodes).or_else(|| self.selectable_focus_mounted())
        {
            self.ensure_text_layout(fi);
        }
        let follow_target = |rt: &Self| -> Option<(usize, [f32; 4])> {
            if let Some((fi, byte, affinity)) = rt.caret_browse_focus_in(&rt.tree.nodes) {
                return rt.caret_browse_node_rect(&rt.tree.nodes, fi, byte, affinity).map(|r| (fi, r));
            }
            if let Some(i) = rt.focused_index()
                && let Some(r) = rt.caret_rect(&rt.tree.nodes, i)
            {
                return Some((i, r));
            }
            let (fi, byte, affinity) = rt.selectable_focus_mounted()?;
            rt.caret_browse_node_rect(&rt.tree.nodes, fi, byte, affinity).map(|r| (fi, r))
        };
        let Some((i, mut r)) = follow_target(self) else { return };
        let mut scrolled = false;
        let mut scroll_mutated = false;
        for horizontal in [false, true] {
            let mut cur = Some(i);
            while let Some(v) = cur.and_then(|p| self.tree.node(p).parent().filter(|_| self.tree.node(p).above.is_none())) {
                cur = Some(v);
                if !(self.tree.node(v).scroll.is_some() && self.tree.node(v).scroll_axes.has(horizontal)) {
                    continue;
                }
                if scroll_mutated {
                    let Some((_, next_r)) = follow_target(self) else { return };
                    r = next_r;
                    scroll_mutated = false;
                }
                let a = usize::from(!horizontal);
                let sd = scrolled_delta_f64(&self.tree.nodes, &self.scroll.scrolls, &self.commit.virtuals, v);
                let vt = self.node_target(v);
                let mut start = (f64::from(vt[a]) + sd[a]) as f32;
                let mut end = start + (vt[a + 2] - vt[a]);
                if !horizontal {
                    let (clipped_start, clipped_end) = self.clip_visible_y(f64::from(start), f64::from(end));
                    start = clipped_start as f32;
                    end = clipped_end as f32;
                }
                let view = f64::from(end - start);
                let (at, len) = (f64::from(r[a] - start), f64::from(r[a + 2]));
                let margin = f64::from(self.tree.node(v).scroll_edges.margin);
                let delta = scroll_edge::reveal(0.0, at, len, view, margin);
                if delta == 0.0 { continue; }
                let id = self.tree.node(v).id;
                let stick = self.tree.node(v).scroll.is_some_and(|s| s.stick_bottom);
                let Some((cur, max, raw, rtl)) = self.scroll.scrolls.get(&id).map(|st| {
                    if horizontal {
                        let raw = (st.x.offset + st.x.toward(-delta)).clamp(0.0, st.x.max);
                        (st.x.offset, st.x.max, raw, st.x.flow == crate::el::Flow::Rtl)
                    } else {
                        let raw = (st.offset + delta).clamp(0.0, st.max);
                        (st.offset, st.max, raw, false)
                    }
                }) else { continue };
                let target = if (raw - cur).abs() > 1e-6 {
                    let eff_margin = margin.min(((view - len) / 2.0).max(0.0));
                    let (vis_lo, vis_hi) = if horizontal && rtl {
                        (cur - at + eff_margin, cur + view - at - len - eff_margin)
                    } else {
                        (cur + at + len + eff_margin - view, cur + at - eff_margin)
                    };
                    self.snap_reveal_target(v, horizontal, raw, (vis_lo, vis_hi), max)
                } else {
                    cur
                };
                let Some(st) = self.scroll.scrolls.get_mut(&id) else { continue };
                let moved = if horizontal {
                    let before = st.x.offset;
                    st.x.offset = target;
                    st.x.motion = XMotion::Rest;
                    (st.x.offset - before).abs() > 1e-6
                } else {
                    let before = st.offset;
                    st.drop_slack_away_from_end(target);
                    st.offset = target;
                    st.land(stick);
                    let m = (st.offset - before).abs() > 1e-6;
                    scrolled |= m;
                    m
                };
                st.moved();
                if moved { st.note_source(crate::ScrollSource::Programmatic); }
                scroll_mutated = true;
            }
        }
        if scrolled && self.virtual_window_changed() {
            self.commit_virtual_scroll(app, &Tx::default());
            self.step_scroll(0.0);
        }
    }
}
