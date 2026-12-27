//! Multi-viewport reveal for `ScrollReveal::all_ancestors` (used by keyboard focus navigation
//! and assistive technology's `Action::ScrollIntoView`): after the innermost vertical and horizontal viewports place the
//! target, walk outward through every remaining enclosing scroll viewport so the target lands
//! inside the visible window.

use super::*;
use crate::runtime::motion::tracks::scrolling::scrolled_delta_f64_tree;
use crate::runtime::types::XMotion;

impl RuntimeCore {
    /// Expands `margin` to at least the outward reach (`width + offset`) of any active explicit
    /// focus ring on `target` or an ancestor strictly inside `viewport` (including
    /// `Cx::focus_ring`, `El::focus_ring`, `El::focus_within_ring`,
    /// `El::focus_visible_within_ring`, and `El::focus_ring_for`).
    pub(crate) fn apply_focus_ring_margin(
        &self,
        margin: (f64, f64),
        target: Option<usize>,
        viewport: usize,
        focus_ring: bool,
    ) -> (f64, f64) {
        let Some(target) = target.filter(|_| focus_ring) else {
            return margin;
        };
        let default_ring = self.commit.defaults.focus_ring.and_then(|_| self.default_ring_owner());
        let mut reach = 0.0_f64;
        for j in std::iter::successors(Some(target), |&p| self.tree.node(p).parent())
            .take_while(|&p| p != viewport)
        {
            if let Some(ol) = self.node_focus_ring(j, default_ring)
                && ol.width > 0.0
                && ol.width.is_finite()
                && ol.offset.is_finite()
                && ol.color.a > 0.0
            {
                reach = reach.max(f64::from((ol.width + ol.offset).max(0.0)));
            }
        }
        (margin.0.max(reach), margin.1.max(reach))
    }

    /// Scrolls every enclosing vertical and horizontal scroll viewport outside the innermost one
    /// (which [`Self::reveal_row_resolved`] and [`Self::reveal_row_x`] already placed) just far
    /// enough to reveal `r`'s target.
    pub(super) fn reveal_ancestor_viewports(
        &mut self,
        app: &mut dyn AppDriver,
        r: &ScrollReveal,
        instant: bool,
        released: &[NodeId],
        exact_virtual: Option<(&str, &str)>,
    ) {
        let (scope, key, highlight) = (r.scope.as_deref(), r.key.as_str(), r.highlight.as_deref());
        let Some((target_idx, _, _)) = self.resolve_ancestor_target(scope, key, highlight, exact_virtual) else {
            return;
        };

        let outer_y: Vec<NodeId> = std::iter::successors(self.viewport_of(target_idx), |&s| self.viewport_of(s))
            .take_while(|&s| in_scope(&self.tree.node(s).path, scope))
            .skip(1)
            .map(|s| self.tree.node(s).id)
            .collect();
        let last_y = outer_y.len().saturating_sub(1);
        for (idx, id) in outer_y.into_iter().enumerate() {
            self.reveal_outer_y(app, r, id, idx == last_y, instant, released, exact_virtual);
        }

        let Some((target_idx, _, _)) = self.resolve_ancestor_target(scope, key, highlight, exact_virtual) else {
            return;
        };
        let outer_x: Vec<NodeId> = std::iter::successors(self.tree.node(target_idx).parent(), |&p| {
            self.tree.node(p).parent()
        })
        .take_while(|&p| in_scope(&self.tree.node(p).path, scope))
        .filter(|&p| self.tree.node(p).scroll.is_some() && self.tree.node(p).scroll_axes.x())
        .skip(1)
        .map(|v| self.tree.node(v).id)
        .collect();
        for id in outer_x {
            self.reveal_outer_x(app, r, id, instant, exact_virtual);
        }
    }

    fn resolve_ancestor_target(
        &self,
        scope: Option<&str>,
        key: &str,
        highlight: Option<&str>,
        exact_virtual: Option<(&str, &str)>,
    ) -> Option<(usize, [f32; 4], bool)> {
        exact_virtual.map_or_else(
            || self.resolve_reveal_target(scope, key, highlight),
            |_| self.live(key).map(|i| (i, self.node_target(i), true)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn reveal_outer_y(
        &mut self,
        app: &mut dyn AppDriver,
        r: &ScrollReveal,
        id: NodeId,
        is_outermost: bool,
        instant: bool,
        released: &[NodeId],
        exact_virtual: Option<(&str, &str)>,
    ) {
        let (scope, key, highlight) = (r.scope.as_deref(), r.key.as_str(), r.highlight.as_deref());
        let Some((i, [_, y0, _, y1], _)) = self.resolve_ancestor_target(scope, key, highlight, exact_virtual) else {
            return;
        };
        let Some(s) = self.tree.slot_of_id(id) else { return };
        if self.tree.node(s).hidden() {
            return;
        }
        let [_, target_dy] = scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, i);
        let mut lo = f64::from(y0) + target_dy;
        let mut hi = f64::from(y1.max(y0)) + target_dy;
        // Clip the target's span to each inner vertical viewport so an oversized child does not
        // pull an outer viewport to reveal already-clipped overflow.
        let mut inner = self.viewport_of(i);
        while let Some(iv) = inner.filter(|&iv| iv != s) {
            let [_, iv_dy] = scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, iv);
            let iv_top = f64::from(self.node_target(iv)[1]) + iv_dy;
            let iv_bot = iv_top + f64::from(self.node_h(self.tree.node(iv)));
            let (clo, chi) = (lo.max(iv_top), hi.min(iv_bot));
            if clo < chi {
                (lo, hi) = (clo, chi);
            }
            inner = self.viewport_of(iv);
        }

        let path = self.tree.node(s).path.to_string();
        let viewport = f64::from(self.node_h(self.tree.node(s)));
        let margin = self.apply_focus_ring_margin(scroll_edge::reveal_margins_y(self.tree.node(s)), Some(i), s, r.focus_ring);
        let stick = self.tree.node(s).scroll.is_some_and(|sp| sp.stick_bottom);
        let detach = stick && released.contains(&id);
        let max = super::super::snap::clamp_max(self.scroll_overflow(s));
        let [_, s_dy] = scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, s);
        let vp_start = f64::from(self.node_target(s)[1]) + s_dy;
        let cover = self.stuck_cover_for(&path, scope, key, highlight).unwrap_or(0.0);
        let (top_inset, vis_viewport) = if is_outermost {
            let (inset, vis) = self.visible_viewport_band(vp_start, viewport);
            if vis > 0.0 { (inset, vis) } else { (0.0, viewport) }
        } else {
            (0.0, viewport)
        };
        let vis_cover = (cover - top_inset).max(0.0);
        let top_shift = top_inset + vis_cover;

        let cur = {
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { return };
            st.max = max;
            st.offset
        };
        let top = (lo - vp_start) + cur - top_shift;
        let height = (hi - lo).max(0.0) + vis_cover;
        let raw_offset = scroll_edge::reveal_sides(cur, top, height, vis_viewport, margin).clamp(0.0, max);
        let offset = if (raw_offset - cur).abs() > 1e-6 {
            let (ms, me) = scroll_edge::clamp_reveal_margins(margin, height, vis_viewport);
            let vis_lo = top + height + me - vis_viewport;
            let vis_hi = top - ms;
            self.snap_reveal_target(s, false, raw_offset, (vis_lo, vis_hi), max)
        } else {
            cur
        };
        if !offset.is_finite() || (cur.is_finite() && (offset - cur).abs() <= 1e-6) {
            return;
        }
        self.interrupt_scroll_coast(Some((id, false)));
        self.scroll.cancel_viewport(&path, Some(id));
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            if detach {
                st.release_pin();
            } else {
                st.halt();
                st.let_down = false;
            }
            st.drop_slack_away_from_end(offset);
            st.offset = offset;
            st.mode = st.mode.to_rest();
            if detach && st.offset >= st.max - 0.5 {
                st.let_down = true;
            }
            st.moved();
            st.note_source(crate::ScrollSource::Programmatic);
        }
        if self.virtual_window_changed() {
            self.commit_virtual_scroll(
                app,
                &Tx { commit: if instant { Commit::Instant } else { Commit::Animate }, ..Tx::default() },
            );
            if let Some(s_after) = self.tree.slot_of_id(id) {
                let max_after = super::super::snap::clamp_max(self.scroll_overflow(s_after));
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.max = max_after;
                    st.offset = scroll_offset::clamp_axis_offset(st.offset, max_after);
                }
            }
        }
    }

    fn reveal_outer_x(
        &mut self,
        app: &mut dyn AppDriver,
        r: &ScrollReveal,
        id: NodeId,
        instant: bool,
        exact_virtual: Option<(&str, &str)>,
    ) {
        let (scope, key, highlight) = (r.scope.as_deref(), r.key.as_str(), r.highlight.as_deref());
        let Some((i, [x0, _, x1, _], _)) = self.resolve_ancestor_target(scope, key, highlight, exact_virtual) else {
            return;
        };
        let Some(v) = self.tree.slot_of_id(id) else { return };
        if self.tree.node(v).hidden() {
            return;
        }
        let [target_dx, _] = scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, i);
        let mut lo = f64::from(x0) + target_dx;
        let mut hi = f64::from(x1.max(x0)) + target_dx;
        let mut up = self.tree.node(i).parent();
        while let Some(p) = up.filter(|&p| p != v) {
            let pn = self.tree.node(p);
            if pn.scroll.is_some() && pn.scroll_axes.x() {
                let [p_dx, _] = scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, p);
                let p_left = f64::from(self.node_target(p)[0]) + p_dx;
                let p_right = p_left + f64::from(self.node_w(pn));
                let (clo, chi) = (lo.max(p_left), hi.min(p_right));
                if clo < chi {
                    (lo, hi) = (clo, chi);
                }
            }
            up = pn.parent();
        }

        let (flow, margin, viewport) = {
            let view = self.tree.node(v);
            let m = self.apply_focus_ring_margin(scroll_edge::reveal_margins_x(view), Some(i), v, r.focus_ring);
            (view.flow(), m, f64::from(self.node_w(view)))
        };
        let vt = self.node_target(v);
        let [v_dx, _] = scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, v);
        let (vp_x0, vp_x1) = (f64::from(vt[0]) + v_dx, f64::from(vt[2]) + v_dx);
        let max = super::super::snap::clamp_max(self.scroll_overflow_x(v));
        let (cur, shift) = {
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { return };
            st.x.max = max;
            (st.x.offset, st.x.shift())
        };
        let (unscrolled_lo, unscrolled_hi) = (lo + shift, hi + shift);
        let left = match flow {
            crate::el::Flow::Ltr => unscrolled_lo - vp_x0,
            crate::el::Flow::Rtl => vp_x1 - unscrolled_hi,
        };
        let width = (hi - lo).max(0.0);
        let raw_offset = scroll_edge::reveal_sides(cur, left, width, viewport, margin).clamp(0.0, max);
        let offset = if (raw_offset - cur).abs() > 1e-6 {
            let (ms, me) = scroll_edge::clamp_reveal_margins(margin, width, viewport);
            let vis_lo = left + width + me - viewport;
            let vis_hi = left - ms;
            self.snap_reveal_target(v, true, raw_offset, (vis_lo, vis_hi), max)
        } else {
            cur
        };
        if !offset.is_finite() || (cur.is_finite() && (offset - cur).abs() <= 1e-6) {
            return;
        }
        self.interrupt_scroll_coast(Some((id, true)));
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.x.offset = offset;
            st.x.motion = XMotion::Rest;
            st.moved();
            st.note_source(crate::ScrollSource::Programmatic);
        }
        if self.virtual_window_changed() {
            self.commit_virtual_scroll(
                app,
                &Tx { commit: if instant { Commit::Instant } else { Commit::Animate }, ..Tx::default() },
            );
        }
    }
}
