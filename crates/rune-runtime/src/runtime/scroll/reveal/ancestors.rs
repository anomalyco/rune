//! Multi-viewport reveal for `ScrollReveal::all_ancestors` (used by keyboard focus navigation
//! and assistive technology's `Action::ScrollIntoView`): after the innermost vertical and horizontal viewports place the
//! target, walk outward through every remaining enclosing scroll viewport so the target lands
//! inside the visible window.

use super::*;
use crate::runtime::motion::tracks::scrolling::scrolled_delta_f64_tree;
use crate::runtime::types::XMotion;

impl RuntimeCore {
    /// Parent of `i` in scroll-coordinate space, stopping at out-of-flow anchored overlays
    /// (`El::anchored` / `El::above`) so revealing inside a popover never scrolls the document
    /// underneath it.
    #[inline]
    pub(crate) fn scroll_parent(&self, i: usize) -> Option<usize> {
        let n = self.tree.node(i);
        n.parent().filter(|_| n.above.is_none())
    }

    /// Nearest enclosing vertical scroll viewport that actually translates node `i`.
    #[inline]
    pub(crate) fn scroll_viewport_y(&self, i: usize) -> Option<usize> {
        std::iter::successors(self.scroll_parent(i), |&p| self.scroll_parent(p))
            .find(|&p| {
                let n = self.tree.node(p);
                n.scroll.is_some() && n.scroll_axes.y()
            })
    }

    /// Nearest enclosing horizontal scroll viewport that actually translates node `i`.
    #[inline]
    pub(crate) fn scroll_viewport_x(&self, i: usize) -> Option<usize> {
        std::iter::successors(self.scroll_parent(i), |&p| self.scroll_parent(p))
            .find(|&p| {
                let n = self.tree.node(p);
                n.scroll.is_some() && n.scroll_axes.x()
            })
    }

    /// Clips a scrolled window-space span `[lo, hi]` to every scroll viewport strictly between
    /// `node` and `viewport` along `horizontal`, so already-clipped overflow never pulls an outer
    /// viewport.
    fn clip_span_to_inner_viewports(
        &self,
        node: usize,
        viewport: usize,
        horizontal: bool,
        project_glide: bool,
        mut lo: f64,
        mut hi: f64,
    ) -> (f64, f64) {
        let next = |i| if horizontal { self.scroll_viewport_x(i) } else { self.scroll_viewport_y(i) };
        let mut inner = next(node);
        while let Some(iv) = inner.filter(|&iv| iv != viewport) {
            let d = scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, iv);
            let rest = if project_glide { self.inner_glide_rest_delta(iv, viewport, horizontal) } else { 0.0 };
            let t = self.node_target(iv);
            let n = self.tree.node(iv);
            let (iv_lo, iv_hi) = if horizontal {
                let start = f64::from(t[0]) + d[0] + rest;
                (start, start + f64::from(self.node_w(n)))
            } else {
                let start = f64::from(t[1]) + d[1] + rest;
                (start, start + f64::from(self.node_h(n)))
            };
            let (clo, chi) = (lo.max(iv_lo), hi.min(iv_hi));
            if clo < chi || (lo == hi && clo == chi) {
                (lo, hi) = (clo, chi);
            } else if iv_lo < iv_hi {
                // Completely clipped outside `iv` (e.g. when a handler overrode `iv`'s scroll on
                // this axis): reveal `iv`'s visible window instead of pulling the outer viewport
                // past `iv` toward hidden overflow.
                (lo, hi) = (iv_lo, iv_hi);
            }
            inner = next(iv);
        }
        (lo, hi)
    }

    /// Records every ancestor scroll viewport of `target` that `cb_tx` asks to scroll (or halt)
    /// into `out`, scoped per viewport and per axis so scrolling one viewport (such as an outer
    /// vertical container or a horizontal shelf) never suppresses focus reveal on an untouched
    /// viewport or axis.
    fn record_scroll_overrides(&self, cb_tx: &Tx, target: usize, out: &mut ScrollReveal) {
        let Some(cold) = cb_tx.cold() else { return };
        if !cold.scrolls() {
            return;
        }
        let inside = |v: usize| crate::runtime::input::focus::path_inside(&self.tree, target, v);
        let ancestor_viewport_on = |selector: &str, want_x: bool, want_y: bool| -> Option<usize> {
            if !want_x && !want_y {
                return None;
            }
            if let Some(s) = std::iter::successors(self.tree.parent_of(target), |&p| self.tree.parent_of(p))
                .find(|&s| {
                    let n = self.tree.node(s);
                    n.scroll.is_some()
                        && n.named(selector)
                        && ((want_x && n.scroll_axes.x()) || (want_y && n.scroll_axes.y()))
                })
            {
                return Some(s);
            }
            self.scroll_viewport_on(selector, want_x, want_y).filter(|&v| inside(v))
        };
        for r in &cold.scroll_offsets {
            if r.anchor != scroll_offset::ScrollKeyAnchor::None {
                if let Some((v, horiz, _)) = self.anchor_offset(&r.key, r.y.unwrap_or(0.0), r.anchor)
                    && inside(v)
                {
                    out.skip_viewport(self.tree.node(v).id, horiz, !horiz);
                }
                continue;
            }
            let (want_x, want_y) = (r.x.is_some_and(|v| !v.is_nan()), r.y.is_some_and(|v| !v.is_nan()));
            if let Some(v) = ancestor_viewport_on(&r.key, want_x, want_y) {
                let n = self.tree.node(v);
                out.skip_viewport(n.id, want_x && n.scroll_axes.x(), want_y && n.scroll_axes.y());
            }
        }
        for (k, [vx, vy], _) in &cold.scroll_flings {
            let (vx, vy) = (
                super::super::fling::sanitize_fling_velocity(*vx),
                super::super::fling::sanitize_fling_velocity(*vy),
            );
            let (want_x, want_y) = if vx != 0.0 || vy != 0.0 {
                (vx != 0.0, vy != 0.0)
            } else {
                (true, true)
            };
            if let Some(v) = ancestor_viewport_on(k, want_x, want_y) {
                let n = self.tree.node(v);
                out.skip_viewport(n.id, want_x && n.scroll_axes.x(), want_y && n.scroll_axes.y());
            }
        }
        for (k, _) in &cold.scroll_bottom {
            if let Some(v) = ancestor_viewport_on(k, false, true) {
                out.skip_viewport(self.tree.node(v).id, false, true);
            }
        }
        for (k, ..) in &cold.scroll_pages {
            if let Some(v) = ancestor_viewport_on(k, false, true) {
                out.skip_viewport(self.tree.node(v).id, false, true);
            }
        }
        for (k, op) in &cold.scroll_holds {
            if op.is_some()
                && let Some(v) = ancestor_viewport_on(k, false, true)
            {
                out.skip_viewport(self.tree.node(v).id, false, true);
            }
        }
        for k in &cold.scroll_stops {
            if let Some(v) = ancestor_viewport_on(k, true, true) {
                let n = self.tree.node(v);
                out.skip_viewport(n.id, n.scroll_axes.x(), n.scroll_axes.y());
            }
        }
        let skip_chain = |out: &mut ScrollReveal, start: Option<usize>, r: &ScrollReveal, horizontal: bool| {
            let scope = r.scope.as_deref();
            let limit = if r.all_ancestors { usize::MAX } else { 1 };
            let next = |v| if horizontal { self.scroll_viewport_x(v) } else { self.scroll_viewport_y(v) };
            for v in std::iter::successors(start, |&v| next(v))
                .take_while(|&v| in_scope(&self.tree.node(v).path, scope))
                .take(limit)
            {
                if !inside(v) {
                    continue;
                }
                let id = self.tree.node(v).id;
                if horizontal {
                    out.skip_viewport(id, r.allows_x(id), false);
                } else {
                    out.skip_viewport(id, false, r.allows_y(id));
                }
            }
        };
        for r in &cold.scroll_to {
            let scope = r.scope.as_deref();
            if let Some(s) = scope
                && !std::iter::successors(Some(target), |&p| self.tree.parent_of(p))
                    .any(|p| self.tree.node(p).named(s))
            {
                continue;
            }
            if let Some((i, _, _)) = self.resolve_reveal_target(scope, &r.key, r.highlight.as_deref()) {
                if r.axes.x() {
                    skip_chain(out, self.scroll_viewport_x(i), r, true);
                }
                if r.axes.y() {
                    skip_chain(out, self.scroll_viewport_y(i), r, false);
                }
            } else if let Some((list, _)) = self.resolve_virtual_row(scope, &r.key) {
                if let Some(v) = self.tree.path_ids.get(list.scroll_path.as_str()).and_then(|&id| self.tree.slot_of_id(id)) {
                    if list.horizontal {
                        if r.axes.x() {
                            skip_chain(out, Some(v), r, true);
                        }
                    } else {
                        if r.axes.y() {
                            skip_chain(out, Some(v), r, false);
                        }
                        if r.axes.x() {
                            let start_x = if self.tree.node(v).scroll_axes.x() {
                                Some(v)
                            } else {
                                self.scroll_viewport_x(v)
                            };
                            skip_chain(out, start_x, r, true);
                        }
                    }
                }
            } else {
                // Unmounted virtual row key: treat as targeting `target`'s in-scope enclosing
                // viewport(s) on the reveal's axes.
                for p in std::iter::successors(self.tree.parent_of(target), |&p| self.tree.parent_of(p)) {
                    let n = self.tree.node(p);
                    if n.scroll.is_some() && in_scope(&n.path, scope) {
                        out.skip_viewport(
                            n.id,
                            r.allows_x(n.id) && n.scroll_axes.x(),
                            r.allows_y(n.id) && n.scroll_axes.y(),
                        );
                    }
                }
            }
        }
    }

    /// Applies per-viewport, per-axis handler scroll overrides from `txs` to focus reveal `r`,
    /// returning `None` when every enclosing scroll viewport of `target` is overridden on all of
    /// its axes.
    pub(crate) fn trim_focus_reveal(
        &self,
        mut r: ScrollReveal,
        target: usize,
        txs: &[&Tx],
    ) -> Option<ScrollReveal> {
        for tx in txs {
            self.record_scroll_overrides(tx, target, &mut r);
        }
        if r.skip_viewports.is_empty() {
            return Some(r);
        }
        let scope = r.scope.as_deref();
        let has_remaining = std::iter::successors(self.scroll_parent(target), |&p| self.scroll_parent(p))
            .any(|p| {
                let n = self.tree.node(p);
                n.scroll.is_some()
                    && in_scope(&n.path, scope)
                    && ((n.scroll_axes.x() && r.allows_x(n.id))
                        || (n.scroll_axes.y() && r.allows_y(n.id)))
            });
        has_remaining.then_some(r)
    }

    /// Moves reveals queued on `self.frame.pending` (from `Tx::focus_and_reveal`,
    /// `Tx::focus_next_in`, or focus callbacks) into `tx`. Explicit reveals land first so a
    /// scroll requested by the same handler or an `on_focus_change` callback wins over an
    /// automatic focus reveal on each viewport and axis it scrolls; focus reveals are also skipped
    /// when focus moved elsewhere or the target reveals its own caret
    /// (`El::reveal_caret_on_focus`).
    pub(crate) fn take_pending_reveals(&mut self, tx: &mut Tx) {
        let pending = self.frame.pending.take_cold(|c| &mut c.scroll_to);
        if pending.is_empty() {
            return;
        }
        let (focus, explicit): (Vec<_>, Vec<_>) = pending.into_iter().partition(|r| r.focus_ring);
        if !explicit.is_empty() {
            tx.cold_mut().scroll_to.extend(explicit);
        }
        if focus.is_empty() {
            return;
        }
        let mut kept = Vec::with_capacity(focus.len());
        for mut r in focus {
            if !self.kbd.focus.is(&r.key) {
                continue;
            }
            if let Some(target) = self.live(&r.key) {
                let reveal_caret = self.tree.node(target).input.as_ref().is_some_and(|i| i.reveal_caret_on_focus);
                if reveal_caret {
                    continue;
                }
                let Some(trimmed) = self.trim_focus_reveal(r, target, &[tx, &self.frame.pending]) else {
                    continue;
                };
                r = trimmed;
            }
            kept.push(r);
        }
        if !kept.is_empty() {
            tx.cold_mut().scroll_to.extend(kept);
        }
    }

    /// Expands logical `(start, end)` `margin` around `target` to clear any active explicit focus
    /// ring on `target` or an ancestor strictly inside `viewport` (including `Cx::focus_ring`,
    /// `El::focus_ring`, `El::focus_within_ring`, `El::focus_visible_within_ring`, and
    /// `El::focus_ring_for`), measured from the box of the element that draws the ring so that box
    /// stops at least `max(margin, reach)` from `viewport`'s edge. When an ancestor's box and that
    /// room cannot both fit in `spare` (`viewport - target_len`), `target` comes first: the ring's
    /// own reach is kept when it fits, and otherwise only a single fitting edge (if uniquely within
    /// `spare`) is kept.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_focus_ring_margin(
        &self,
        margin: (f64, f64),
        target: Option<usize>,
        viewport: usize,
        horizontal: bool,
        spare: f64,
        focus_ring: bool,
    ) -> (f64, f64) {
        let Some(target) = target.filter(|_| focus_ring) else {
            return margin;
        };
        let default_ring = self.commit.defaults.focus_ring.and_then(|_| self.default_ring_owner());
        let tt = self.node_target(target);
        let td = scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, target);
        let t_rest = self.inner_glide_rest_delta(target, viewport, horizontal);
        let (raw_lo, raw_hi) = if horizontal {
            (f64::from(tt[0]) + td[0] + t_rest, f64::from(tt[2].max(tt[0])) + td[0] + t_rest)
        } else {
            (f64::from(tt[1]) + td[1] + t_rest, f64::from(tt[3].max(tt[1])) + td[1] + t_rest)
        };
        let (t_lo, t_hi) = self.clip_span_to_inner_viewports(target, viewport, horizontal, true, raw_lo, raw_hi);
        let rtl = horizontal && matches!(self.tree.node(viewport).flow(), crate::el::Flow::Rtl);
        let (m_lo, m_hi) = if rtl {
            (margin.1.max(0.0), margin.0.max(0.0))
        } else {
            (margin.0.max(0.0), margin.1.max(0.0))
        };
        let spare = spare.max(0.0);
        let to_logical = |lo: f64, hi: f64| {
            let (ext_lo, ext_hi) = ((t_lo - lo).max(0.0), (hi - t_hi).max(0.0));
            if rtl { (ext_hi, ext_lo) } else { (ext_lo, ext_hi) }
        };
        let fit = |(s, e): (f64, f64), (cs, ce): (f64, f64)| {
            let (ns, ne) = (s.max(cs), e.max(ce));
            if ns + ne <= spare {
                (ns, ne)
            } else if ns + e <= spare && s + ne > spare {
                (ns, e)
            } else if s + ne <= spare && ns + e > spare {
                (s, ne)
            } else {
                (s, e)
            }
        };
        let (mut start, mut end) = margin;
        for j in std::iter::successors(Some(target), |&p| self.scroll_parent(p))
            .take_while(|&p| p != viewport)
        {
            if let Some(ol) = self.node_focus_ring(j, default_ring)
                && ol.width > 0.0
                && ol.width.is_finite()
                && ol.offset.is_finite()
                && ol.color.a > 0.0
            {
                let reach = f64::from(ol.width + ol.offset);
                if j == target {
                    let (r_lo, r_hi) = self.clip_span_to_inner_viewports(j, viewport, horizontal, true, raw_lo - reach, raw_hi + reach);
                    let (es, ee) = to_logical(r_lo, r_hi);
                    start = start.max(es);
                    end = end.max(ee);
                } else {
                    let jt = self.node_target(j);
                    let jd = scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, j);
                    let j_rest = self.inner_glide_rest_delta(j, viewport, horizontal);
                    let (b_lo, b_hi) = if horizontal {
                        (f64::from(jt[0]) + jd[0] + j_rest, f64::from(jt[2].max(jt[0])) + jd[0] + j_rest)
                    } else {
                        (f64::from(jt[1]) + jd[1] + j_rest, f64::from(jt[3].max(jt[1])) + jd[1] + j_rest)
                    };
                    let (r_lo, r_hi) = self.clip_span_to_inner_viewports(j, viewport, horizontal, true, b_lo - reach, b_hi + reach);
                    let (cb_lo, cb_hi) = self.clip_span_to_inner_viewports(j, viewport, horizontal, true, b_lo, b_hi);
                    // Keep the ring unclipped first, then widen so the box clears `viewport`'s own
                    // scroll margin (such as an edge fade) when that extra room also fits.
                    (start, end) = fit((start, end), to_logical(r_lo, r_hi));
                    (start, end) = fit((start, end), to_logical(r_lo.min(cb_lo - m_lo), r_hi.max(cb_hi + m_hi)));
                }
            }
        }
        (start, end)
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

        if r.axes.y() {
            let outer_y: Vec<NodeId> = std::iter::successors(self.scroll_viewport_y(target_idx), |&s| self.scroll_viewport_y(s))
                .take_while(|&s| in_scope(&self.tree.node(s).path, scope))
                .skip(1)
                .map(|s| self.tree.node(s).id)
                .collect();
            let last_y = outer_y.len().saturating_sub(1);
            for (idx, id) in outer_y.into_iter().enumerate() {
                if !r.allows_y(id) {
                    continue;
                }
                self.reveal_outer_y(app, r, id, idx == last_y, instant, released, exact_virtual);
            }
        }

        if r.axes.x() {
            let Some((target_idx, _, _)) = self.resolve_ancestor_target(scope, key, highlight, exact_virtual) else {
                return;
            };
            let outer_x: Vec<NodeId> = std::iter::successors(self.scroll_viewport_x(target_idx), |&v| self.scroll_viewport_x(v))
                .take_while(|&v| in_scope(&self.tree.node(v).path, scope))
                .skip(1)
                .map(|v| self.tree.node(v).id)
                .collect();
            for id in outer_x {
                if !r.allows_x(id) {
                    continue;
                }
                self.reveal_outer_x(app, r, id, instant, exact_virtual);
            }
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
        let target_dy = target_dy + if r.focus_ring { self.inner_glide_rest_delta(i, s, false) } else { 0.0 };
        // Clip the target's span to each inner vertical viewport so an oversized child does not
        // pull an outer viewport to reveal already-clipped overflow.
        let (lo, hi) = self.clip_span_to_inner_viewports(
            i,
            s,
            false,
            r.focus_ring,
            f64::from(y0) + target_dy,
            f64::from(y1.max(y0)) + target_dy,
        );

        let path = self.tree.node(s).path.to_string();
        let viewport = f64::from(self.node_h(self.tree.node(s)));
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
        let height = (hi - lo).max(0.0) + vis_cover;
        let margin = self.apply_focus_ring_margin(
            scroll_edge::reveal_margins_y(self.tree.node(s)),
            Some(i),
            s,
            false,
            vis_viewport - height,
            r.focus_ring,
        );

        let focus_curve = self.focus_reveal_curve(s, r.focus_ring, instant);
        let (cur, base, prev_glide) = {
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { return };
            st.max = max;
            let base = if focus_curve.is_some() { focus::glide_base_y(st, max) } else { st.offset };
            (st.offset, base, focus::prev_glide_y(st, max))
        };
        let top = (lo - vp_start) + cur - top_shift;
        let raw_offset = if r.focus_ring {
            scroll_edge::reveal_focus_sides(base, top, height, vis_viewport, margin)
        } else {
            scroll_edge::reveal_sides(base, top, height, vis_viewport, margin)
        }.clamp(0.0, max);
        if focus_curve.is_some() && prev_glide.is_some() && (raw_offset - base).abs() <= 0.5 {
            return;
        }
        let offset = if (raw_offset - base).abs() > 1e-6 {
            let (ms, me) = scroll_edge::clamp_reveal_margins(margin, height, vis_viewport);
            let vis_lo = top + height + me - vis_viewport;
            let vis_hi = top - ms;
            self.snap_reveal_target(s, false, raw_offset, (vis_lo, vis_hi), max)
        } else {
            base
        };
        if !offset.is_finite() {
            return;
        }
        if focus_curve.is_some() && prev_glide.is_some() {
            if (offset - base).abs() <= 0.5 {
                return;
            }
        } else if cur.is_finite() && (offset - cur).abs() <= 1e-6 {
            return;
        }
        self.interrupt_scroll_coast(Some((id, false)));
        self.scroll.cancel_viewport(&path, Some(id));
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            if let Some(curve) = focus_curve && (offset - cur).abs() > 0.5 {
                if detach {
                    st.release_pin();
                } else {
                    st.let_down = false;
                }
                focus::launch_focus_glide_y(st, curve, cur, offset, viewport, prev_glide, released.contains(&id));
            } else {
                if detach {
                    st.release_pin();
                } else {
                    st.halt();
                    st.let_down = false;
                }
                st.drop_slack_away_from_end(offset);
                st.offset = offset;
                st.mode = st.mode.to_rest();
                st.tween[1] = None;
                if detach && st.offset >= st.max - 0.5 {
                    st.let_down = true;
                }
                st.moved();
                if (offset - cur).abs() > 1e-6 {
                    st.note_source(crate::ScrollSource::Programmatic);
                }
            }
        }
        if self.virtual_window_changed() {
            self.commit_virtual_scroll(
                app,
                &Tx { commit: if instant || focus_curve.is_some() { Commit::Instant } else { Commit::Animate }, ..Tx::default() },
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
        let target_dx = target_dx + if r.focus_ring { self.inner_glide_rest_delta(i, v, true) } else { 0.0 };
        let (lo, hi) = self.clip_span_to_inner_viewports(
            i,
            v,
            true,
            r.focus_ring,
            f64::from(x0) + target_dx,
            f64::from(x1.max(x0)) + target_dx,
        );
        let width = (hi - lo).max(0.0);

        let (flow, margin, viewport) = {
            let view = self.tree.node(v);
            let vp = f64::from(self.node_w(view));
            let m = self.apply_focus_ring_margin(
                scroll_edge::reveal_margins_x(view),
                Some(i),
                v,
                true,
                vp - width,
                r.focus_ring,
            );
            (view.flow(), m, vp)
        };
        let vt = self.node_target(v);
        let [v_dx, _] = scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, v);
        let (vp_x0, vp_x1) = (f64::from(vt[0]) + v_dx, f64::from(vt[2]) + v_dx);
        let max = super::super::snap::clamp_max(self.scroll_overflow_x(v));
        let focus_curve = self.focus_reveal_curve(v, r.focus_ring, instant);
        let (cur, base, prev_glide, shift) = {
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { return };
            st.x.max = max;
            let base = if focus_curve.is_some() { focus::glide_base_x(st, max) } else { st.x.offset };
            (st.x.offset, base, focus::prev_glide_x(st, max), st.x.shift())
        };
        let (unscrolled_lo, unscrolled_hi) = (lo + shift, hi + shift);
        let left = match flow {
            crate::el::Flow::Ltr => unscrolled_lo - vp_x0,
            crate::el::Flow::Rtl => vp_x1 - unscrolled_hi,
        };
        let raw_offset = if r.focus_ring {
            scroll_edge::reveal_focus_sides(base, left, width, viewport, margin)
        } else {
            scroll_edge::reveal_sides(base, left, width, viewport, margin)
        }.clamp(0.0, max);
        if focus_curve.is_some() && prev_glide.is_some() && (raw_offset - base).abs() <= 0.5 {
            return;
        }
        let offset = if (raw_offset - base).abs() > 1e-6 {
            let (ms, me) = scroll_edge::clamp_reveal_margins(margin, width, viewport);
            let vis_lo = left + width + me - viewport;
            let vis_hi = left - ms;
            self.snap_reveal_target(v, true, raw_offset, (vis_lo, vis_hi), max)
        } else {
            base
        };
        if !offset.is_finite() {
            return;
        }
        if focus_curve.is_some() && prev_glide.is_some() {
            if (offset - base).abs() <= 0.5 {
                return;
            }
        } else if cur.is_finite() && (offset - cur).abs() <= 1e-6 {
            return;
        }
        self.interrupt_scroll_coast(Some((id, true)));
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            if let Some(curve) = focus_curve && (offset - cur).abs() > 0.5 {
                focus::launch_focus_glide_x(st, curve, cur, offset, viewport, prev_glide);
            } else {
                st.x.offset = offset;
                st.x.motion = XMotion::Rest;
                st.tween[0] = None;
                st.moved();
                if (offset - cur).abs() > 1e-6 {
                    st.note_source(crate::ScrollSource::Programmatic);
                }
            }
        }
        if self.virtual_window_changed() {
            self.commit_virtual_scroll(
                app,
                &Tx { commit: if instant || focus_curve.is_some() { Commit::Instant } else { Commit::Animate }, ..Tx::default() },
            );
        }
    }
}
