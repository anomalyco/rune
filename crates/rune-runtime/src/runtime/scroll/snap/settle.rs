//! Post-step CSS Scroll Snap settlement (`settle_scroll_snaps`), layout/resize re-snapping, and
//! `El::on_scroll_snap` settle reporting.
use super::*;

fn axis_moving(st: &ScrollState, h: bool) -> bool {
    if h {
        !matches!(st.x.motion, XMotion::Rest) || st.coast_elastic[0]
    } else {
        matches!(st.mode, ScrollMode::Momentum { .. } | ScrollMode::Glide { .. } | ScrollMode::Wheel { .. })
            || st.coast_elastic[1]
    }
}

fn axis_in_flight(st: &ScrollState, id: NodeId, h: bool, touch: Option<TouchScroll>) -> bool {
    TouchScroll::hold_for(touch, id, h) != TouchHold::None
        || st.snap.pending(h) != PendingSnap::None
        || axis_moving(st, h)
}

fn apply_sync_hit(st: &mut ScrollState, h: bool, cur: f64, hit: Option<SnapHit>) -> bool {
    let Some(hit) = hit else {
        st.snap.set_target(h, None, None);
        return false;
    };
    let moved = (hit.offset - cur).abs() > 1e-6;
    if moved {
        if h { st.x.offset = hit.offset; } else { st.offset = hit.offset; }
        st.note_source(crate::ScrollSource::Programmatic);
    }
    st.snap.set_target(h, Some(hit.id), Some(hit.offset));
    moved
}

impl RuntimeCore {
    /// Whether an active continuous direct scroll gesture still owns viewport `id` on axis `h`.
    #[inline]
    fn continuous_scroll_holds(&self, id: NodeId, h: bool) -> bool {
        self.pointer.autoscroll_holds(id, h)
            || self.scroll.drag_edge.holds(id, h)
            || self.edit.selectable.edge.holds(id, h)
    }

    /// Whether any active scroll-snap viewport has a deferred snap ready to settle on the next
    /// frame (such as a continuous direct scroll gesture that just ended).
    #[doc(hidden)] pub fn has_due_scroll_snap(&mut self) -> bool {
        let lists = self.node_lists();
        if lists.scroll_snaps.is_empty() { return false; }
        for &i in &lists.scroll_snaps {
            if self.subtree_exiting(i) { continue; }
            let n = &self.tree.nodes[i];
            let (id, axes) = (n.id, n.scroll_axes);
            let Some(st) = self.scroll.scrolls.get(&id) else { continue };
            for h in [true, false] {
                if !axes.has(h) || !self.snap_axis_active(i, h) { continue; }
                let due = match st.snap.pending(h) {
                    PendingSnap::None | PendingSnap::Phased => false,
                    PendingSnap::From(_) | PendingSnap::Nearest => true,
                    PendingSnap::Held => !self.continuous_scroll_holds(id, h),
                };
                if due { return true; }
            }
        }
        false
    }

    /// Runs post-step scroll-snap settlement: deferred post-wheel/post-rebound glides, snap-glide
    /// resize tracking, and synchronous layout/resize re-snapping. Returns `(animating, moved)`.
    #[inline]
    #[doc(hidden)] pub fn settle_scroll_snaps(&mut self) -> (bool, bool) {
        if self.node_lists().scroll_snaps.is_empty() { return (false, false); }
        self.settle_scroll_snaps_cold()
    }

    #[cold]
    #[inline(never)]
    fn settle_scroll_snaps_cold(&mut self) -> (bool, bool) {
        let lists = self.node_lists();
        let (commit, touch, instant) = (self.commit.commit_gen(), self.pointer.touch_scroll(), self.reduced_motion || self.settled);
        let (mut animating, mut moved) = (false, false);

        for &i in &lists.scroll_snaps {
            if self.subtree_exiting(i) { continue; }
            let Some(sp) = self.tree.nodes[i].scroll else { continue };
            let (id, axes) = (self.tree.nodes[i].id, self.tree.nodes[i].scroll_axes);
            let (vw, vh) = self.node_size(&self.tree.nodes[i]); let view = [vw, vh];
            let snap_type = self.snap_spec(i).map_or(ScrollSnapType::None, |s| s.snap_type);
            if !snap_type.is_active() {
                if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.clear_targets(); st.snap.initialized = true; }
                continue;
            }
            let Some((max_x, max_y, initialized, layout_changed)) = self.scroll.scrolls.get(&id).map(|st| {
                let changed = !st.snap.initialized || st.snap.last_commit != commit || st.snap.last_view != view
                    || (st.snap.last_max[0] - st.x.max).abs() > 1e-4 || (st.snap.last_max[1] - st.max).abs() > 1e-4;
                (st.x.max, st.max, st.snap.initialized, changed)
            }) else { continue };

            let mut any_held = false;
            for h in [true, false] {
                if !axes.has(h) || !snap_type.snaps(h) { continue; }
                let (a, m, held) = self.settle_snap_axis(i, id, sp, snap_type, h, if h { max_x } else { max_y }, initialized, layout_changed, touch, instant);
                animating |= a;
                moved |= m;
                any_held |= held;
            }
            if !any_held && let Some(st) = self.scroll.scrolls.get_mut(&id) {
                st.snap.initialized = true;
                st.snap.last_commit = commit;
                st.snap.last_view = view;
                st.snap.last_max = [max_x, max_y];
            }
        }
        (animating, moved)
    }

    #[allow(clippy::too_many_arguments)]
    fn settle_snap_axis(
        &mut self, i: usize, id: NodeId, sp: crate::ScrollSpec, snap_type: ScrollSnapType, h: bool,
        max: f64, initialized: bool, layout_changed: bool, touch: Option<TouchScroll>, instant: bool,
    ) -> (bool, bool, bool) {
        match TouchScroll::hold_for(touch, id, h) {
            TouchHold::Active(_) => return (false, false, true),
            TouchHold::Coasting => {
                if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.set_was_coasting(h, true); }
                return (false, false, false);
            }
            TouchHold::None => {}
        }
        if let Some(st) = self.scroll.scrolls.get_mut(&id)
            && st.coast_elastic[if h { 0 } else { 1 }]
        {
            st.snap.set_was_coasting(h, true);
            return (false, false, false);
        }
        let Some((cur, pending, was_coasting, is_snap_glide, moving, prev_target, prev_settled, pinned, cross)) = self.scroll.scrolls.get(&id).map(|st| {
            let sg = if h { matches!(st.x.motion, XMotion::Glide { snap: true, .. }) } else { matches!(st.mode, ScrollMode::Glide { to: GlideTo::Snap(_), .. }) };
            (axis_cur_max(st, h).0, st.snap.pending(h), st.snap.was_coasting(h), sg, axis_moving(st, h), st.snap.target(h), st.snap.settled(h), !h && sp.stick_bottom && st.pinned(), self.cross_axis_state(i, h, st))
        }) else { return (false, false, false) };

        if pending == PendingSnap::Phased || (pending == PendingSnap::Held && self.continuous_scroll_holds(id, h)) {
            return (false, false, true);
        }
        if pending != PendingSnap::None {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.set_pending(h, PendingSnap::None); }
            let strategy = match pending {
                PendingSnap::From(origin) if (cur - origin).abs() > 1e-6 => {
                    SnapStrategy::EndAndDirection { start: origin, intended: cur, dir: (cur - origin).signum() }
                }
                _ => SnapStrategy::Nearest { intended: cur },
            };
            let (a, m) = self.apply_snap_settle(i, id, h, cur, max, strategy, prev_target, cross, instant, sp.stick_bottom);
            return (a, m, false);
        }
        if moving {
            if layout_changed && is_snap_glide
                && let Some(tid) = prev_target
                && let Some(hit) = self.candidate_for_node(i, tid, h, max, prev_settled.unwrap_or(cur), None)
                && let Some(st) = self.scroll.scrolls.get_mut(&id)
            {
                st.snap.set_target(h, Some(hit.id), Some(hit.offset));
                if h {
                    if let XMotion::Glide { aim, .. } = &mut st.x.motion { *aim = hit.offset; }
                } else if let ScrollMode::Glide { to: GlideTo::Snap(aim), .. } = &mut st.mode {
                    *aim = hit.offset;
                }
            }
            return (false, false, false);
        }
        if was_coasting {
            let keep_reduced = self.scroll.scrolls.get_mut(&id).is_some_and(|st| {
                st.snap.set_was_coasting(h, false);
                std::mem::take(&mut st.coast_keep_reduced[usize::from(!h)])
            });
            let settle_instant = (self.reduced_motion && !keep_reduced) || self.settled;
            let (a, m) = self.apply_snap_settle(i, id, h, cur, max, SnapStrategy::Nearest { intended: cur }, prev_target, cross, settle_instant, sp.stick_bottom);
            if a && let Some(st) = self.scroll.scrolls.get_mut(&id) {
                st.fling_snap[usize::from(!h)] = true;
            }
            return (a, m, false);
        }
        if layout_changed && !pinned {
            let keep_prev = snap_type.is_mandatory()
                || (prev_target.is_some() && prev_settled.is_some_and(|s| (cur - s).abs() <= SETTLE_EPS));
            if keep_prev {
                let cross_check = if snap_type.snaps(!h) { None } else { cross };
                let hit = prev_target
                    .and_then(|tid| self.candidate_for_node(i, tid, h, max, cur, cross_check))
                    .or_else(|| self.resolve_snap_axis(i, h, max, SnapStrategy::Nearest { intended: cur }, prev_target, cross));
                let moved = self.scroll.scrolls.get_mut(&id).is_some_and(|st| apply_sync_hit(st, h, cur, hit));
                return (false, moved, false);
            } else if !initialized {
                // Proximity initial mount: preserve initial offset, record only if already aligned.
                let aligned = self.resolve_snap_axis(i, h, max, SnapStrategy::Nearest { intended: cur }, None, cross)
                    .filter(|hit| (hit.offset - cur).abs() <= SETTLE_EPS);
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.snap.set_target(h, aligned.map(|hit| hit.id), aligned.map(|hit| hit.offset));
                }
            }
        }
        (false, false, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_snap_settle(
        &mut self, i: usize, id: NodeId, h: bool, cur: f64, max: f64, strategy: SnapStrategy,
        preferred: Option<NodeId>, cross: Option<(f64, f64)>, instant: bool, stick: bool,
    ) -> (bool, bool) {
        let hit = self.resolve_snap_axis(i, h, max, strategy, preferred, cross);
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { return (false, false) };
        let Some(hit) = hit else { st.snap.set_target(h, None, None); return (false, false); };
        st.snap.set_target(h, Some(hit.id), Some(hit.offset));
        let delta = (hit.offset - cur).abs();
        if delta <= LAND_EPS || instant {
            if delta > 1e-6 {
                land_axis_snap(st, h, hit.offset, stick);
                st.note_source(crate::ScrollSource::Programmatic);
                return (false, true);
            }
            return (false, false);
        }
        glide_axis_snap(st, h, 0.0, hit.offset);
        (true, false)
    }

    /// Resolves the settled snapped child `NodeId` for viewport `i` without allocating.
    fn current_snapped_node(&self, i: usize, st: &ScrollState) -> Option<NodeId> {
        let vspec = self.snap_spec(i)?;
        if !vspec.snap_type.is_active() { return None; }
        let vn = &self.tree.nodes[i];
        let (sx, sy) = (vn.scroll_axes.x() && vspec.snap_type.snaps_x(), vn.scroll_axes.y() && vspec.snap_type.snaps_y());
        let match_axis = |h: bool| -> Option<NodeId> {
            let (cur, max) = axis_cur_max(st, h);
            let cross = self.cross_axis_state(i, h, st);
            let cached = st.snap.target(h);
            if let Some(tid) = cached && self.candidate_for_node(i, tid, h, max, cur, cross).is_some_and(|hit| (hit.offset - cur).abs() <= SETTLE_EPS) {
                return Some(tid);
            }
            self.resolve_snap_axis(i, h, max, SnapStrategy::Nearest { intended: cur }, cached, cross)
                .filter(|hit| (hit.offset - cur).abs() <= SETTLE_EPS)
                .map(|hit| hit.id)
        };
        match (sx, sy) {
            (true, true) => {
                let vt = self.node_target(i);
                let pad = vspec.effective_padding(vn.scroll_edges.margin);
                let (px, py) = (axis_snapport(vt, pad, vn.flow(), true), axis_snapport(vt, pad, vn.flow(), false));
                let cx = if st.x.offset.is_finite() { st.x.offset.clamp(0.0, st.x.max.max(0.0)) } else { 0.0 };
                let cy = if st.offset.is_finite() { st.offset.clamp(0.0, st.max.max(0.0)) } else { 0.0 };
                let mut joint: Option<(NodeId, f64)> = None;
                self.visit_snap_candidates(i, |j, cspec| {
                    if cspec.align_x == ScrollSnapAlign::None || cspec.align_y == ScrollSnapAlign::None { return; }
                    let cn = &self.tree.nodes[j];
                    let v_origin = self.virtual_layout_origin_between(j, i);
                    let ct = self.node_target(j);
                    let ax = axis_snap_area_shifted(vt, ct, cspec.margin, vn.flow(), true, v_origin);
                    let ay = axis_snap_area_shifted(vt, ct, cspec.margin, vn.flow(), false, v_origin);
                    if !cross_overlaps(px, cx, ax) || !cross_overlaps(py, cy, ay) { return; }
                    let (Some((ox, _)), Some((oy, _))) = (
                        snap_target_offset(px, ax, cspec.align_x, st.x.max, cx, true),
                        snap_target_offset(py, ay, cspec.align_y, st.max, cy, true),
                    ) else { return };
                    let (dx, dy) = ((ox - st.x.offset).abs(), (oy - st.offset).abs());
                    if dx <= SETTLE_EPS && dy <= SETTLE_EPS && joint.is_none_or(|(_, b)| dx + dy + TIE_EPS < b) {
                        joint = Some((cn.id, dx + dy));
                    }
                });
                joint.map(|(id, _)| id).or_else(|| {
                    let first = st.snap.last_axis_x;
                    match_axis(first).or_else(|| match_axis(!first))
                })
            }
            (true, false) => match_axis(true),
            (false, true) => match_axis(false),
            (false, false) => None,
        }
    }

    /// Queues `Action::ScrollSnap` for each settled scroll-snap viewport whose snapped child key
    /// changed (and once after initial layout). Zero allocations when unchanged.
    #[inline]
    #[doc(hidden)] pub fn report_scroll_snap(&mut self) -> bool {
        if self.node_lists().scroll_snaps.is_empty() { return false; }
        self.report_scroll_snap_cold()
    }

    #[cold]
    #[inline(never)]
    fn report_scroll_snap_cold(&mut self) -> bool {
        let lists = self.node_lists();
        let touch = self.pointer.touch_scroll();
        let mut queued = false;
        for &i in &lists.scroll_snaps {
            if self.subtree_exiting(i) { continue; }
            let n = &self.tree.nodes[i];
            if !n.handlers.get().is_some_and(|h| h.on_scroll_snap.is_some()) { continue; }
            let (id, axes) = (n.id, n.scroll_axes);
            let Some(st) = self.scroll.scrolls.get(&id) else { continue };
            if (axes.x() && axis_in_flight(st, id, true, touch)) || (axes.y() && axis_in_flight(st, id, false, touch)) {
                continue;
            }
            let current_key = self.current_snapped_node(i, st)
                .and_then(|sid| self.tree.node_index.get(&sid).copied())
                .and_then(|idx| self.tree.nodes[idx].key.as_deref());
            if matches!(&st.snap.reported, Some(prev) if prev.as_deref() == current_key) { continue; }
            let key_rc: Option<Rc<str>> = current_key.map(Rc::from);
            let path = self.tree.nodes[i].path.clone();
            if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.reported = Some(key_rc.clone()); }
            self.frame.queue.push(Action::ScrollSnap(path, key_rc));
            queued = true;
        }
        queued
    }
}
