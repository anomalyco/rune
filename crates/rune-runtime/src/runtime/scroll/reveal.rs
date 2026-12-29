//! `Tx::scroll_into_view` and `Tx::scroll_center`: revealing or centring a keyed element,
//! virtual row or `TextHighlight` inside its scroll viewport.
use super::*;
use crate::el::virtual_list::VirtualList;

mod ancestors;
pub(crate) mod focus;
#[doc(hidden)] pub mod glide;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use glide::GLIDE_SETTLE_PASSES;
#[doc(hidden)] pub use glide::{GlideRevealEffect, GlideRevealEvent, GlideRevealState, step_glide_reveal};

#[doc(hidden)] pub use rune_el::runtime::scroll_reveal::ScrollReveal;

/// Whether virtual list `list_path` matches a scope prefix `scope` from a key path: exact
/// path, `/`-aligned encoded path suffix, or keyed-ancestor suffix (skipping unkeyed `#n`
/// segments and decoding escaped keys).
fn list_matches_scope(list_path: &str, scope: &str) -> bool {
    if scope.is_empty() {
        return false;
    }
    list_path == scope
        || list_path.strip_suffix(scope).is_some_and(|head| head.ends_with('/'))
        || element_path::keyed_suffix_matches(list_path, scope)
}

/// Resolves one candidate row key against `list`, accepting either the raw row key or its
/// escaped path segment (`#!...`).
fn row_index(list: &VirtualList, candidate: &str) -> Option<usize> {
    list.index_of(candidate).or_else(|| {
        candidate
            .starts_with("#!")
            .then(|| element_path::decode_key_segment(candidate))
            .flatten()
            .and_then(|decoded| list.index_of(&decoded))
    })
}

/// Resolves a scroll selector `key` (within optional ancestor `scope`) against unmounted
/// virtual `lists` (`(list_path, list)` in tree order), returning `(list_index, row_index)`.
///
/// Direct row matches (plain key or `scope/row`) take precedence over descendant-path matches
/// (`scope/row/mark`, then `row/mark`) so a scoped row in a later list beats an earlier list
/// whose row key happens to equal that scope name.
#[doc(hidden)] pub fn resolve_virtual_row_in(
    lists: &[(&str, &VirtualList)],
    scope: Option<&str>,
    key: &str,
) -> Option<(usize, usize)> {
    if key.is_empty() {
        return None;
    }
    let allowed = |&(path, list): &(&str, &VirtualList)| {
        in_scope(path, scope) && in_scope(&list.scroll_path, scope)
    };

    // Pass 1: plain row key (`"row"`, including row keys containing `/`) or scoped row path
    // (`"scope/row"`, including multi-segment scopes, full paths and escaped segments).
    for (list_idx, entry @ &(path, list)) in lists.iter().enumerate() {
        if !allowed(entry) {
            continue;
        }
        if let Some(row_idx) = list.index_of(key) {
            return Some((list_idx, row_idx));
        }
        if let Some(row_idx) = key.rmatch_indices('/').find_map(|(at, _)| {
            let (prefix, row_key) = (&key[..at], &key[at + 1..]);
            list_matches_scope(path, prefix).then(|| row_index(list, row_key))?
        }) {
            return Some((list_idx, row_idx));
        }
    }

    // Pass 2: scoped descendant path (`"scope/row/mark"`, for an element or `TextHighlight`
    // inside `row`). Longest row key wins when row keys contain `/`.
    for (list_idx, entry @ &(path, list)) in lists.iter().enumerate() {
        if !allowed(entry) {
            continue;
        }
        if let Some(row_idx) = key.rmatch_indices('/').find_map(|(at, _)| {
            let (prefix, after) = (&key[..at], &key[at + 1..]);
            if !list_matches_scope(path, prefix) {
                return None;
            }
            after.rmatch_indices('/').find_map(|(end, _)| row_index(list, &after[..end]))
        }) {
            return Some((list_idx, row_idx));
        }
    }

    // Pass 3: unscoped descendant path (`"row/mark"`). Longest row key wins when row keys
    // contain `/`.
    for (list_idx, entry @ &(_, list)) in lists.iter().enumerate() {
        if !allowed(entry) {
            continue;
        }
        if let Some(row_idx) = key.rmatch_indices('/').find_map(|(at, _)| row_index(list, &key[..at])) {
            return Some((list_idx, row_idx));
        }
    }

    None
}

/// The offset that centres `[top, top + height)` in the viewport, or that scrolls it into view
/// from `offset`, before clamping.
#[doc(hidden)] pub fn place(center: bool, offset: f64, top: f64, height: f64, viewport: f64, margin: (f64, f64)) -> f64 {
    if center {
        (top - ((viewport - height) * 0.5).max(0.0)).max(0.0)
    } else {
        scroll_edge::reveal_sides(offset, top, height, viewport, margin)
    }
}

impl RuntimeCore {
    /// Intersects a vertical screen span `[start, end]` (in view points) with the host's
    /// unobstructed visual viewport (`visual_viewport_y`, else `0..viewport.1 - keyboard_inset`
    /// converted to view points). Returns `(start, end)` unchanged when no inset is active, any
    /// bound is non-finite, or the intersection is empty (for example when the soft keyboard
    /// covers the entire viewport).
    #[doc(hidden)] pub fn clip_visible_y(&self, start: f64, end: f64) -> (f64, f64) {
        if !start.is_finite() || !end.is_finite() {
            return (start, end);
        }
        let zoom = f64::from(self.host.zoom().max(1e-3));
        let band = self.host.visual_viewport_y
            .map(|(top, bottom)| (f64::from(top) / zoom, f64::from(bottom) / zoom))
            .or_else(|| {
                let kb = f64::from(self.host.keyboard_inset());
                (kb > 0.0).then(|| (0.0, (f64::from(self.viewport.1) - kb / zoom).max(0.0)))
            });
        let Some((vis_top, vis_bottom)) = band else { return (start, end) };
        if !vis_top.is_finite() || !vis_bottom.is_finite() {
            return (start, end);
        }
        let clipped_start = start.max(vis_top);
        let clipped_end = end.min(vis_bottom);
        if clipped_end > clipped_start {
            (clipped_start, clipped_end)
        } else {
            (start, end)
        }
    }

    /// Returns `(top_inset, visible_height)` in view points for a scroll viewport spanning
    /// `[start, start + height)` after intersecting with [`Self::clip_visible_y`]. Returns
    /// `(0.0, height)` untouched when no clipping applies, any input is non-finite/non-positive,
    /// or the intersection is empty.
    #[doc(hidden)] pub fn visible_viewport_band(&self, start: f64, height: f64) -> (f64, f64) {
        if !start.is_finite() || !height.is_finite() || height <= 0.0 {
            return (0.0, height);
        }
        let end = start + height;
        let (vis_start, vis_end) = self.clip_visible_y(start, end);
        if vis_start == start && vis_end == end {
            (0.0, height)
        } else {
            (vis_start - start, vis_end - vis_start)
        }
    }

    /// Scrolls so row or highlight `r.key` shows, or sits centred when `r.center`. A virtual row
    /// placed by estimates may measure differently once mounted, along with the rows around it,
    /// so this places it again from what the commit measured until it stays put. Long-jump
    /// animated virtual reveals jump straight to the glide launch point and refine against exact
    /// measured geometry once the glide enters the destination overscan window (`GlideRevealState`).
    #[doc(hidden)] pub fn reveal_row(&mut self, app: &mut dyn AppDriver, r: &ScrollReveal, instant: bool, released: &[NodeId]) {
        self.hydrate_virtual_prefixes_for_reveal(app, r);
        self.reveal_row_resolved(app, r, instant, released, None);
    }

    #[doc(hidden)] pub fn reveal_row_resolved(&mut self, app: &mut dyn AppDriver, r: &ScrollReveal, instant: bool, released: &[NodeId], exact_virtual: Option<(&str, &str)>) {
        let (scope, key, highlight) = (r.scope.as_deref(), r.key.as_str(), r.highlight.as_deref());
        self.resolve_stale_virtuals_for_reveal(app, scope, key);
        let allow = !instant && !self.reduced_motion && !self.settled;
        let explicit_glide = r.axes.y() && scroll_offset::reveal_glide_curve(r, allow).is_some();
        let focus_curve = (r.axes.y() && !explicit_glide && r.focus_ring && allow)
            .then(|| self.focus_reveal_y_curve(r, exact_virtual))
            .flatten();
        let glide = explicit_glide || focus_curve.is_some();
        if r.axes.y() {
            if explicit_glide && r.glide.is_none_or(|g| g.uses_pre_jump() && !g.is_hand()) && self.try_begin_glide_reveal(app, r, released) {
                return;
            }
            let (mut window, was) = self.reveal_row_once(app, r, true, instant || glide, !glide, released, exact_virtual, focus_curve.is_some());
            for _ in 0..8 {
                if !window { break; }
                window = self.reveal_row_once(app, r, false, instant || glide, !glide, released, exact_virtual, false).0;
            }
            if glide {
                self.finish_reveal_y_glide(app, r, was, focus_curve, released);
            } else if let Some(Was { id, .. }) = was {
                let clamped = self.scroll.scrolls.get_mut(&id).is_some_and(|st| {
                    let to = scroll_offset::clamp_axis_offset(st.offset, st.max);
                    let moved = (to - st.offset).abs() > 1e-6;
                    if moved {
                        st.offset = to;
                        st.note_source(crate::ScrollSource::Programmatic);
                    }
                    moved
                });
                if clamped && self.virtual_viewport_uncovered() {
                    let mut vtx = Tx { commit: if instant { Commit::Instant } else { Commit::Animate }, ..Tx::default() };
                    vtx.cold_mut().full_virtual_window = true;
                    self.commit_virtual_scroll(app, &vtx);
                    if let Some(i) = self.tree.slot_of_id(id) {
                        let max = super::snap::clamp_max(self.scroll_overflow(i));
                        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                            st.max = max;
                            st.offset = scroll_offset::clamp_axis_offset(st.offset, max);
                        }
                    }
                }
            }
        }
        let other_instant = if r.focus_ring { instant } else { instant || glide };
        if r.axes.x() {
            self.reveal_row_x(app, scope, key, highlight, other_instant, exact_virtual, r.focus_ring);
        }
        if r.all_ancestors { self.reveal_ancestor_viewports(app, r, other_instant, released, exact_virtual); }
    }

    /// Cancels any active long-jump glide reveal and companion `sticky::Reveal` targeting `id`.
    #[inline]
    #[doc(hidden)] pub fn cancel_glide_reveal_for(&mut self, id: NodeId) {
        let path = self.tree.slot_of_id(id).map(|i| self.tree.node(i).path.as_str());
        let _ = self.scroll.requests.cancel_reveal_for_viewport(id, path);
    }

    /// Cancels any active glide reveal and companion `sticky::Reveal` on `id`, and halts any
    /// programmatic glide left running toward an unrefined estimate.
    #[doc(hidden)] pub fn cancel_and_halt_glide_reveal_for(&mut self, id: NodeId) {
        let path = self.tree.slot_of_id(id).map(|i| self.tree.node(i).path.as_str());
        if self.scroll.requests.cancel_reveal_for_viewport(id, path)
            && let Some(st) = self.scroll.scrolls.get_mut(&id)
            && matches!(st.mode, ScrollMode::Glide { direct: false, .. })
        {
            st.halt();
        }
    }

    /// Advances an active long-jump animated reveal (`GlideRevealState`) once per frame after
    /// `step_scroll`: transitions `Approaching -> SettlingExact` upon entering the destination
    /// overscan window and refines `GlideTo` against measured geometry.
    #[doc(hidden)] pub fn step_glide_reveal(&mut self, app: &mut dyn AppDriver) -> bool {
        let Some(id) = self.scroll.requests.glide_reveal_viewport() else {
            return false;
        };
        let Some(s_idx) = self.tree.slot_of_id(id) else {
            self.cancel_glide_reveal_for(id);
            return false;
        };
        if self.tree.node(s_idx).hidden() || self.subtree_exiting(s_idx) {
            self.cancel_glide_reveal_for(id);
            return false;
        }
        let viewport_h = f64::from(self.node_h(self.tree.node(s_idx)));
        let Some((offset, mode)) = self.scroll.scrolls.get(&id).map(|st| (st.offset, st.mode)) else {
            self.cancel_glide_reveal_for(id);
            return false;
        };
        if !matches!(mode, ScrollMode::Glide { direct: false, .. } | ScrollMode::Rest(_)) {
            self.cancel_glide_reveal_for(id);
            return false;
        }
        if self.reduced_motion || self.settled {
            if let Some((reveal, detached)) = self.scroll.requests.take_glide_reveal() {
                let released: &[NodeId] = if detached { &[id] } else { &[] };
                self.reveal_row(app, &reveal, true, released);
            }
            return false;
        }
        let effects = self.scroll.requests.step_glide_reveal(GlideRevealEvent::Tick {
            offset,
            viewport_h,
            gliding: mode.glide().is_some(),
            frame: self.frame.frame_seq,
        });
        let mut armed = false;
        for effect in effects {
            if matches!(effect, GlideRevealEffect::RefineExact) {
                armed |= self.refine_glide_reveal(app, id);
            }
        }
        armed || !self.scroll.requests.glide_reveal_is_idle()
    }

    fn try_begin_glide_reveal(&mut self, app: &mut dyn AppDriver, r: &ScrollReveal, released: &[NodeId]) -> bool {
        self.materialize_deferred_for_reveal(r.scope.as_deref(), &r.key, r.highlight.as_deref());
        let Some(g) = self.resolve_reveal_geometry(r, None) else { return false };
        if !g.estimated || !g.viewport.is_finite() || g.viewport <= 0.0 {
            return false;
        }
        // Keep another viewport's in-flight glide reveal intact: fall back to synchronous placement.
        if self.scroll.requests.glide_reveal_viewport().is_some_and(|active| active != g.id) {
            return false;
        }
        let Some((start, v0, pinned)) = self.scroll.scrolls.get(&g.id).map(|st| (st.offset, st.glide(), st.pinned())) else {
            return false;
        };
        let reach = scroll_bottom::GLIDE_REACH * g.viewport;
        let est_end = scroll_offset::place_reveal(r.align, r.center, r.focus_ring, start, g.top, g.height, g.vis_viewport, g.margin).clamp(0.0, g.max);
        if !start.is_finite() || !est_end.is_finite() || (est_end - start).abs() <= reach || (est_end - start).abs() <= 0.5 {
            return false;
        }
        let detach = g.stick && released.contains(&g.id);
        let detached = released.contains(&g.id);
        let laid_max = super::snap::clamp_max(g.laid_end - g.viewport);
        let laid_to = scroll_offset::place_reveal(r.align, r.center, r.focus_ring, start, g.laid_top, g.laid_h, g.vis_viewport, g.margin).clamp(0.0, laid_max);
        let at_end = !detach && g.stick && (pinned || est_end >= g.max - 0.5) && laid_to >= laid_max - 0.5;
        let launch = start.clamp(est_end - reach, est_end + reach).clamp(0.0, g.max);

        if r.unless_visible {
            self.scroll.cancel_viewport(&g.path, Some(g.id));
        }
        self.scroll.requests.step(requests::Event::Arrive(requests::Request::Reveal(sticky::Reveal {
            scope: r.scope.clone(),
            key: r.key.clone(),
            highlight: r.highlight.clone(),
            viewport: g.path.clone(),
            center: r.center,
            align: r.align,
            detach,
            at_end,
            focus: r.focus_ring,
        })));
        let effects = self.scroll.requests.step_glide_reveal(GlideRevealEvent::BeginApproach {
            id: g.id,
            viewport: g.path,
            reveal: r.clone(),
            detached,
            estimated_end: est_end,
        });
        for effect in effects {
            let GlideRevealEffect::Launch { estimated_end, detached } = effect else { continue };
            self.interrupt_scroll_coast(Some((g.id, false)));
            let Some(st) = self.scroll.scrolls.get_mut(&g.id) else { continue };
            st.max = g.max;
            if !detach { st.let_down = false; }
            st.snap.clear_axis(false);
            let before = st.offset;
            st.drop_slack_away_from_end(estimated_end.min(launch));
            st.offset = launch;
            let aim = if detached { GlideTo::OffsetDetached(estimated_end) } else { GlideTo::Offset(estimated_end) };
            let curve = scroll_offset::reveal_glide_curve(r, true).unwrap_or(scroll_offset::GlideCurve::Spring(crate::tok::motion::GLIDE));
            scroll_offset::start_glide_y(st, curve, aim, estimated_end, v0.unwrap_or(0.0), false);
            st.moved();
            if (st.offset - before).abs() > 1e-6 { st.note_source(crate::ScrollSource::Programmatic); }
        }
        if self.virtual_window_changed() {
            self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
            if let Some(i) = self.tree.slot_of_id(g.id) {
                let max = super::snap::clamp_max(self.scroll_overflow(i));
                if let Some(st) = self.scroll.scrolls.get_mut(&g.id) {
                    st.max = max;
                    st.offset = scroll_offset::clamp_axis_offset(st.offset, max);
                    if let ScrollMode::Glide { v, to, direct, .. } = st.mode
                        && let Some(aim) = to.offset()
                        && aim > max
                    {
                        let new_to = if detached { GlideTo::OffsetDetached(max) } else { GlideTo::Offset(max) };
                        scroll_offset::retarget_glide_y(st, new_to, max, v, direct);
                    }
                }
                let _ = self.scroll.requests.step_glide_reveal(GlideRevealEvent::ClampEstimate { max });
            }
        }
        let _ = self.scroll.requests.step_glide_reveal(GlideRevealEvent::MarkLaunched { frame: self.frame.frame_seq });
        true
    }

    fn refine_glide_reveal(&mut self, app: &mut dyn AppDriver, id: NodeId) -> bool {
        let Some(reveal) = self.scroll.requests.glide_reveal_request().cloned() else {
            return false;
        };
        let detached_before = self.scroll.requests.glide_reveal_detached();
        let mut armed = false;
        for _ in 0..2 {
            self.materialize_deferred_for_reveal(
                reveal.scope.as_deref(),
                &reveal.key,
                reveal.highlight.as_deref(),
            );
            let Some(g) = self.resolve_reveal_geometry(&reveal, None) else {
                self.cancel_glide_reveal_for(id);
                return armed;
            };
            if g.id != id {
                self.cancel_glide_reveal_for(id);
                return armed;
            }
            let Some((cur, mode)) = self.scroll.scrolls.get_mut(&id).map(|st| {
                st.max = g.max;
                (st.offset, st.mode)
            }) else {
                self.cancel_glide_reveal_for(id);
                return armed;
            };
            let aim_offset = match mode {
                ScrollMode::Glide { to, .. } => to.offset(),
                _ => None,
            };
            let gliding = mode.glide().is_some();
            let raw_offset = scroll_offset::place_reveal(reveal.align, reveal.center, reveal.focus_ring, cur, g.top, g.height, g.vis_viewport, g.margin).clamp(0.0, g.max);
            let target_offset = if g.estimated {
                if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.clear_axis(false); }
                raw_offset
            } else {
                let (ms, me) = scroll_edge::clamp_reveal_margins(g.margin, g.height, g.vis_viewport);
                let vis_lo = g.top + g.height + me - g.vis_viewport;
                let vis_hi = g.top - ms;
                self.snap_reveal_target(g.s_idx, false, raw_offset, (vis_lo, vis_hi), g.max)
            };
            let effects = self.scroll.requests.step_glide_reveal(GlideRevealEvent::Refined {
                mounted: !g.estimated,
                target_offset,
                current_offset: cur,
                aim_offset,
                viewport_h: g.viewport,
                gliding,
            });
            let mut remounted = false;
            for effect in effects {
                match effect {
                    GlideRevealEffect::Retarget { target_offset, detached } => {
                        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                            scroll_offset::retarget_reveal_glide(st, &reveal, target_offset, detached);
                            armed = true;
                        }
                    }
                    GlideRevealEffect::MountAndRefine { detached } => {
                        if detached && let Some(st) = self.scroll.scrolls.get_mut(&id) && st.offset >= st.max - 0.5 {
                            st.let_down = true;
                        }
                        if self.virtual_window_changed() {
                            self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
                            if let Some(i) = self.tree.slot_of_id(id) {
                                let max = super::snap::clamp_max(self.scroll_overflow(i));
                                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                                    st.max = max;
                                    st.offset = st.offset.clamp(0.0, max);
                                }
                            }
                            remounted = true;
                            armed = true;
                        } else if !self.virtual_filling() {
                            let _ = self.scroll.requests.step_glide_reveal(GlideRevealEvent::NoProgress);
                            self.cancel_glide_reveal_for(id);
                            return armed;
                        }
                    }
                    GlideRevealEffect::Launch { .. } | GlideRevealEffect::RefineExact => {}
                }
            }
            if self.scroll.requests.glide_reveal_is_idle() {
                if !g.estimated && reveal.axes.x() {
                    self.reveal_row_x(app, reveal.scope.as_deref(), &reveal.key, reveal.highlight.as_deref(), true, None, reveal.focus_ring);
                }
                if g.stick && !self.viewport_growing(g.s_idx) {
                    let mut pinned_now = false;
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        if detached_before && st.offset >= st.max - 0.5 {
                            st.let_down = true;
                        } else if !detached_before
                            && !st.let_down
                            && st.glide().is_none()
                            && st.mode.wheel().is_none()
                            && st.offset >= st.max - 0.5
                            && st.coast().abs() <= 1.0
                        {
                            st.pin();
                            pinned_now = true;
                        }
                    }
                    if pinned_now {
                        self.disarm_stop_if_past(g.s_idx);
                    }
                }
            }
            if !remounted { break; }
        }
        armed
    }

    pub(super) fn resolve_reveal_geometry(&self, r: &ScrollReveal, exact_virtual: Option<(&str, &str)>) -> Option<RevealGeometry> {
        let (scope, key, highlight) = (r.scope.as_deref(), r.key.as_str(), r.highlight.as_deref());
        let target_node = exact_virtual.map_or_else(|| self.resolve_reveal_target(scope, key, highlight), |_| self.live(key).map(|i| (i, self.node_target(i), true)))
            .map(|(i, [_, y0, _, y1], is_whole_node)| (i, y0, (y1 - y0).max(0.0), is_whole_node));
        let mut estimated = false;
        let geometry = target_node.and_then(|(i, target_top, target_h, is_whole_node)| {
            let s = self.scroll_viewport_y(i).filter(|&s| in_scope(&self.tree.node(s).path, scope))?;
            let parent = self.tree.node(s);
            let parent_top = self.node_target(s)[1];
            let (laid_top, laid_h) = (target_top - parent_top, target_h);
            let (top, height) = std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
                .take_while(|&p| p != s)
                .find_map(|row| {
                    let c = self.tree.node(row).parent()?;
                    self.tree.node(c).growth.as_ref()?;
                    let stack = self.motion.stacks.get(&self.tree.node(c).id)?;
                    let rid = self.tree.node(row).id;
                    let presented_top = stack.presented_row_top(&stack.order, &self.motion.grows, rid)?;
                    let r_top = f64::from(self.node_target(c)[1] - parent_top) + presented_top;
                    let r_h = self.motion.grows.get(&rid).map_or(self.node_h(self.tree.node(row)), |g| g.h);
                    if i == row && is_whole_node {
                        Some((r_top, f64::from(r_h)))
                    } else {
                        let in_row = f64::from(target_top - self.node_target(row)[1]);
                        Some((r_top + in_row, f64::from(target_h)))
                    }
                })
                .unwrap_or((f64::from(laid_top), f64::from(laid_h)));
            let origin = self.virtual_layout_origin_between(i, s);
            let end_pad = f64::from(self.scroll_end_inset_y(s));
            let laid_end = self.scroll_children(s)
                .map(|c| f64::from(self.node_target(c)[3] - parent_top) + self.virtual_omitted_under(c, &parent.path) + end_pad)
                .reduce(f64::max)
                .unwrap_or(0.0);
            Some((parent.path.to_string(), top + origin, height, f64::from(self.node_h(parent)), f64::from(laid_top) + origin, f64::from(laid_h), laid_end))
        }).or_else(|| {
            if target_node.is_some() { return None; }
            let (v, index) = exact_virtual.map_or_else(|| self.resolve_virtual_row(scope, key), |(lp, rk)| self.commit.virtuals.get(lp).and_then(|v| v.index_of(rk).map(|i| (v, i))))?;
            if v.horizontal { return None; }
            estimated = true;
            let top = v.top + f64::from(v.pad_top) + v.item_offset(index);
            let height = v.item_extent_f64(index);
            let vp_end = self.tree.path_ids.get(v.scroll_path.as_str())
                .and_then(|&id| self.tree.slot_of_id(id))
                .map_or(0.0, |s_idx| f64::from(self.scroll_end_inset_y(s_idx)));
            let end = v.top + v.extent() + vp_end;
            Some((v.scroll_path.clone(), top, height, f64::from(v.viewport), top, height, end))
        });
        let (path, top, height, viewport, laid_top, laid_h, laid_end) = geometry?;
        // Stuck headers cover the viewport's top: land the row below them.
        let cover = if matches!(r.align, Some(crate::ScrollAlign::Start(_) | crate::ScrollAlign::End(_))) { 0.0 } else { self.stuck_cover_for(&path, scope, key, highlight)? };
        let &id = self.tree.path_ids.get(path.as_str())?;
        let s_idx = self.tree.slot_of_id(id)?;
        if self.tree.node(s_idx).hidden() { return None; }
        // Intersect the scroll viewport's vertical span with `visual_viewport_y` / `keyboard_inset`
        // so soft keyboards and shifted visual viewports do not obscure revealed targets.
        let [_, sy] = crate::runtime::motion::tracks::scrolling::scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, s_idx);
        let vp_start = f64::from(self.node_target(s_idx)[1]) + sy;
        let (top_inset, vis_viewport) = self.visible_viewport_band(vp_start, viewport);
        let vis_cover = (cover - top_inset).max(0.0);
        let top_shift = top_inset + vis_cover;
        let margin = self.node(&path).map_or((0.0, 0.0), |n| self.apply_focus_ring_margin(scroll_edge::reveal_margins_y(n), target_node.map(|(i, ..)| i), s_idx, false, vis_viewport - (height + vis_cover), r.focus_ring));
        let stick = self.tree.node(s_idx).scroll.is_some_and(|s| s.stick_bottom);
        let max = super::snap::clamp_max(self.scroll_overflow(s_idx));
        Some(RevealGeometry {
            path,
            id,
            s_idx,
            estimated,
            top: top - top_shift,
            height: height + vis_cover,
            viewport,
            vis_viewport,
            laid_top: laid_top - top_shift,
            laid_h: laid_h + vis_cover,
            laid_end,
            margin,
            stick,
            max,
        })
    }

    /// One placement of [`Self::reveal_row`]: whether it committed, and on the first, where the
    /// viewport stood before. After the first, it moves only when the row would land somewhere
    /// else.
    #[allow(clippy::too_many_arguments)] fn reveal_row_once(&mut self, app: &mut dyn AppDriver, r: &ScrollReveal, first: bool, instant: bool, full_window: bool, released: &[NodeId], exact_virtual: Option<(&str, &str)>, focus_glide: bool) -> (bool, Option<Was>) {
        self.materialize_deferred_for_reveal(r.scope.as_deref(), &r.key, r.highlight.as_deref());
        let (scope, key, highlight, center) = (r.scope.as_deref(), r.key.as_str(), r.highlight.as_deref(), r.center);
        let Some(g) = self.resolve_reveal_geometry(r, exact_virtual) else { return (false, None) };
        let detach = g.stick && released.contains(&g.id);
        let mut base_override = None;
        {
            let Some(scroll) = self.scroll.scrolls.get_mut(&g.id) else { return (false, None) };
            scroll.max = g.max;
            // Only test visibility on the initial mounted placement so an unmounted row temporarily
            // brought into view on pass 0 is still centred on its measured highlight in pass 1.
            // Check before interrupting coast or halting so an already-visible `unless_visible`
            // reveal never kills an active momentum coast or glide.
            if r.unless_visible && first && !g.estimated {
                let reveal_to = scroll_edge::reveal_sides(scroll.offset, g.top, g.height, g.vis_viewport, g.margin).clamp(0.0, scroll.max);
                if (reveal_to - scroll.offset).abs() <= 0.5 {
                    let was = Some(Was { id: g.id, offset: scroll.offset, glide: focus::prev_glide_y(scroll, scroll.max), viewport: g.viewport });
                    if detach { scroll.release_pin(); }
                    self.scroll.requests.step(requests::Event::Stop { viewport: &g.path });
                    return (false, was);
                }
            }
            if focus_glide && first && !g.estimated && scroll.glide().is_some() {
                let base = focus::glide_base_y(scroll, scroll.max);
                let reveal_to = scroll_offset::place_reveal(r.align, center, r.focus_ring, base, g.top, g.height, g.vis_viewport, g.margin).clamp(0.0, scroll.max);
                if (reveal_to - base).abs() <= 0.5 {
                    if detach { scroll.release_pin(); }
                    self.scroll.requests.step(requests::Event::Stop { viewport: &g.path });
                    return (false, None);
                }
                base_override = Some(base);
            }
        }
        if first { self.interrupt_scroll_coast(Some((g.id, false))); }
        let (was, cur, pinned) = {
            let Some(scroll) = self.scroll.scrolls.get_mut(&g.id) else { return (false, None) };
            let was = first.then_some(Was { id: g.id, offset: scroll.offset, glide: focus::prev_glide_y(scroll, scroll.max), viewport: g.viewport });
            if first {
                if detach { scroll.release_pin(); } else { scroll.halt(); }
                if !detach { scroll.let_down = false; }
            }
            (was, scroll.offset, scroll.pinned())
        };
        if first && r.unless_visible {
            self.scroll.cancel_viewport(&g.path, Some(g.id));
        }
        let base = base_override.unwrap_or(cur);
        let raw_offset = scroll_offset::place_reveal(r.align, center, r.focus_ring, base, g.top, g.height, g.vis_viewport, g.margin).clamp(0.0, g.max);
        let offset = if g.estimated {
            if let Some(scroll) = self.scroll.scrolls.get_mut(&g.id) {
                scroll.snap.clear_axis(false);
            }
            raw_offset
        } else if !first || (raw_offset - base).abs() > 1e-6 {
            let (ms, me) = scroll_edge::clamp_reveal_margins(g.margin, g.height, g.vis_viewport);
            let vis_lo = g.top + g.height + me - g.vis_viewport;
            let vis_hi = g.top - ms;
            self.snap_reveal_target(g.s_idx, false, raw_offset, (vis_lo, vis_hi), g.max)
        } else {
            base
        };
        let laid_max = super::snap::clamp_max(g.laid_end - g.viewport);
        let laid_to = scroll_offset::place_reveal(r.align, center, r.focus_ring, base, g.laid_top, g.laid_h, g.vis_viewport, g.margin).clamp(0.0, laid_max);
        let at_end = !detach && g.stick && (pinned || offset >= g.max - 0.5) && laid_to >= laid_max - 0.5;
        let effects = self.scroll.requests.step(requests::Event::Place { first, scope, key, highlight,
            viewport: &g.path, center, detach, at_end, from: cur, to: offset });
        if first && (r.align.is_some() || r.focus_ring) { self.scroll.requests.set_reveal_align(&g.path, r.align, r.focus_ring); }
        let Some(effect) = effects.into_iter().next() else { return (false, was) };
        let Some(scroll) = self.scroll.scrolls.get_mut(&g.id) else { return (false, was) };
        match effect {
            requests::Effect::Move(to) => {
                let before = scroll.offset;
                scroll.drop_slack_away_from_end(to);
                scroll.offset = to;
                scroll.mode = scroll.mode.to_rest();
                if detach && scroll.offset >= scroll.max - 0.5 { scroll.let_down = true; }
                scroll.moved();
                if (scroll.offset - before).abs() > 1e-6 { scroll.note_source(crate::ScrollSource::Programmatic); }
            }
            requests::Effect::Rest => {
                scroll.drop_slack_away_from_end(scroll.offset);
                scroll.mode = scroll.mode.to_rest();
                if detach && scroll.offset >= scroll.max - 0.5 { scroll.let_down = true; }
                return (false, was);
            }
        }
        let window = if g.estimated || (first && !self.has_unhydrated_virtual_prefix()) {
            self.virtual_window_changed()
        } else {
            self.virtual_viewport_uncovered()
        };
        if window {
            let mut vtx = Tx { commit: if instant { Commit::Instant } else { Commit::Animate }, ..Tx::default() };
            if full_window { vtx.cold_mut().full_virtual_window = true; }
            self.commit_virtual_scroll(app, &vtx);
            // The commit measured rows that were estimates: the next placement clamps to the end
            // they make.
            if let Some(i) = self.tree.slot_of_id(g.id) {
                let max = super::snap::clamp_max(self.scroll_overflow(i));
                if let Some(scroll) = self.scroll.scrolls.get_mut(&g.id) {
                    scroll.max = max;
                    scroll.drop_slack_away_from_end(scroll.offset);
                    scroll.mode = scroll.mode.to_rest();
                    if detach && scroll.offset >= scroll.max - 0.5 { scroll.let_down = true; }
                }
            }
        }
        (window, was)
    }
}

impl RuntimeCore {
    /// Whether `key` (within optional ancestor `scope`) has a direct Pass-1 row match (plain key
    /// or `scope/row`, never a Pass-2/3 descendant fallback) in the loaded prefix with no earlier
    /// in-scope unhydrated virtual list in tree order that could shadow it.
    #[doc(hidden)] pub fn has_direct_virtual_row_unshadowed(
        &self,
        scope: Option<&str>,
        key: &str,
        allow_horizontal: bool,
    ) -> bool {
        if key.is_empty() || self.commit.virtuals.is_empty() {
            return false;
        }
        let mut best_match: Option<usize> = None;
        let mut earliest_unhydrated: Option<usize> = None;
        for (path, list) in &self.commit.virtuals {
            if !in_scope(path, scope) || !in_scope(&list.scroll_path, scope) {
                continue;
            }
            let Some(idx) = self.tree.find_path(path.as_str(), |_| true) else {
                continue;
            };
            if list.has_unhydrated_prefix() {
                earliest_unhydrated = Some(earliest_unhydrated.map_or(idx, |e| e.min(idx)));
            }
            if list.horizontal && !allow_horizontal {
                continue;
            }
            let exact = list.index_of(key).is_some();
            let scoped = !exact
                && !list.has_unhydrated_prefix()
                && key.rmatch_indices('/').any(|(at, _)| {
                    let (prefix, row_key) = (&key[..at], &key[at + 1..]);
                    list_matches_scope(path, prefix) && row_index(list, row_key).is_some()
                });
            if exact || scoped {
                best_match = Some(best_match.map_or(idx, |b| b.min(idx)));
            }
        }
        let Some(matched) = best_match else {
            return false;
        };
        earliest_unhydrated.is_none_or(|e| matched <= e)
    }

    /// Resolves a scroll selector `key` (within optional ancestor `scope`) to an unmounted
    /// virtual list and row index in tree order.
    #[doc(hidden)] pub fn resolve_virtual_row(&self, scope: Option<&str>, key: &str) -> Option<(&VirtualList, usize)> {
        if key.is_empty() || self.commit.virtuals.is_empty() {
            return None;
        }
        const INLINE: usize = 8;
        if self.commit.virtuals.len() <= INLINE {
            let first = self.commit.virtuals.values().next()?;
            let mut indexed: [(usize, &str, &VirtualList); INLINE] = [(0, "", first); INLINE];
            let mut len = 0usize;
            for (path, list) in &self.commit.virtuals {
                if let Some(idx) = self.tree.find_path(path.as_str(), |_| true) {
                    indexed[len] = (idx, path.as_str(), list);
                    len += 1;
                }
            }
            if len == 0 {
                return None;
            }
            rune_core::sort::small_sort_unstable_by(&mut indexed[..len], |a, b| a.0 < b.0);
            let mut lists: [(&str, &VirtualList); INLINE] = [("", indexed[0].2); INLINE];
            for k in 0..len {
                lists[k] = (indexed[k].1, indexed[k].2);
            }
            let (list_idx, row_idx) = resolve_virtual_row_in(&lists[..len], scope, key)?;
            return Some((lists[list_idx].1, row_idx));
        }
        let mut indexed: Vec<(usize, &str, &VirtualList)> = Vec::with_capacity(self.commit.virtuals.len());
        for (path, list) in &self.commit.virtuals {
            if let Some(idx) = self.tree.find_path(path.as_str(), |_| true) {
                indexed.push((idx, path.as_str(), list));
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut indexed, |a, b| a.0 < b.0);
        let lists: Vec<(&str, &VirtualList)> = indexed.iter().map(|&(_, p, l)| (p, l)).collect();
        let (list_idx, row_idx) = resolve_virtual_row_in(&lists, scope, key)?;
        Some((lists[list_idx].1, row_idx))
    }
}

pub(super) struct RevealGeometry {
    path: String,
    #[doc(hidden)] pub id: NodeId,
    pub(super) s_idx: usize,
    estimated: bool,
    top: f64,
    height: f64,
    viewport: f64,
    vis_viewport: f64,
    laid_top: f64,
    laid_h: f64,
    laid_end: f64,
    #[doc(hidden)] pub margin: (f64, f64),
    stick: bool,
    #[doc(hidden)] pub max: f64,
}

/// Where a reveal's viewport stood before it moved, for the glide that follows.
pub(super) struct Was {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub offset: f64,
    pub(super) glide: Option<focus::PrevGlide>,
    pub(super) viewport: f64,
}
